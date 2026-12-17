// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Canonical C-ABI (`tetherly_mobile.h`) for iOS / Swift and other native hosts.
//! Matches all 56 `extern "C"` functions and `TetherlyBytes` in `include/tetherly_mobile.h`.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;
use std::time::Duration;

use crate::client::{
    load_or_create_device_id, send_file_result_to_json, AndroidClient, RelayTarget, SessionHandle,
    STATE_ERROR, STATE_IDLE,
};
use crate::mirror_host::{MirrorHostConfig, MirrorHostHandle, MIRROR_IDLE};
use crate::qr::{parse_pair_uri, PairUri};
use crate::rd_viewer::{set_audio_enabled, RemoteViewerHandle, RD_IDLE};
use crate::store::{delete_host, load_hosts, upsert_host, SavedHost};

pub(crate) const MAX_MIRROR_ANNEX_B_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_MIRROR_AUDIO_BYTES: usize = 64 * 1024;

#[derive(Clone)]
struct InitConfig {
    data_dir: PathBuf,
    device_name: String,
    platform: String,
}

static INIT_CFG: Mutex<Option<InitConfig>> = Mutex::new(None);
static SESSION: Mutex<Option<SessionHandle>> = Mutex::new(None);
static RD_VIEWER: Mutex<Option<RemoteViewerHandle>> = Mutex::new(None);
static MIRROR_HOST: Mutex<Option<MirrorHostHandle>> = Mutex::new(None);

/// Owned byte buffer returned by FFI calls; release with `tetherly_bytes_free()`.
#[repr(C)]
pub struct TetherlyBytes {
    pub ptr: *mut u8,
    pub len: usize,
}

fn ffi_guard<T>(fallback: impl FnOnce() -> T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| fallback())
}

fn string_to_c(s: &str) -> *mut c_char {
    if s.contains('\0') {
        let cleaned = s.replace('\0', "");
        CString::new(cleaned)
            .map(CString::into_raw)
            .unwrap_or(ptr::null_mut())
    } else {
        CString::new(s)
            .map(CString::into_raw)
            .unwrap_or(ptr::null_mut())
    }
}

fn vec_to_tetherly_bytes(data: Vec<u8>) -> TetherlyBytes {
    if data.is_empty() {
        return TetherlyBytes {
            ptr: ptr::null_mut(),
            len: 0,
        };
    }
    let boxed: Box<[u8]> = data.into_boxed_slice();
    let len = boxed.len();
    let raw = Box::into_raw(boxed) as *mut u8;
    TetherlyBytes { ptr: raw, len }
}

fn read_cstr_required(ptr: *const c_char, field: &str) -> Result<String, String> {
    if ptr.is_null() {
        return Err(format!("{field} must not be null"));
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(str::to_string)
        .map_err(|_| format!("{field} is not valid UTF-8"))
}

fn read_cstr_opt(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn clone_init_cfg() -> Result<InitConfig, String> {
    INIT_CFG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| "tetherly_init must be called first".to_string())
}

fn clone_session() -> Option<SessionHandle> {
    SESSION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned()
}

fn clone_rd_viewer() -> Option<RemoteViewerHandle> {
    RD_VIEWER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned()
}

fn clone_mirror_host() -> Option<MirrorHostHandle> {
    MIRROR_HOST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .cloned()
}

fn take_and_stop<T>(slot: &Mutex<Option<T>>, stop: impl FnOnce(T)) {
    let old = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    if let Some(h) = old {
        stop(h);
    }
}

fn replace_handle<T>(slot: &Mutex<Option<T>>, next: T, stop: impl FnOnce(T)) {
    let prev = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.replace(next)
    };
    if let Some(old) = prev {
        stop(old);
    }
}

fn stop_all_subchannels() {
    take_and_stop(&RD_VIEWER, |rd| rd.stop());
    take_and_stop(&MIRROR_HOST, |mirror| mirror.stop());
}

/// Free a NUL-terminated UTF-8 string returned by any `tetherly_*` function. Safe on NULL.
#[no_mangle]
pub extern "C" fn tetherly_string_free(s: *mut c_char) {
    ffi_guard(
        || (),
        || {
            if !s.is_null() {
                unsafe {
                    drop(CString::from_raw(s));
                }
            }
        },
    );
}

/// Free a `TetherlyBytes` buffer returned by `tetherly_rd_poll_h264()`. Safe when `ptr` is NULL.
#[no_mangle]
pub extern "C" fn tetherly_bytes_free(bytes: TetherlyBytes) {
    ffi_guard(
        || (),
        || {
            if !bytes.ptr.is_null() {
                unsafe {
                    let slice_ptr = ptr::slice_from_raw_parts_mut(bytes.ptr, bytes.len);
                    drop(Box::from_raw(slice_ptr));
                }
            }
        },
    );
}

