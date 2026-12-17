// SPDX-License-Identifier: Apache-2.0 OR MIT
//! JNI surface for `app.tetherly.NativeBridge`. Thin: parse Java strings, call
//! the client/viewer/mirror handles, store handles in process-wide slots. No
//! crypto or wire logic lives here. Companion to `NativeBridge.kt`.
//!
//! `#[no_mangle]` is the one place this crate exempts itself from the workspace
//! `unsafe_code` lint; the JNI ABI requires a fixed symbol name.

#![allow(unsafe_code)]

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use jni::objects::{JByteArray, JClass, JString};
use jni::sys::{jboolean, jint, jlong, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use tetherly_core::NotifyPush;

use crate::c_ffi::{MAX_MIRROR_ANNEX_B_BYTES, MAX_MIRROR_AUDIO_BYTES};
use crate::client::{
    load_or_create_device_id, send_file_result_to_json, AndroidClient, RelayTarget, SessionHandle,
};
use crate::mirror_host::{MirrorHostConfig, MirrorHostHandle, MIRROR_IDLE};
use crate::qr::{parse_pair_uri, PairUri};
use crate::rd_viewer::{set_audio_enabled, RemoteViewerHandle, RD_IDLE};
use crate::store::{delete_host, load_hosts, upsert_host, SavedHost};

/// The one live session. `nativeAttach`/`nativeAttachMulti` replaces it; `nativeStop` clears it.
static SESSION: Mutex<Option<SessionHandle>> = Mutex::new(None);
/// Local (device_id, id_pk) for UI display. Set by `nativeAttach`/`nativeAttachMulti`.
static LOCAL_ID: Mutex<Option<(String, [u8; 32])>> = Mutex::new(None);
/// Active remote desktop viewer handle (phone -> desktop).
static RD_VIEWER: Mutex<Option<RemoteViewerHandle>> = Mutex::new(None);
/// Active reverse mirror host handle (phone -> desktop).
static MIRROR_HOST: Mutex<Option<MirrorHostHandle>> = Mutex::new(None);

fn read(env: &mut JNIEnv<'_>, s: &JString<'_>) -> String {
    if s.is_null() {
        return String::new();
    }
    match env.get_string(s) {
        Ok(j) => j.into(),
        Err(_) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            String::new()
        }
    }
}

fn read_bytes_bounded(env: &JNIEnv<'_>, arr: &JByteArray<'_>, max_bytes: usize) -> Option<Vec<u8>> {
    if arr.is_null() {
        return None;
    }
    let len = match env.get_array_length(arr) {
        Ok(n) => n,
        Err(_) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            return None;
        }
    };
    if len <= 0 || (len as usize) > max_bytes {
        return None;
    }
    match env.convert_byte_array(arr) {
        Ok(v) => Some(v),
        Err(_) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            None
        }
    }
}

fn jni_guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(fallback)
}

fn new_jstring<'local>(env: &mut JNIEnv<'local>, s: &str) -> JString<'local> {
    match env.new_string(s) {
        Ok(js) => js,
        Err(_) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            JString::default()
        }
    }
}

fn new_jbyte_array<'local>(env: &JNIEnv<'local>, bytes: &[u8]) -> JByteArray<'local> {
    match env.byte_array_from_slice(bytes) {
        Ok(arr) => arr,
        Err(_) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            JByteArray::default()
        }
    }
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

fn clean_device_name(device_name: &str) -> &str {
    let trimmed = device_name.trim();
    if trimmed.is_empty() {
        "Android"
    } else {
        trimmed
    }
}

fn attach_inner(
    data_dir: &str,
    host: &str,
    port: u16,
    pin: &str,
    device_name: &str,
) -> Result<(String, [u8; 32]), String> {
    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|e| format!("bad address {host}:{port}: {e}"))?;
    attach_multi_inner(data_dir, vec![addr], pin, device_name)
}