/// Initialize mobile client persistence and identity metadata.
/// Returns `""` on success, or a human-readable error message.
#[no_mangle]
pub extern "C" fn tetherly_init(
    data_dir: *const c_char,
    device_name: *const c_char,
    platform: *const c_char,
) -> *mut c_char {
    ffi_guard(
        || string_to_c("internal panic in tetherly_init"),
        || {
            let dir_str = match read_cstr_required(data_dir, "data_dir") {
                Ok(s) => s.trim().to_string(),
                Err(e) => return string_to_c(&e),
            };
            if dir_str.is_empty() {
                return string_to_c("data_dir must not be empty");
            }
            let dev_raw = read_cstr_opt(device_name);
            let device_name = if dev_raw.trim().is_empty() {
                "Mobile".to_string()
            } else {
                dev_raw.trim().to_string()
            };
            let plat_raw = read_cstr_opt(platform);
            let platform = if plat_raw.trim().is_empty() {
                "ios".to_string()
            } else {
                plat_raw.trim().to_string()
            };

            let dir_path = PathBuf::from(&dir_str);
            if let Err(e) =
                AndroidClient::load_or_create_with_platform(&dir_path, &device_name, &platform)
            {
                return string_to_c(&e.to_string());
            }

            *INIT_CFG.lock().unwrap_or_else(|e| e.into_inner()) = Some(InitConfig {
                data_dir: dir_path,
                device_name,
                platform,
            });
            string_to_c("")
        },
    )
}

/// Return the persisted local mobile device ID (`tdev_...`), or `""` before `tetherly_init()`.
#[no_mangle]
pub extern "C" fn tetherly_local_device_id() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let id = clone_init_cfg()
                .ok()
                .and_then(|cfg| load_or_create_device_id(&cfg.data_dir).ok())
                .unwrap_or_default();
            string_to_c(&id)
        },
    )
}

/// Parse a pairing URI (`tetherly://pair?...`) into JSON.
#[no_mangle]
pub extern "C" fn tetherly_parse_pair_uri(uri: *const c_char) -> *mut c_char {
    ffi_guard(
        || string_to_c(&PairUri::error_json("internal panic").to_string()),
        || {
            let json = match read_cstr_required(uri, "uri") {
                Ok(raw) => match parse_pair_uri(&raw) {
                    Ok(parsed) => parsed.to_json_value().to_string(),
                    Err(err) => PairUri::error_json(&err).to_string(),
                },
                Err(err) => PairUri::error_json(&err).to_string(),
            };
            string_to_c(&json)
        },
    )
}

/// Return persisted hosts as a JSON array of `SavedHost` objects.
#[no_mangle]
pub extern "C" fn tetherly_list_hosts() -> *mut c_char {
    ffi_guard(
        || string_to_c("[]"),
        || {
            let Ok(cfg) = clone_init_cfg() else {
                return string_to_c("[]");
            };
            let hosts = load_hosts(&cfg.data_dir);
            let json = SavedHost::hosts_to_json_string(&hosts);
            string_to_c(&json)
        },
    )
}

/// Upsert one `SavedHost` serialized as JSON. Returns `""` on success, or an error string.
#[no_mangle]
pub extern "C" fn tetherly_save_host(host_json: *const c_char) -> *mut c_char {
    ffi_guard(
        || string_to_c("internal panic in tetherly_save_host"),
        || {
            let msg = (|| -> Result<(), String> {
                let cfg = clone_init_cfg()?;
                let raw = read_cstr_required(host_json, "host_json")?;
                let host = SavedHost::from_json_str(&raw)?;
                upsert_host(&cfg.data_dir, host).map_err(|e| e.to_string())?;
                Ok(())
            })();
            match msg {
                Ok(()) => string_to_c(""),
                Err(e) => string_to_c(&e),
            }
        },
    )
}

/// Delete a persisted host by ID. Returns `""` on success, or an error string.
#[no_mangle]
pub extern "C" fn tetherly_delete_host(host_id: *const c_char) -> *mut c_char {
    ffi_guard(
        || string_to_c("internal panic in tetherly_delete_host"),
        || {
            let msg = (|| -> Result<(), String> {
                let cfg = clone_init_cfg()?;
                let id = read_cstr_required(host_id, "host_id")?;
                delete_host(&cfg.data_dir, id.trim()).map_err(|e| e.to_string())?;
                Ok(())
            })();
            match msg {
                Ok(()) => string_to_c(""),
                Err(e) => string_to_c(&e),
            }
        },
    )
}

/// Start or restart a session targeting the `SavedHost` JSON (with optional 8-digit PIN).
#[no_mangle]
pub extern "C" fn tetherly_attach_host(
    host_json: *const c_char,
    pin: *const c_char,
) -> *mut c_char {
    ffi_guard(
        || string_to_c("internal panic in tetherly_attach_host"),
        || {
            let res = (|| -> Result<(), String> {
                let cfg = clone_init_cfg()?;
                let raw_host = read_cstr_required(host_json, "host_json")?;
                let host = SavedHost::from_json_str(&raw_host)?;
                let raw_pin = read_cstr_opt(pin);
                let pin_digits = if raw_pin.trim().is_empty() {
                    None
                } else {
                    Some(
                        tetherly_core::pin::parse_pin(&raw_pin)
                            .map_err(|e| format!("bad PIN: {e}"))?,
                    )
                };
                let addrs = host.ordered_addrs();
                let relay = host.relay_addr.as_ref().map(|relay_addr| RelayTarget {
                    relay_addr: relay_addr.clone(),
                    target_device_id: host.device_id.clone(),
                    relay_token: host.relay_token.clone(),
                });
                if addrs.is_empty() && relay.is_none() {
                    return Err("host has neither direct addresses nor relay_server".to_string());
                }
                let client = AndroidClient::load_or_create_with_platform(
                    &cfg.data_dir,
                    &cfg.device_name,
                    &cfg.platform,
                )
                .map_err(|e| e.to_string())?
                .with_host_id(&host.id);
                stop_all_subchannels();
                take_and_stop(&SESSION, |old| old.stop());
                let handle = client
                    .start_multi_with_relay(addrs, relay, pin_digits, false)
                    .map_err(|e| e.to_string())?;
                replace_handle(&SESSION, handle, |old| old.stop());
                Ok(())
            })();
            match res {
                Ok(()) => string_to_c(""),
                Err(e) => string_to_c(&e),
            }
        },
    )
}