fn attach_multi_inner(
    data_dir: &str,
    addrs: Vec<SocketAddr>,
    pin: &str,
    device_name: &str,
) -> Result<(String, [u8; 32]), String> {
    if addrs.is_empty() {
        return Err("no valid addresses provided".to_string());
    }
    let pin_digits = if pin.is_empty() {
        None
    } else {
        Some(tetherly_core::pin::parse_pin(pin).map_err(|e| format!("bad PIN: {e}"))?)
    };
    let client = AndroidClient::load_or_create(data_dir, clean_device_name(device_name))
        .map_err(|e| e.to_string())?;
    let device_id = client.device_id().as_str().to_string();
    let id_pk = client.id_pk();
    stop_all_subchannels();
    take_and_stop(&SESSION, |old| old.stop());
    let handle = client
        .start_multi_with_relay(addrs, None, pin_digits, false)
        .map_err(|e| e.to_string())?;
    replace_handle(&SESSION, handle, |old| old.stop());
    {
        let mut id = LOCAL_ID.lock().unwrap_or_else(|e| e.into_inner());
        *id = Some((device_id.clone(), id_pk));
    }
    Ok((device_id, id_pk))
}

fn attach_host_inner(
    data_dir: &str,
    host: SavedHost,
    pin: &str,
    device_name: &str,
) -> Result<(String, [u8; 32]), String> {
    let addrs = host.ordered_addrs();
    let relay = host.relay_addr.as_ref().map(|relay_addr| RelayTarget {
        relay_addr: relay_addr.clone(),
        target_device_id: host.device_id.clone(),
        relay_token: host.relay_token.clone(),
    });
    if addrs.is_empty() && relay.is_none() {
        return Err("host has neither direct addresses nor relay_server".to_string());
    }
    let pin_digits = if pin.trim().is_empty() {
        None
    } else {
        Some(tetherly_core::pin::parse_pin(pin).map_err(|e| format!("bad PIN: {e}"))?)
    };
    let client = AndroidClient::load_or_create(data_dir, clean_device_name(device_name))
        .map_err(|e| e.to_string())?
        .with_host_id(&host.id);
    let device_id = client.device_id().as_str().to_string();
    let id_pk = client.id_pk();
    stop_all_subchannels();
    take_and_stop(&SESSION, |old| old.stop());
    let handle = client
        .start_multi_with_relay(addrs, relay, pin_digits, false)
        .map_err(|e| e.to_string())?;
    replace_handle(&SESSION, handle, |old| old.stop());
    {
        let mut id = LOCAL_ID.lock().unwrap_or_else(|e| e.into_inner());
        *id = Some((device_id.clone(), id_pk));
    }
    Ok((device_id, id_pk))
}

fn parse_addrs_csv(csv: &str, default_port: u16) -> Result<Vec<SocketAddr>, String> {
    let mut out = Vec::new();
    for raw in csv.split(',') {
        let entry = raw.trim();
        if entry.is_empty() {
            continue;
        }
        let sa = if let Ok(sa) = entry.parse::<SocketAddr>() {
            sa
        } else if let Ok(ip) = entry.parse::<IpAddr>() {
            SocketAddr::new(ip, default_port)
        } else {
            return Err(format!("bad address '{entry}'"));
        };
        if !out.contains(&sa) {
            out.push(sa);
        }
    }
    if out.is_empty() {
        return Err("no valid addresses provided".to_string());
    }
    Ok(out)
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

/// Start (or restart) the session. Returns an empty string on success, else a
/// human-readable error for the UI. Never returns secret material.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeAttach<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
    host: JString<'local>,
    port: jint,
    pin: JString<'local>,
    device_name: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let data_dir = read(&mut env, &data_dir);
        let host = read(&mut env, &host);
        let pin = read(&mut env, &pin);
        let device_name = read(&mut env, &device_name);
        let port = u16::try_from(port)
            .ok()
            .filter(|&p| p != 0)
            .unwrap_or(45717);
        let msg = match attach_inner(&data_dir, &host, port, &pin, &device_name) {
            Ok(_) => String::new(),
            Err(e) => e,
        };
        new_jstring(&mut env, &msg)
    })
}

/// Start (or restart) a multi-endpoint session with ordered failover addresses.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeAttachMulti<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
    addrs_csv: JString<'local>,
    port: jint,
    pin: JString<'local>,
    device_name: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let data_dir = read(&mut env, &data_dir);
        let addrs_csv = read(&mut env, &addrs_csv);
        let pin = read(&mut env, &pin);
        let device_name = read(&mut env, &device_name);
        let default_port = u16::try_from(port)
            .ok()
            .filter(|&p| p != 0)
            .unwrap_or(45717);
        let msg = match parse_addrs_csv(&addrs_csv, default_port)
            .and_then(|addrs| attach_multi_inner(&data_dir, addrs, &pin, &device_name))
        {
            Ok(_) => String::new(),
            Err(e) => e,
        };
        new_jstring(&mut env, &msg)
    })
}