/// Stop the active session and any active remote-desktop / mirror subchannels.
#[no_mangle]
pub extern "C" fn tetherly_detach() {
    ffi_guard(
        || (),
        || {
            stop_all_subchannels();
            take_and_stop(&SESSION, |sess| sess.stop());
        },
    );
}

/// Current connection state (`TETHERLY_STATE_*`).
#[no_mangle]
pub extern "C" fn tetherly_state() -> i32 {
    ffi_guard(
        || STATE_ERROR,
        || {
            clone_session()
                .map(|h| h.state_code())
                .unwrap_or(STATE_IDLE)
        },
    )
}

/// Connected peer identifier, or `""` when disconnected.
#[no_mangle]
pub extern "C" fn tetherly_connected_peer() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let peer = clone_session()
                .and_then(|h| h.connected_peer())
                .map(|d| d.as_str().to_string())
                .unwrap_or_default();
            string_to_c(&peer)
        },
    )
}

/// Last session error message, or `""`. Never contains secrets.
#[no_mangle]
pub extern "C" fn tetherly_last_error() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let err = clone_session()
                .and_then(|h| h.last_error())
                .unwrap_or_default();
            string_to_c(&err)
        },
    )
}

/// Active connected socket/relay address, or `""`.
#[no_mangle]
pub extern "C" fn tetherly_active_addr() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let addr = clone_session()
                .map(|h| h.active_endpoint())
                .unwrap_or_default();
            string_to_c(&addr)
        },
    )
}

/// Active route kind (`"LAN"`, `"EasyTier"`, `"Relay"`, or `""`).
#[no_mangle]
pub extern "C" fn tetherly_route_kind() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let kind = clone_session().map(|h| h.route_kind()).unwrap_or_default();
            string_to_c(&kind)
        },
    )
}

/// Connected peer platform (`"windows"`, `"macos"`, `"linux"`, or `""`).
#[no_mangle]
pub extern "C" fn tetherly_peer_platform() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let plat = clone_session()
                .and_then(|h| h.peer_platform())
                .unwrap_or_default();
            string_to_c(&plat)
        },
    )
}

/// Current session round-trip time in milliseconds, or `-1` when unavailable.
#[no_mangle]
pub extern "C" fn tetherly_rtt_ms() -> i32 {
    ffi_guard(|| -1, || clone_session().map(|h| h.rtt_ms()).unwrap_or(-1))
}

/// Notify the active session that device network interfaces or reachability changed.
#[no_mangle]
pub extern "C" fn tetherly_on_network_changed() {
    ffi_guard(
        || (),
        || {
            if let Some(sess) = clone_session() {
                sess.on_network_changed();
            }
        },
    );
}

/// Snapshot active and recent inbound/outbound file transfers as a JSON array (`"[]"` when empty).
#[no_mangle]
pub extern "C" fn tetherly_file_transfers_json() -> *mut c_char {
    ffi_guard(
        || string_to_c("[]"),
        || {
            let json = clone_session()
                .map(|h| h.file_transfers_json())
                .unwrap_or_else(|| "[]".to_string());
            string_to_c(&json)
        },
    )
}

/// Cancel an active inbound or outbound file transfer by `transfer_id`. Returns `true` if cancelled.
#[no_mangle]
pub extern "C" fn tetherly_cancel_file_transfer(transfer_id: *const c_char) -> bool {
    ffi_guard(
        || false,
        || {
            let Ok(tid) = read_cstr_required(transfer_id, "transfer_id") else {
                return false;
            };
            clone_session().is_some_and(|h| h.cancel_file_transfer(&tid))
        },
    )
}

/// Queue a clipboard text update to the connected peer. Returns `true` if queued.
#[no_mangle]
pub extern "C" fn tetherly_send_clip(text: *const c_char) -> bool {
    ffi_guard(
        || false,
        || {
            let Ok(txt) = read_cstr_required(text, "text") else {
                return false;
            };
            clone_session().is_some_and(|h| h.send_clip(txt))
        },
    )
}

/// Drain inbound clipboard text items as a JSON string array, or `""` when empty.
#[no_mangle]
pub extern "C" fn tetherly_take_clips_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let clips = clone_session().map(|h| h.take_clips()).unwrap_or_default();
            let json = if clips.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&clips).unwrap_or_default()
            };
            string_to_c(&json)
        },
    )
}

/// Drain desktop-initiated `PullMirror` requests as a JSON array, or `""` when empty.
#[no_mangle]
pub extern "C" fn tetherly_take_pull_mirror_requests_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let reqs = clone_session()
                .map(|h| h.take_pull_mirror_requests())
                .unwrap_or_default();
            let json = if reqs.is_empty() {
                String::new()
            } else {
                let arr: Vec<serde_json::Value> = reqs
                    .into_iter()
                    .map(|r| {
                        serde_json::json!({
                            "session_id": r.session_id,
                            "client_device_id": r.client_device_id,
                            "allow_control": r.allow_control.unwrap_or(false),
                            "timestamp_ms": r.timestamp_ms,
                        })
                    })
                    .collect();
                serde_json::to_string(&arr).unwrap_or_default()
            };
            string_to_c(&json)
        },
    )
}

/// Drain completed inbound files/APKs as JSON, or `""` when empty.
#[no_mangle]
pub extern "C" fn tetherly_take_received_files_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let json = clone_session()
                .map(|h| h.take_received_files_json())
                .unwrap_or_default();
            string_to_c(&json)
        },
    )
}

/// Reject a desktop-initiated `PullMirror` request (`accepted = false`).
#[no_mangle]
pub extern "C" fn tetherly_reject_pull_mirror(
    session_id: *const c_char,
    reason: *const c_char,
) -> bool {
    ffi_guard(
        || false,
        || {
            let Ok(sid) = read_cstr_required(session_id, "session_id") else {
                return false;
            };
            let reason_str = read_cstr_opt(reason);
            clone_session().is_some_and(|h| h.reject_pull_mirror(&sid, &reason_str))
        },
    )
}

/// Start the Phone -> Desktop remote desktop viewer using the given preset.
#[no_mangle]
pub extern "C" fn tetherly_rd_start(preset: *const c_char) -> *mut c_char {
    ffi_guard(
        || string_to_c("internal panic in tetherly_rd_start"),
        || {
            let preset_str = read_cstr_opt(preset);
            let msg = match clone_session() {
                None => "no active control session".to_string(),
                Some(sess) => {
                    take_and_stop(&RD_VIEWER, |old| old.stop());
                    match RemoteViewerHandle::start(&sess, preset_str) {
                        Ok(handle) => {
                            replace_handle(&RD_VIEWER, handle, |old| old.stop());
                            String::new()
                        }
                        Err(e) => e,
                    }
                }
            };
            string_to_c(&msg)
        },
    )
}

/// Stop the active remote desktop viewer.
#[no_mangle]
pub extern "C" fn tetherly_rd_stop() {
    ffi_guard(
        || (),
        || {
            take_and_stop(&RD_VIEWER, |rd| rd.stop());
        },
    );
}

/// Current remote desktop viewer state (`TETHERLY_RD_*`).
#[no_mangle]
pub extern "C" fn tetherly_rd_state() -> i32 {
    ffi_guard(
        || RD_IDLE,
        || clone_rd_viewer().map(|h| h.state_code()).unwrap_or(RD_IDLE),
    )
}

/// Last remote desktop error, or `""`.
#[no_mangle]
pub extern "C" fn tetherly_rd_last_error() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let err = clone_rd_viewer()
                .and_then(|h| h.last_error())
                .unwrap_or_default();
            string_to_c(&err)
        },
    )
}

/// Packed remote desktop resolution: high 32 bits = width, low 32 bits = height.
#[no_mangle]
pub extern "C" fn tetherly_rd_screen_size() -> u64 {
    ffi_guard(
        || 0,
        || {
            let (w, h) = clone_rd_viewer()
                .map(|rd| rd.screen_size())
                .unwrap_or((0, 0));
            ((w as u64) << 32) | (h as u64 & 0xFFFF_FFFF)
        },
    )
}

/// Remote display list snapshot JSON, or `""` before received.
#[no_mangle]
pub extern "C" fn tetherly_rd_displays_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let json = clone_rd_viewer()
                .map(|rd| rd.displays_json())
                .unwrap_or_default();
            string_to_c(&json)
        },
    )
}

/// Switch active remote display by ID.
#[no_mangle]
pub extern "C" fn tetherly_rd_switch_display(display_id: u8) {
    ffi_guard(
        || (),
        || {
            if let Some(rd) = clone_rd_viewer() {
                rd.switch_display(display_id);
            }
        },
    );
}

/// Update streaming quality preset on the fly.
#[no_mangle]
pub extern "C" fn tetherly_rd_set_preset(preset: *const c_char) {
    ffi_guard(
        || (),
        || {
            let preset_str = read_cstr_opt(preset);
            if let Some(rd) = clone_rd_viewer() {
                rd.set_preset(&preset_str);
            }
        },
    );
}

/// Request an immediate H.264 IDR keyframe from the remote desktop.
#[no_mangle]
pub extern "C" fn tetherly_rd_request_keyframe() {
    ffi_guard(
        || (),
        || {
            if let Some(rd) = clone_rd_viewer() {
                rd.request_keyframe();
            }
        },
    );
}