/// Start (or restart) a session from a serialized `SavedHost` JSON (supports relay failover).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeAttachHost<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
    host_json: JString<'local>,
    pin: JString<'local>,
    device_name: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let data_dir = read(&mut env, &data_dir);
        let host_json = read(&mut env, &host_json);
        let pin = read(&mut env, &pin);
        let device_name = read(&mut env, &device_name);
        let msg = match SavedHost::from_json_str(&host_json)
            .and_then(|host| attach_host_inner(&data_dir, host, &pin, &device_name))
        {
            Ok(_) => String::new(),
            Err(e) => e,
        };
        new_jstring(&mut env, &msg)
    })
}

/// Return the persisted local `tdev_...` device ID (creating the identity if absent).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeLocalDeviceId<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let dir = read(&mut env, &data_dir);
        let id = load_or_create_device_id(Path::new(&dir)).unwrap_or_default();
        new_jstring(&mut env, &id)
    })
}

/// Parse a QR pairing URI into JSON:
/// `{"ok":bool,"addrs":[...],"port":u16,"pin":"...","name":"...","error":"..."}`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeParsePairUri<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    uri: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let raw = read(&mut env, &uri);
        let json = match parse_pair_uri(&raw) {
            Ok(parsed) => parsed.to_json_value().to_string(),
            Err(err) => PairUri::error_json(&err).to_string(),
        };
        new_jstring(&mut env, &json)
    })
}

/// List persisted hosts as a JSON array of `SavedHost`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeListHosts<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let dir = read(&mut env, &data_dir);
        let hosts = load_hosts(Path::new(&dir));
        let json = SavedHost::hosts_to_json_string(&hosts);
        new_jstring(&mut env, &json)
    })
}

/// Upsert one `SavedHost` serialized as JSON. Returns `""` on success, else error.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeSaveHost<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
    host_json: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let dir = read(&mut env, &data_dir);
        let host_json = read(&mut env, &host_json);
        let msg = match SavedHost::from_json_str(&host_json)
            .and_then(|host| upsert_host(Path::new(&dir), host).map_err(|e| e.to_string()))
        {
            Ok(_) => String::new(),
            Err(e) => e,
        };
        new_jstring(&mut env, &msg)
    })
}

/// Delete a saved host by ID. Returns `""` on success, else error.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeDeleteHost<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    data_dir: JString<'local>,
    host_id: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let dir = read(&mut env, &data_dir);
        let host_id = read(&mut env, &host_id);
        let msg = match delete_host(Path::new(&dir), &host_id) {
            Ok(_) => String::new(),
            Err(e) => e.to_string(),
        };
        new_jstring(&mut env, &msg)
    })
}

/// Queue one notification. Ignored when no session is connected.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeSendNotify<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    uid: JString<'local>,
    app_id: JString<'local>,
    app_name: JString<'local>,
    title: JString<'local>,
    body: JString<'local>,
    ts: jlong,
) {
    jni_guard((), || {
        let push = NotifyPush {
            uid: read(&mut env, &uid),
            app_id: read(&mut env, &app_id),
            app_name: read(&mut env, &app_name),
            title: read(&mut env, &title),
            body: read(&mut env, &body),
            ts: ts.max(0) as u64,
            actions: vec!["copy".into(), "dismiss".into()],
        };
        if let Some(handle) = clone_session() {
            let _ = handle.notify(push);
        }
    });
}

/// Queue a clipboard text update to the connected peer. Never logs `text`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeSendClip<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let text = read(&mut env, &text);
        let ok = clone_session().is_some_and(|h| h.send_clip(text));
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

/// Drain inbound clipboard text items as a JSON string array, or `""` when empty.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeTakeClips<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let clips = clone_session().map(|h| h.take_clips()).unwrap_or_default();
        let json = if clips.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&clips).unwrap_or_default()
        };
        new_jstring(&mut env, &json)
    })
}

/// Drain desktop-initiated `PullMirror` requests as JSON, or `""` when empty.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeTakePullMirrorRequests<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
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
        new_jstring(&mut env, &json)
    })
}

/// Drain completed inbound files/APKs as JSON, or `""` when empty.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeTakeReceivedFiles<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_session()
            .map(|h| h.take_received_files_json())
            .unwrap_or_default();
        new_jstring(&mut env, &json)
    })
}

/// Snapshot active and recent inbound/outbound file transfers as a JSON array (`"[]"` when empty).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeFileTransfersJson<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_session()
            .map(|h| h.file_transfers_json())
            .unwrap_or_else(|| "[]".to_string());
        new_jstring(&mut env, &json)
    })
}

/// Cancel an active inbound or outbound file transfer by `transfer_id`. Returns `JNI_TRUE` if cancelled.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeCancelFileTransfer<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    transfer_id: JString<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let tid = read(&mut env, &transfer_id);
        let ok = clone_session().is_some_and(|h| h.cancel_file_transfer(&tid));
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

/// Reject a desktop-initiated `PullMirror` request. Returns true if queued.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRejectPullMirror<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    session_id: JString<'local>,
    reason: JString<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let sid = read(&mut env, &session_id);
        let reason = read(&mut env, &reason);
        let ok = clone_session().is_some_and(|h| h.reject_pull_mirror(&sid, &reason));
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

/// Local device_id, or empty before `nativeAttach`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeDeviceId<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let id = LOCAL_ID
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(d, _)| d.clone())
            .unwrap_or_default();
        new_jstring(&mut env, &id)
    })
}

/// Local Ed25519 public key (32 bytes), or an empty array before `nativeAttach`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeIdPk<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JByteArray<'local> {
    jni_guard(JByteArray::default(), || {
        let pk = LOCAL_ID
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|(_, pk)| pk.to_vec())
            .unwrap_or_default();
        new_jbyte_array(&env, &pk)
    })
}

/// Connection state code (0 idle, 1 connecting, 2 connected, 3 error).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeState(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    jni_guard(crate::client::STATE_ERROR, || {
        SESSION
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| h.state_code())
            .unwrap_or(crate::client::STATE_IDLE)
    })
}

/// Last connection error, or empty. Never contains secret material.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeLastError<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let e = SESSION
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|h| h.last_error())
            .unwrap_or_default();
        new_jstring(&mut env, &e)
    })
}

/// Connected peer platform string (`"windows"`, `"macos"`, `"linux"`, ...), or empty.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativePeerPlatform<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let p = clone_session()
            .and_then(|h| h.peer_platform())
            .unwrap_or_default();
        new_jstring(&mut env, &p)
    })
}

/// Active connected socket or relay address, or empty.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeActiveAddr<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let addr = clone_session()
            .map(|h| h.active_endpoint())
            .unwrap_or_default();
        new_jstring(&mut env, &addr)
    })
}

/// Active route kind (`"LAN"`, `"EasyTier"`, `"Relay"`, or `""`).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRouteKind<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let kind = clone_session().map(|h| h.route_kind()).unwrap_or_default();
        new_jstring(&mut env, &kind)
    })
}

/// Current control-channel round-trip time in milliseconds, or `-1` when unavailable.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRttMs(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    jni_guard(-1, || clone_session().map(|h| h.rtt_ms()).unwrap_or(-1))
}

/// Notify the active session that device network interfaces or reachability changed.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeOnNetworkChanged(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) {
    jni_guard((), || {
        if let Some(sess) = clone_session() {
            sess.on_network_changed();
        }
    });
}

/// Stop the session and clear the handle.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeStop(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) {
    jni_guard((), || {
        stop_all_subchannels();
        take_and_stop(&SESSION, |handle| handle.stop());
    });
}

/// Drain quick replies typed on the desktop since the last call, as a JSON
/// array of `{"uid","app_id","text"}`. Empty string when there are none.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeTakeReplies<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let replies = SESSION
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| h.take_replies())
            .unwrap_or_default();
        let json = if replies.is_empty() {
            String::new()
        } else {
            serde_json::to_string(&replies).unwrap_or_default()
        };
        new_jstring(&mut env, &json)
    })
}