/// Block up to `timeout_ms` for the next H.264 Annex-B access unit with `gen > after_gen`.
#[no_mangle]
pub extern "C" fn tetherly_rd_poll_h264(after_gen: u64, timeout_ms: u32) -> TetherlyBytes {
    ffi_guard(
        || TetherlyBytes {
            ptr: ptr::null_mut(),
            len: 0,
        },
        || {
            let Some(rd) = clone_rd_viewer() else {
                return TetherlyBytes {
                    ptr: ptr::null_mut(),
                    len: 0,
                };
            };
            let bytes = rd.poll_h264_packed(after_gen, Duration::from_millis(timeout_ms as u64));
            vec_to_tetherly_bytes(bytes)
        },
    )
}

/// Send normalized pointer position in `0..=10000` coordinates.
#[no_mangle]
pub extern "C" fn tetherly_rd_send_move(x: i32, y: i32) {
    ffi_guard(
        || (),
        || {
            if let Some(rd) = clone_rd_viewer() {
                rd.send_move(x, y);
            }
        },
    );
}

/// Send mouse button press/release (`TETHERLY_BTN_*`).
#[no_mangle]
pub extern "C" fn tetherly_rd_send_button(mask: u8, down: bool) {
    ffi_guard(
        || (),
        || {
            if let Some(rd) = clone_rd_viewer() {
                rd.send_button(mask, down);
            }
        },
    );
}

/// Send mouse scroll wheel deltas.
#[no_mangle]
pub extern "C" fn tetherly_rd_send_wheel(dx: i16, dy: i16) {
    ffi_guard(
        || (),
        || {
            if let Some(rd) = clone_rd_viewer() {
                rd.send_wheel(dx, dy);
            }
        },
    );
}

/// Send virtual key event with `TETHERLY_MOD_*` bitmask.
#[no_mangle]
pub extern "C" fn tetherly_rd_send_key(vk_code: u16, down: bool, mods: u8) {
    ffi_guard(
        || (),
        || {
            if let Some(rd) = clone_rd_viewer() {
                rd.send_key(vk_code, down, mods);
            }
        },
    );
}

/// Forward UTF-8 Unicode text to the remote desktop.
#[no_mangle]
pub extern "C" fn tetherly_rd_send_text(text: *const c_char) {
    ffi_guard(
        || (),
        || {
            if let Ok(s) = read_cstr_required(text, "text") {
                if let Some(rd) = clone_rd_viewer() {
                    rd.send_text(&s);
                }
            }
        },
    );
}

/// Start Phone -> Desktop reverse screen mirror host.
#[no_mangle]
pub extern "C" fn tetherly_mirror_start(
    width: u32,
    height: u32,
    allow_control: bool,
    pull_session_id: *const c_char,
) -> *mut c_char {
    ffi_guard(
        || string_to_c("internal panic in tetherly_mirror_start"),
        || {
            let pull_raw = read_cstr_opt(pull_session_id);
            let pull_session_id = if pull_raw.trim().is_empty() {
                None
            } else {
                Some(pull_raw.trim().to_string())
            };
            let cfg = MirrorHostConfig {
                width,
                height,
                allow_control,
                pull_session_id,
            };
            let msg = match clone_session() {
                None => "no active control session".to_string(),
                Some(sess) => {
                    take_and_stop(&MIRROR_HOST, |old| old.stop());
                    match MirrorHostHandle::start(&sess, cfg) {
                        Ok(handle) => {
                            replace_handle(&MIRROR_HOST, handle, |old| old.stop());
                            String::new()
                        }
                        Err(e) => e,
                    }
                }
            };
            string_to_c(&msg)
        },
    )
}

/// Stop the active reverse screen mirror host.
#[no_mangle]
pub extern "C" fn tetherly_mirror_stop() {
    ffi_guard(
        || (),
        || {
            take_and_stop(&MIRROR_HOST, |mirror| mirror.stop());
        },
    );
}

/// Current reverse screen mirror state (`TETHERLY_MIRROR_*`).
#[no_mangle]
pub extern "C" fn tetherly_mirror_state() -> i32 {
    ffi_guard(
        || MIRROR_IDLE,
        || {
            clone_mirror_host()
                .map(|h| h.state_code())
                .unwrap_or(MIRROR_IDLE)
        },
    )
}

/// Last reverse screen mirror error, or `""`.
#[no_mangle]
pub extern "C" fn tetherly_mirror_last_error() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let err = clone_mirror_host()
                .and_then(|h| h.last_error())
                .unwrap_or_default();
            string_to_c(&err)
        },
    )
}

/// Push one H.264 Annex-B frame from ReplayKit/VideoToolbox to the connected desktop.
#[no_mangle]
pub extern "C" fn tetherly_mirror_push_h264(
    width: u32,
    height: u32,
    is_idr: bool,
    annex_b_ptr: *const u8,
    annex_b_len: usize,
) -> bool {
    ffi_guard(
        || false,
        || {
            if annex_b_ptr.is_null() || annex_b_len == 0 || annex_b_len > MAX_MIRROR_ANNEX_B_BYTES {
                return false;
            }
            let bytes = unsafe { std::slice::from_raw_parts(annex_b_ptr, annex_b_len) }.to_vec();
            clone_mirror_host().is_some_and(|m| m.push_h264_frame(width, height, is_idr, bytes))
        },
    )
}