/// Start the Phone -> Desktop remote viewer session. Returns `""` on success, else error.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdStart<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    preset: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let preset = read(&mut env, &preset);
        let msg = match clone_session() {
            None => "no active control session".to_string(),
            Some(sess) => {
                take_and_stop(&RD_VIEWER, |old| old.stop());
                match RemoteViewerHandle::start(&sess, preset) {
                    Ok(handle) => {
                        replace_handle(&RD_VIEWER, handle, |old| old.stop());
                        String::new()
                    }
                    Err(e) => e,
                }
            }
        };
        new_jstring(&mut env, &msg)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdStop(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) {
    jni_guard((), || {
        take_and_stop(&RD_VIEWER, |rd| rd.stop());
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdState(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    jni_guard(RD_IDLE, || {
        clone_rd_viewer().map(|h| h.state_code()).unwrap_or(RD_IDLE)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdLastError<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let err = clone_rd_viewer()
            .and_then(|h| h.last_error())
            .unwrap_or_default();
        new_jstring(&mut env, &err)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdScreenSize(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jlong {
    jni_guard(0, || {
        let (w, h) = clone_rd_viewer()
            .map(|rd| rd.screen_size())
            .unwrap_or((0, 0));
        (((w as u64) << 32) | (h as u64 & 0xFFFF_FFFF)) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdDisplays<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_rd_viewer()
            .map(|rd| rd.displays_json())
            .unwrap_or_default();
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdPollH264<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    after_gen: jlong,
    timeout_ms: jint,
) -> JByteArray<'local> {
    jni_guard(JByteArray::default(), || {
        let Some(rd) = clone_rd_viewer() else {
            return new_jbyte_array(&env, &[]);
        };
        let bytes = rd.poll_h264_packed(
            after_gen.max(0) as u64,
            Duration::from_millis(timeout_ms.max(0) as u64),
        );
        new_jbyte_array(&env, &bytes)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdPollAudio<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    after_gen: jlong,
    timeout_ms: jint,
) -> JByteArray<'local> {
    jni_guard(JByteArray::default(), || {
        let Some(rd) = clone_rd_viewer() else {
            return JByteArray::default();
        };
        match rd.poll_audio(after_gen.max(0) as u64, timeout_ms.max(0) as u64) {
            Some(bytes) => new_jbyte_array(&env, &bytes),
            None => JByteArray::default(),
        }
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSwitchDisplay(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    display_id: jint,
) {
    jni_guard((), || {
        if let Some(rd) = clone_rd_viewer() {
            rd.switch_display(display_id.clamp(0, u8::MAX as i32) as u8);
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSetPreset<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    preset: JString<'local>,
) {
    jni_guard((), || {
        let preset = read(&mut env, &preset);
        if let Some(rd) = clone_rd_viewer() {
            rd.set_preset(&preset);
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdRequestKeyframe(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) {
    jni_guard((), || {
        if let Some(rd) = clone_rd_viewer() {
            rd.request_keyframe();
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSendMove(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    x: jint,
    y: jint,
) {
    jni_guard((), || {
        if let Some(rd) = clone_rd_viewer() {
            rd.send_move(x, y);
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSendButton(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    mask: jint,
    down: jboolean,
) {
    jni_guard((), || {
        if let Some(rd) = clone_rd_viewer() {
            rd.send_button(mask.clamp(0, u8::MAX as i32) as u8, down != 0);
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSendWheel(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    dx: jint,
    dy: jint,
) {
    jni_guard((), || {
        if let Some(rd) = clone_rd_viewer() {
            rd.send_wheel(
                dx.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                dy.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            );
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSendKey(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    vk_code: jint,
    down: jboolean,
    mods: jint,
) {
    jni_guard((), || {
        if let Some(rd) = clone_rd_viewer() {
            rd.send_key(
                vk_code.clamp(0, u16::MAX as i32) as u16,
                down != 0,
                mods.clamp(0, u8::MAX as i32) as u8,
            );
        }
    });
}

/// Forward Unicode text input to the remote desktop. Never logs `text`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSendText<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
) {
    jni_guard((), || {
        let text = read(&mut env, &text);
        if let Some(rd) = clone_rd_viewer() {
            rd.send_text(&text);
        }
    });
}

/// Start Phone -> Desktop reverse mirror host. Returns `""` on success, else error.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorStart<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
    allow_control: jboolean,
    pull_session_id: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let pull_raw = read(&mut env, &pull_session_id);
        let pull_session_id = if pull_raw.trim().is_empty() {
            None
        } else {
            Some(pull_raw.trim().to_string())
        };
        let cfg = MirrorHostConfig {
            width: width.max(0) as u32,
            height: height.max(0) as u32,
            allow_control: allow_control != 0,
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
        new_jstring(&mut env, &msg)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorStop(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) {
    jni_guard((), || {
        take_and_stop(&MIRROR_HOST, |mirror| mirror.stop());
    });
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorState(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
) -> jint {
    jni_guard(MIRROR_IDLE, || {
        clone_mirror_host()
            .map(|h| h.state_code())
            .unwrap_or(MIRROR_IDLE)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorLastError<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let err = clone_mirror_host()
            .and_then(|h| h.last_error())
            .unwrap_or_default();
        new_jstring(&mut env, &err)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorPushH264<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    width: jint,
    height: jint,
    is_idr: jboolean,
    annex_b: JByteArray<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(bytes) = read_bytes_bounded(&env, &annex_b, MAX_MIRROR_ANNEX_B_BYTES) else {
            return JNI_FALSE;
        };
        let ok = clone_mirror_host().is_some_and(|m| {
            m.push_h264_frame(
                width.max(0) as u32,
                height.max(0) as u32,
                is_idr != 0,
                bytes,
            )
        });
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorTakeDirective<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_mirror_host()
            .map(|m| m.take_directive_json())
            .unwrap_or_default();
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorTakeInputs<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_mirror_host()
            .map(|m| m.take_inputs_json())
            .unwrap_or_default();
        new_jstring(&mut env, &json)
    })
}

#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMirrorPushAudio<'local>(
    env: JNIEnv<'local>,
    _class: JClass<'local>,
    pts_us: jlong,
    sample_rate: jint,
    channels: jint,
    pcm: JByteArray<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let Some(bytes) = read_bytes_bounded(&env, &pcm, MAX_MIRROR_AUDIO_BYTES) else {
            return JNI_FALSE;
        };
        let ok = clone_mirror_host().is_some_and(|m| {
            m.push_audio(
                pts_us.max(0) as u64,
                sample_rate.max(0) as u32,
                channels.clamp(0, u8::MAX as i32) as u8,
                &bytes,
            )
        });
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

/// Start a Mobile -> Desktop file transfer from local `path`.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeSendFile<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    path: JString<'local>,
    display_name: JString<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let path_str = read(&mut env, &path);
        let disp_raw = read(&mut env, &display_name);
        let disp_opt = if disp_raw.trim().is_empty() {
            None
        } else {
            Some(disp_raw)
        };
        let res = if path_str.trim().is_empty() {
            Err("path must not be empty".to_string())
        } else {
            match clone_session() {
                Some(sess) => sess.send_file(Path::new(&path_str), disp_opt.as_deref()),
                None => Err("no active control session".to_string()),
            }
        };
        new_jstring(&mut env, &send_file_result_to_json(res))
    })
}

/// Send an HTTP/HTTPS URL handoff request to the connected peer.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeSendHandoff<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    url: JString<'local>,
    title: JString<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let url_str = read(&mut env, &url);
        let title_raw = read(&mut env, &title);
        let title_opt = if title_raw.trim().is_empty() {
            None
        } else {
            Some(title_raw)
        };
        let ok = clone_session().is_some_and(|s| s.send_handoff(&url_str, title_opt.as_deref()));
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

/// Send a remote media command to the connected peer.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeSendMediaCommand<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
    command: JString<'local>,
) -> jboolean {
    jni_guard(JNI_FALSE, || {
        let cmd = read(&mut env, &command);
        let ok = clone_session().is_some_and(|s| s.send_media_command(&cmd));
        if ok {
            JNI_TRUE
        } else {
            JNI_FALSE
        }
    })
}

/// Enable or disable remote-desktop audio capability on subsequent RD sessions.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeRdSetAudioEnabled(
    _env: JNIEnv<'_>,
    _class: JClass<'_>,
    enabled: jboolean,
) {
    jni_guard((), || {
        set_audio_enabled(enabled != 0);
    });
}

/// Drain inbound Desktop -> Mobile URL handoffs as a JSON array (`"[]"` when empty).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeTakeHandoffs<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_session()
            .map(|h| h.take_handoffs_json())
            .unwrap_or_else(|| "[]".to_string());
        new_jstring(&mut env, &json)
    })
}

/// Return the latest sanitized Desktop -> Mobile media playback snapshot as JSON, or `""` when unavailable.
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeMediaState<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_session()
            .map(|h| h.media_state_json())
            .unwrap_or_default();
        new_jstring(&mut env, &json)
    })
}

/// Drain inbound Desktop -> Mobile locate request/stop events as a JSON array (`"[]"` when empty).
#[no_mangle]
pub extern "system" fn Java_app_tetherly_NativeBridge_nativeTakeLocateEvents<'local>(
    mut env: JNIEnv<'local>,
    _class: JClass<'local>,
) -> JString<'local> {
    jni_guard(JString::default(), || {
        let json = clone_session()
            .map(|h| h.take_locate_events_json())
            .unwrap_or_else(|| "[]".to_string());
        new_jstring(&mut env, &json)
    })
}