/// Drain pending encoder directive JSON, or `""` when none are pending.
#[no_mangle]
pub extern "C" fn tetherly_mirror_take_directive_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let json = clone_mirror_host()
                .map(|m| m.take_directive_json())
                .unwrap_or_default();
            string_to_c(&json)
        },
    )
}

/// Drain inbound reverse-control input events as a JSON array, or `""` when empty.
#[no_mangle]
pub extern "C" fn tetherly_mirror_take_inputs_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let json = clone_mirror_host()
                .map(|m| m.take_inputs_json())
                .unwrap_or_default();
            string_to_c(&json)
        },
    )
}

/// Block up to `timeout_ms` for the next PCM S16LE audio chunk with `gen > after_gen`.
#[no_mangle]
pub extern "C" fn tetherly_rd_poll_audio(after_gen: u64, timeout_ms: u64) -> TetherlyBytes {
    ffi_guard(
        || TetherlyBytes {
            ptr: ptr::null_mut(),
            len: 0,
        },
        || {
            let Some(rd) = clone_rd_viewer() else {
                return TetherlyBytes {
                    ptr: ptr::null_mut(),
                    len: 0,
                };
            };
            match rd.poll_audio(after_gen, timeout_ms) {
                Some(bytes) => vec_to_tetherly_bytes(bytes),
                None => TetherlyBytes {
                    ptr: ptr::null_mut(),
                    len: 0,
                },
            }
        },
    )
}

/// Push one PCM S16LE audio chunk from ReplayKit/AudioRecord to the connected desktop.
#[no_mangle]
pub extern "C" fn tetherly_mirror_push_audio(
    pts_us: u64,
    sample_rate: u32,
    channels: u8,
    pcm_ptr: *const u8,
    pcm_len: usize,
) -> bool {
    ffi_guard(
        || false,
        || {
            if pcm_ptr.is_null() || pcm_len == 0 || pcm_len > MAX_MIRROR_AUDIO_BYTES {
                return false;
            }
            let pcm = unsafe { std::slice::from_raw_parts(pcm_ptr, pcm_len) };
            clone_mirror_host().is_some_and(|m| m.push_audio(pts_us, sample_rate, channels, pcm))
        },
    )
}

/// Start a Mobile -> Desktop file transfer from local `path`.
/// `display_name` may be NULL or empty.
/// Returns JSON `{"ok":true,"transfer_id":"tr_...","error":""}` or
/// `{"ok":false,"transfer_id":"","error":"..."}`; release with `tetherly_string_free()`.
#[no_mangle]
pub extern "C" fn tetherly_send_file(
    path: *const c_char,
    display_name: *const c_char,
) -> *mut c_char {
    ffi_guard(
        || string_to_c(&send_file_result_to_json(Err("internal panic".to_string()))),
        || {
            let res = match read_cstr_required(path, "path") {
                Ok(path_str) => {
                    let disp_raw = read_cstr_opt(display_name);
                    let disp_opt = if disp_raw.trim().is_empty() {
                        None
                    } else {
                        Some(disp_raw)
                    };
                    match clone_session() {
                        Some(sess) => sess.send_file(Path::new(&path_str), disp_opt.as_deref()),
                        None => Err("no active control session".to_string()),
                    }
                }
                Err(e) => Err(e),
            };
            string_to_c(&send_file_result_to_json(res))
        },
    )
}

/// Send an HTTP/HTTPS URL handoff request to the connected peer.
#[no_mangle]
pub extern "C" fn tetherly_send_handoff(url: *const c_char, title: *const c_char) -> bool {
    ffi_guard(
        || false,
        || {
            let Ok(url_str) = read_cstr_required(url, "url") else {
                return false;
            };
            let title_raw = read_cstr_opt(title);
            let title_opt = if title_raw.trim().is_empty() {
                None
            } else {
                Some(title_raw)
            };
            clone_session().is_some_and(|s| s.send_handoff(&url_str, title_opt.as_deref()))
        },
    )
}

/// Send a remote media playback/volume command to the connected peer.
#[no_mangle]
pub extern "C" fn tetherly_send_media_command(command: *const c_char) -> bool {
    ffi_guard(
        || false,
        || {
            let Ok(cmd) = read_cstr_required(command, "command") else {
                return false;
            };
            clone_session().is_some_and(|s| s.send_media_command(&cmd))
        },
    )
}

/// Enable or disable remote-desktop audio capability on subsequent RD sessions.
#[no_mangle]
pub extern "C" fn tetherly_rd_set_audio_enabled(enabled: bool) {
    ffi_guard(
        || (),
        || {
            set_audio_enabled(enabled);
        },
    );
}

/// Drain inbound Desktop -> Mobile URL handoffs as a JSON array (`"[]"` when empty).
#[no_mangle]
pub extern "C" fn tetherly_take_handoffs_json() -> *mut c_char {
    ffi_guard(
        || string_to_c("[]"),
        || {
            let json = clone_session()
                .map(|h| h.take_handoffs_json())
                .unwrap_or_else(|| "[]".to_string());
            string_to_c(&json)
        },
    )
}

/// Return the latest sanitized Desktop -> Mobile media playback snapshot as JSON, or `""` when unavailable.
#[no_mangle]
pub extern "C" fn tetherly_media_state_json() -> *mut c_char {
    ffi_guard(
        || string_to_c(""),
        || {
            let json = clone_session()
                .map(|h| h.media_state_json())
                .unwrap_or_default();
            string_to_c(&json)
        },
    )
}

/// Drain inbound Desktop -> Mobile locate request/stop events as a JSON array (`"[]"` when empty).
#[no_mangle]
pub extern "C" fn tetherly_take_locate_events_json() -> *mut c_char {
    ffi_guard(
        || string_to_c("[]"),
        || {
            let json = clone_session()
                .map(|h| h.take_locate_events_json())
                .unwrap_or_else(|| "[]".to_string());
            string_to_c(&json)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    static FFI_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn take_c_str(ptr: *mut c_char) -> String {
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        tetherly_string_free(ptr);
        s
    }

    #[test]
    fn c_ffi_init_parse_uri_host_crud_and_state_getters() {
        let _guard = FFI_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        tetherly_detach();
        *INIT_CFG.lock().unwrap_or_else(|e| e.into_inner()) = None;

        // Free null pointers safely.
        tetherly_string_free(ptr::null_mut());
        tetherly_bytes_free(TetherlyBytes {
            ptr: ptr::null_mut(),
            len: 0,
        });

        // Before init, getters report idle / empty.
        assert_eq!(tetherly_state(), STATE_IDLE);
        assert_eq!(tetherly_rd_state(), RD_IDLE);
        assert_eq!(tetherly_mirror_state(), MIRROR_IDLE);
        assert_eq!(take_c_str(tetherly_connected_peer()), "");
        assert_eq!(take_c_str(tetherly_last_error()), "");
        assert_eq!(take_c_str(tetherly_active_addr()), "");
        assert_eq!(take_c_str(tetherly_route_kind()), "");
        assert_eq!(take_c_str(tetherly_peer_platform()), "");
        assert_eq!(take_c_str(tetherly_list_hosts()), "[]");
        assert_eq!(take_c_str(tetherly_take_received_files_json()), "");
        assert_eq!(take_c_str(tetherly_file_transfers_json()), "[]");
        assert_eq!(take_c_str(tetherly_take_handoffs_json()), "[]");
        assert_eq!(take_c_str(tetherly_media_state_json()), "");
        assert_eq!(take_c_str(tetherly_take_locate_events_json()), "[]");
        assert_eq!(tetherly_rtt_ms(), -1);
        tetherly_on_network_changed();
        assert!(!tetherly_cancel_file_transfer(ptr::null()));
        let missing_tid = CString::new("missing").unwrap();
        assert!(!tetherly_cancel_file_transfer(missing_tid.as_ptr()));
        assert_eq!(take_c_str(tetherly_local_device_id()), "");
        assert!(!tetherly_send_clip(ptr::null()));
        assert!(!tetherly_reject_pull_mirror(ptr::null(), ptr::null()));

        let polled = tetherly_rd_poll_h264(0, 1);
        assert!(polled.ptr.is_null());
        assert_eq!(polled.len, 0);
        tetherly_bytes_free(polled);

        let polled_audio = tetherly_rd_poll_audio(0, 1);
        assert!(polled_audio.ptr.is_null());
        assert_eq!(polled_audio.len, 0);
        tetherly_bytes_free(polled_audio);

        assert!(!tetherly_mirror_push_audio(0, 48_000, 2, ptr::null(), 0));
        let dummy_pcm = [0u8; 4];
        assert!(!tetherly_mirror_push_audio(
            0,
            48_000,
            2,
            dummy_pcm.as_ptr(),
            dummy_pcm.len()
        ));

        let send_file_null = take_c_str(tetherly_send_file(ptr::null(), ptr::null()));
        let send_file_json: serde_json::Value = serde_json::from_str(&send_file_null).unwrap();
        assert_eq!(send_file_json["ok"], false);
        assert_eq!(send_file_json["transfer_id"], "");
        let missing_path = CString::new("/nonexistent/file.bin").unwrap();
        let send_file_disconn = take_c_str(tetherly_send_file(missing_path.as_ptr(), ptr::null()));
        let send_file_disconn_json: serde_json::Value =
            serde_json::from_str(&send_file_disconn).unwrap();
        assert_eq!(send_file_disconn_json["ok"], false);

        assert!(!tetherly_send_handoff(ptr::null(), ptr::null()));
        let https_url = CString::new("https://example.com").unwrap();
        assert!(!tetherly_send_handoff(https_url.as_ptr(), ptr::null()));
        assert!(!tetherly_send_media_command(ptr::null()));
        let play_cmd = CString::new("play_pause").unwrap();
        assert!(!tetherly_send_media_command(play_cmd.as_ptr()));
        tetherly_rd_set_audio_enabled(false);
        assert!(!crate::rd_viewer::is_audio_enabled());
        tetherly_rd_set_audio_enabled(true);
        assert!(crate::rd_viewer::is_audio_enabled());

        // Null data_dir fails cleanly.
        let init_null = take_c_str(tetherly_init(ptr::null(), ptr::null(), ptr::null()));
        assert!(!init_null.is_empty());

        let dir = std::env::temp_dir().join(format!("tetherly-cffi-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let c_dir = CString::new(dir.to_string_lossy().as_ref()).unwrap();
        let c_name = CString::new("iPhoneTest").unwrap();
        let c_plat = CString::new("ios").unwrap();
        assert_eq!(
            take_c_str(tetherly_init(
                c_dir.as_ptr(),
                c_name.as_ptr(),
                c_plat.as_ptr()
            )),
            ""
        );

        let local_id = take_c_str(tetherly_local_device_id());
        assert!(
            local_id.starts_with("tdev_"),
            "unexpected local_id: {local_id}"
        );
        assert_eq!(take_c_str(tetherly_local_device_id()), local_id);

        // parse_pair_uri with relay fields.
        let c_uri = CString::new(
            "tetherly://pair?addrs=192.168.1.50&port=45717&pin=12345678&name=Mac&relay=relay.example.com%3A45721&device_id=tdev_mac&relay_token=tok1",
        )
        .unwrap();
        let parsed_json = take_c_str(tetherly_parse_pair_uri(c_uri.as_ptr()));
        let parsed: serde_json::Value = serde_json::from_str(&parsed_json).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["relay_server"], "relay.example.com:45721");
        assert_eq!(parsed["relay_token"], "tok1");
        assert_eq!(parsed["device_id"], "tdev_mac");

        // Null URI returns ok=false JSON.
        let bad_json = take_c_str(tetherly_parse_pair_uri(ptr::null()));
        let bad: serde_json::Value = serde_json::from_str(&bad_json).unwrap();
        assert_eq!(bad["ok"], false);

        // Save, list, and delete host.
        let host_json = CString::new(
            r#"{
                "id":"mac-1",
                "name":"Mac Studio",
                "addrs":["192.168.1.50"],
                "port":45717,
                "device_id":"tdev_mac",
                "auto_connect":true,
                "relay_server":"relay.example.com:45721",
                "relay_token":"tok1"
            }"#,
        )
        .unwrap();
        assert_eq!(take_c_str(tetherly_save_host(host_json.as_ptr())), "");
        let list_json = take_c_str(tetherly_list_hosts());
        let hosts: Vec<serde_json::Value> = serde_json::from_str(&list_json).unwrap();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0]["id"], "mac-1");
        assert_eq!(hosts[0]["relay_server"], "relay.example.com:45721");

        // Attach host with bad PIN rejects cleanly; valid attach starts session then detaches.
        let bad_pin = CString::new("12").unwrap();
        assert!(!take_c_str(tetherly_attach_host(host_json.as_ptr(), bad_pin.as_ptr())).is_empty());

        let good_pin = CString::new("12345678").unwrap();
        assert_eq!(
            take_c_str(tetherly_attach_host(host_json.as_ptr(), good_pin.as_ptr())),
            ""
        );
        assert_eq!(tetherly_rtt_ms(), -1);
        assert_eq!(take_c_str(tetherly_file_transfers_json()), "[]");
        assert!(!tetherly_cancel_file_transfer(missing_tid.as_ptr()));
        tetherly_on_network_changed();
        tetherly_detach();
        assert_eq!(tetherly_state(), STATE_IDLE);

        // Delete host.
        let c_id = CString::new("mac-1").unwrap();
        assert_eq!(take_c_str(tetherly_delete_host(c_id.as_ptr())), "");
        assert_eq!(take_c_str(tetherly_list_hosts()), "[]");

        // Byte buffer roundtrip helper.
        let buf = vec_to_tetherly_bytes(vec![1, 2, 3, 4]);
        assert!(!buf.ptr.is_null());
        assert_eq!(buf.len, 4);
        tetherly_bytes_free(buf);

        *INIT_CFG.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ffi_guard_evaluates_fallback_only_on_panic() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fallback_calls = AtomicUsize::new(0);
        let ok = ffi_guard(
            || {
                fallback_calls.fetch_add(1, Ordering::SeqCst);
                string_to_c("panic-fallback")
            },
            || string_to_c("normal-ok"),
        );
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
        assert_eq!(take_c_str(ok), "normal-ok");

        let panicked = ffi_guard(
            || {
                fallback_calls.fetch_add(1, Ordering::SeqCst);
                string_to_c("panic-fallback")
            },
            || -> *mut c_char { panic!("boom in ffi_guard test") },
        );
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);
        assert_eq!(take_c_str(panicked), "panic-fallback");
    }

    #[test]
    fn replace_handle_stops_displaced_handle_outside_slot_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let slot: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));

        replace_handle(&slot, first.clone(), |old| {
            assert!(
                slot.try_lock().is_ok(),
                "slot lock must be released before stop"
            );
            old.store(true, Ordering::SeqCst);
        });
        assert!(!first.load(Ordering::SeqCst));

        replace_handle(&slot, second.clone(), |old| {
            assert!(
                slot.try_lock().is_ok(),
                "slot lock must be released before stop"
            );
            old.store(true, Ordering::SeqCst);
        });
        assert!(first.load(Ordering::SeqCst));
        assert!(!second.load(Ordering::SeqCst));

        take_and_stop(&slot, |old| {
            assert!(
                slot.try_lock().is_ok(),
                "slot lock must be released before stop"
            );
            old.store(true, Ordering::SeqCst);
        });
        assert!(second.load(Ordering::SeqCst));
        assert!(slot.lock().unwrap().is_none());
    }
}
