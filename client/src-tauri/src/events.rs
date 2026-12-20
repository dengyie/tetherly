// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Shell-side event stream: ONE SSE connection to the daemon's
//! `/api/v1/events`, owned by this module (never the WebView), forwarded to
//! every window as `tetherly://event` payloads and `tetherly://link` state
//! (§5.2).
//!
//! Reconnect mirrors the SPA's HttpTransport policy: 1s → 2s → 5s → 10s
//! capped, resuming with `last_event_id` so the daemon replays or
//! re-snapshots. Frames arrive in the uniform envelope shape
//! `{seq, type, data}` and are re-emitted verbatim as JSON.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub const EVENT_CHANNEL: &str = "tetherly://event";
pub const LINK_CHANNEL: &str = "tetherly://link";
pub const LINK_DETAIL_CHANNEL: &str = "tetherly://link-detail";

/// What a window sees on `tetherly://link`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LinkState {
    Connecting,
    Live,
    Resyncing,
    Offline,
}

impl LinkState {
    pub fn as_str(&self) -> &'static str {
        match self {
            LinkState::Connecting => "connecting",
            LinkState::Live => "live",
            LinkState::Resyncing => "resyncing",
            LinkState::Offline => "offline",
        }
    }
}

/// Structured cause of an offline SSE link state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfflineReason {
    Refused,
    AuthFailed,
    TimedOut,
    Disconnected,
}

/// Rich link state emitted on `tetherly://link-detail` and returned by
/// `daemon_link_detail` / `reconnect_daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkDetail {
    pub state: String,
    pub reason: Option<OfflineReason>,
    pub last_error: Option<String>,
    pub since_ms: u64,
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug)]
struct LinkStateInner {
    state: Option<LinkState>,
    detail: LinkDetail,
}

impl Default for LinkStateInner {
    fn default() -> Self {
        Self {
            state: None,
            detail: LinkDetail {
                state: LinkState::Connecting.as_str().to_string(),
                reason: None,
                last_error: None,
                since_ms: now_epoch_ms(),
            },
        }
    }
}

/// The connection state as seen by the EMITTER, shared with the `link_state`
/// and `daemon_link_detail` commands. Tauri emits are broadcast-and-forget:
/// the WebView registers its JS listeners hundreds of ms after `setup` spawns
/// the SSE task, so the opening Connecting→Live transition lands before any
/// listener exists and the SPA would sit on its "connecting" default forever
/// (production 2026-11-23). The commands let the SPA PULL the current state
/// right after subscribing — the PUSH stays for later transitions.
#[derive(Debug, Default)]
pub struct LinkStateCell(std::sync::Mutex<LinkStateInner>);

impl LinkStateCell {
    pub fn set(&self, s: LinkState) {
        self.set_detail(s, None, None);
    }

    pub fn set_detail(
        &self,
        s: LinkState,
        reason: Option<OfflineReason>,
        last_error: Option<String>,
    ) {
        if let Ok(mut inner) = self.0.lock() {
            let keep_since = inner.state == Some(s)
                && (s != LinkState::Offline || inner.detail.reason == reason);
            let since_ms = if keep_since {
                inner.detail.since_ms
            } else {
                now_epoch_ms()
            };
            inner.state = Some(s);
            inner.detail = LinkDetail {
                state: s.as_str().to_string(),
                reason,
                last_error,
                since_ms,
            };
        }
    }

    pub fn get(&self) -> Option<LinkState> {
        self.0.lock().ok().and_then(|c| c.state)
    }

    pub fn detail(&self) -> LinkDetail {
        self.0
            .lock()
            .map(|c| c.detail.clone())
            .unwrap_or_else(|_| LinkStateInner::default().detail)
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One forwarded frame: the envelope minus nothing — `{seq, type, data}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WireEvent {
    pub seq: u64,
    #[serde(rename = "type")]
    pub ty: String,
    pub data: serde_json::Value,
    /// `true` only when replayed from the shell's cached `LATEST_SNAPSHOT` on
    /// window wake so the SPA refreshes state without wiping transient UI state
    /// or duplicating snapshot log entries.
    #[serde(default, skip_serializing_if = "is_false")]
    pub replay: bool,
}

/// Parse one SSE frame (header block already split into lines). The wire
/// data is the EventEnvelope `{seq, type, data}` (§4.3); the bare `data`
/// payload is forwarded, matching what the SPA's HttpTransport unwraps to.
/// Comment/keepalive lines yield `None`.
pub fn parse_frame(lines: &[&str]) -> Option<WireEvent> {
    let mut seq: Option<u64> = None;
    let mut ty: Option<String> = None;
    let mut data = String::new();
    for line in lines {
        if let Some(rest) = line.strip_prefix(":") {
            tracing::debug!("sse keepalive: {rest}");
        } else if let Some(rest) = line.strip_prefix("id:") {
            seq = rest.trim().parse().ok();
        } else if let Some(rest) = line.strip_prefix("event:") {
            ty = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
        // `retry:` is advisory; the reconnect policy lives below.
    }
    let seq = seq?;
    let ty = ty.unwrap_or_else(|| "message".into());
    if data.is_empty() {
        return None;
    }
    let mut parsed: serde_json::Value = serde_json::from_str(&data).ok()?;
    // v1 envelopes repeat the SSE id in `seq`; reject mismatches so the
    // reconnect cursor can never advance past an event that was not delivered.
    let is_v1_envelope = parsed.is_object() && parsed.get("seq").is_some();
    let bare = if is_v1_envelope {
        if parsed.get("seq").and_then(serde_json::Value::as_u64) != Some(seq)
            || parsed.get("type").is_none()
            || parsed.get("data").is_none()
        {
            return None;
        }
        parsed
            .as_object_mut()
            .and_then(|obj| obj.remove("data"))
            .unwrap_or(serde_json::Value::Null)
    } else {
        // Legacy event streams carry bare JSON payloads; retain that shape.
        parsed
    };
    let data = unwrap_payload(&ty, bare);
    Some(WireEvent {
        seq,
        ty,
        data,
        replay: false,
    })
}

/// The daemon serializes `Event` with `#[serde(tag = "type")]` and named
/// fields, so the envelope's `data` is `{"snapshot": {…}}`, `{"device": {…}}`,
/// `{"layout": {…}}` … — one wrapper key per state-bearing event. The tray
/// fold, the notification matcher and the SPA all speak in bare payloads
/// (`Snapshot`, `Input`, `Activity` …), so strip that key here, once.
/// `device.removed` (`{id}`), `invalidated` (`{topic}`) and `diagnostic`
/// (`{kind, payload}`, flattened) are handed through unchanged, as is any
/// legacy/mock payload that is already bare.
fn unwrap_payload(ty: &str, data: serde_json::Value) -> serde_json::Value {
    let key = match ty {
        "snapshot" => "snapshot",
        "device.updated" => "device",
        "pairing.changed" => "pairing",
        "input.changed" => "input",
        "system.changed" => "system",
        "transfers.changed" => "transfers",
        "inbox.changed" => "inbox",
        "layout.changed" => "layout",
        "settings.changed" => "settings",
        "activity.changed" => "activity",
        _ => return data,
    };
    match data {
        serde_json::Value::Object(mut map) if map.len() == 1 && map.contains_key(key) => {
            map.remove(key).unwrap_or(serde_json::Value::Null)
        }
        other => other,
    }
}

const BACKOFF_MS: [u64; 4] = [1000, 2000, 5000, 10000];
const SSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SSE_IDLE_TIMEOUT: Duration = Duration::from_secs(45);

static TRAY_DIRTY: AtomicBool = AtomicBool::new(false);
static LATEST_SNAPSHOT: Mutex<Option<WireEvent>> = Mutex::new(None);

/// Events whose updates affect `"tray-panel"` state and therefore mark
/// `TRAY_DIRTY` when received while `"tray-panel"` is hidden.
pub fn is_tray_relevant_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "snapshot"
            | "input.changed"
            | "device.updated"
            | "device.removed"
            | "system.changed"
            | "transfers.changed"
            | "settings.changed"
            | "pairing.changed"
            | "invalidated"
    )
}

#[allow(dead_code)]
pub fn mark_tray_dirty() {
    TRAY_DIRTY.store(true, Ordering::Release);
}

pub fn take_tray_dirty() -> bool {
    TRAY_DIRTY.swap(false, Ordering::AcqRel)
}

#[allow(dead_code)]
pub fn is_tray_dirty() -> bool {
    TRAY_DIRTY.load(Ordering::Acquire)
}

fn latest_snapshot_event_from(slot: &Mutex<Option<WireEvent>>) -> Option<WireEvent> {
    slot.lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .map(|mut ev| {
            ev.replay = true;
            ev
        })
}

pub fn latest_snapshot_event() -> Option<WireEvent> {
    latest_snapshot_event_from(&LATEST_SNAPSHOT)
}

pub fn clear_snapshot_cache() {
    if let Ok(mut guard) = LATEST_SNAPSHOT.lock() {
        *guard = None;
    }
}

fn update_snapshot_cache_in(slot: &Mutex<Option<WireEvent>>, ev: &WireEvent) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    match ev.ty.as_str() {
        "snapshot" => {
            *guard = Some(ev.clone());
        }
        "system.changed" => {
            if let Some(ref mut snap) = *guard {
                if let Some(obj) = snap.data.as_object_mut() {
                    obj.insert("system".to_string(), ev.data.clone());
                    snap.seq = ev.seq;
                }
            }
        }
        "pairing.changed" => {
            if let Some(ref mut snap) = *guard {
                if let Some(obj) = snap.data.as_object_mut() {
                    obj.insert("pairing".to_string(), ev.data.clone());
                    snap.seq = ev.seq;
                }
            }
        }
        "input.changed" => {
            if let Some(ref mut snap) = *guard {
                if let Some(obj) = snap.data.as_object_mut() {
                    obj.insert("input".to_string(), ev.data.clone());
                    snap.seq = ev.seq;
                }
            }
        }
        "device.updated" => {
            if let Some(ref mut snap) = *guard {
                let src = ev.data.get("device").unwrap_or(&ev.data);
                if let Some(id) = src.get("id").and_then(|v| v.as_str()) {
                    if let Some(devs) = snap.data.get_mut("devices").and_then(|v| v.as_array_mut())
                    {
                        if let Some(existing) = devs
                            .iter_mut()
                            .find(|d| d.get("id").and_then(|v| v.as_str()) == Some(id))
                        {
                            *existing = src.clone();
                        } else {
                            devs.push(src.clone());
                        }
                        snap.seq = ev.seq;
                    }
                }
            }
        }
        "device.removed" => {
            if let Some(ref mut snap) = *guard {
                if let Some(id) = ev.data.get("id").and_then(|v| v.as_str()) {
                    if let Some(devs) = snap.data.get_mut("devices").and_then(|v| v.as_array_mut())
                    {
                        devs.retain(|d| d.get("id").and_then(|v| v.as_str()) != Some(id));
                        snap.seq = ev.seq;
                    }
                }
            }
        }
        _ => {}
    }
}

fn record_sse_frame_in(
    dirty: &AtomicBool,
    snap: &Mutex<Option<WireEvent>>,
    tray_visible: bool,
    ev: &WireEvent,
) {
    update_snapshot_cache_in(snap, ev);
    if !tray_visible && is_tray_relevant_event(&ev.ty) {
        dirty.store(true, Ordering::Release);
    }
}

/// Whether an SSE frame of `event_type` should be forwarded to window `label`.
/// Hidden windows (including hidden `"tray-panel"` and minimized `"main"`)
/// never receive live SSE wakeups; hidden `"tray-panel"` marks `TRAY_DIRTY`
/// instead and re-syncs when shown.
pub fn should_forward_event_to_window(label: &str, visible: bool, _event_type: &str) -> bool {
    if label == "drag-badge" {
        return false;
    }
    visible
}

fn emit_to_visible(app: &AppHandle, channel: &str, ev: &WireEvent) {
    let tray_visible = crate::trayui::is_window_visible_cached(crate::trayui::TRAY_PANEL_LABEL);
    record_sse_frame_in(&TRAY_DIRTY, &LATEST_SNAPSHOT, tray_visible, ev);
    for label in app.webview_windows().keys() {
        let visible = if label == crate::trayui::TRAY_PANEL_LABEL {
            tray_visible
        } else {
            crate::trayui::is_window_visible_cached(label)
        };
        if should_forward_event_to_window(label, visible, &ev.ty) {
            let _ = app.emit_to(label, channel, ev.clone());
        }
    }
}

fn emit_to_all_windows<S: Serialize + Clone>(app: &AppHandle, channel: &str, payload: &S) {
    for label in app.webview_windows().keys() {
        if label != "drag-badge" {
            let _ = app.emit_to(label, channel, payload.clone());
        }
    }
}

/// Monotonic generation signal used to interrupt an active SSE connection or
/// backoff sleep immediately on explicit reconnect without leaving stale permits.
#[derive(Debug)]
pub struct ReconnectSignal {
    tx: tokio::sync::watch::Sender<u64>,
    _keepalive: tokio::sync::watch::Receiver<u64>,
}

impl Default for ReconnectSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl ReconnectSignal {
    pub fn new() -> Self {
        let (tx, rx) = tokio::sync::watch::channel(0u64);
        Self { tx, _keepalive: rx }
    }

    pub fn trigger(&self) -> u64 {
        let mut next = 0;
        self.tx.send_modify(|v| {
            *v = v.wrapping_add(1);
            next = *v;
        });
        next
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.tx.subscribe()
    }
}

async fn wait_for_reconnect(rx: &mut tokio::sync::watch::Receiver<u64>, since_gen: u64) {
    loop {
        if *rx.borrow_and_update() != since_gen {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Run the single connection for the life of the app. `on_link` and `on_frame`
/// dispatch directly in Rust (tray state, notifications, drag badge) without
/// double-JSON round-trips; events are only forwarded to currently visible
/// WebView windows.
pub async fn run<T, L, F>(
    app: AppHandle,
    port: u16,
    mut get_token: T,
    cell: std::sync::Arc<LinkStateCell>,
    reconnect: std::sync::Arc<ReconnectSignal>,
    mut on_link: L,
    mut on_frame: F,
) where
    T: FnMut() -> String + Send,
    L: FnMut(&AppHandle, LinkState) + Send,
    F: FnMut(&AppHandle, &WireEvent) -> bool + Send,
{
    let mut last_seq: Option<u64> = None;
    let mut attempt: usize = 0;
    let mut reconnect_rx = reconnect.subscribe();
    loop {
        let seen_gen = *reconnect_rx.borrow_and_update();
        // Re-read token BEFORE signaling Resyncing/Connecting so any consumer
        // reacting to the state transition sees the updated daemon token.
        let token = get_token();
        let resyncing = last_seq.is_some();
        let state = if resyncing {
            LinkState::Resyncing
        } else {
            LinkState::Connecting
        };
        cell.set(state);
        on_link(&app, state);
        emit_to_all_windows(&app, LINK_CHANNEL, &state);
        emit_to_all_windows(&app, LINK_DETAIL_CHANNEL, &cell.detail());
        match connect(
            &app,
            port,
            &token,
            &mut last_seq,
            &mut attempt,
            &cell,
            &mut reconnect_rx,
            seen_gen,
            &mut on_link,
            &mut on_frame,
        )
        .await
        {
            Ok(()) => {
                attempt = 0;
                tracing::info!("SSE active connection interrupted by reconnect trigger");
            }
            Err(end) => {
                if matches!(end, StreamEnd::AuthFailed(_)) {
                    // Daemon may have rotated its token on restart; refresh immediately.
                    let _ = get_token();
                }
                let reason = end.reason();
                let err_msg = end.message().to_string();
                tracing::warn!(?reason, error = %err_msg, "SSE link offline");
                clear_snapshot_cache();
                cell.set_detail(LinkState::Offline, Some(reason), Some(err_msg));
                on_link(&app, LinkState::Offline);
                emit_to_all_windows(&app, LINK_CHANNEL, &LinkState::Offline);
                emit_to_all_windows(&app, LINK_DETAIL_CHANNEL, &cell.detail());
                let delay = BACKOFF_MS[attempt.min(BACKOFF_MS.len() - 1)];
                attempt += 1;
                if wait_backoff_or_reconnect(delay, &mut reconnect_rx, seen_gen).await {
                    attempt = 0;
                    tracing::info!("SSE reconnect woken immediately by notify");
                }
            }
        }
    }
}

async fn wait_backoff_or_reconnect(
    delay_ms: u64,
    rx: &mut tokio::sync::watch::Receiver<u64>,
    since_gen: u64,
) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => false,
        _ = wait_for_reconnect(rx, since_gen) => true,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StreamEnd {
    /// TCP connection refused or daemon returned non-SSE / 5xx status.
    Refused(String),
    /// Daemon rejected token with HTTP 401 or 403.
    AuthFailed(String),
    /// Handshake or idle read deadline elapsed.
    TimedOut(String),
    /// Stream closed or reset mid-flight after connecting.
    Disconnected(String),
}

impl StreamEnd {
    pub(crate) fn reason(&self) -> OfflineReason {
        match self {
            StreamEnd::Refused(_) => OfflineReason::Refused,
            StreamEnd::AuthFailed(_) => OfflineReason::AuthFailed,
            StreamEnd::TimedOut(_) => OfflineReason::TimedOut,
            StreamEnd::Disconnected(_) => OfflineReason::Disconnected,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            StreamEnd::Refused(m)
            | StreamEnd::AuthFailed(m)
            | StreamEnd::TimedOut(m)
            | StreamEnd::Disconnected(m) => m,
        }
    }
}

fn classify_connect_error(err: &std::io::Error) -> StreamEnd {
    match err.kind() {
        std::io::ErrorKind::ConnectionRefused => {
            StreamEnd::Refused(format!("connection refused: {err}"))
        }
        std::io::ErrorKind::TimedOut => StreamEnd::TimedOut(format!("connect timed out: {err}")),
        _ => StreamEnd::Refused(format!("connect failed: {err}")),
    }
}

fn classify_io_error(context: &str, err: &std::io::Error) -> StreamEnd {
    if err.kind() == std::io::ErrorKind::TimedOut {
        StreamEnd::TimedOut(format!("{context}: {err}"))
    } else {
        StreamEnd::Disconnected(format!("{context}: {err}"))
    }
}

/// One connection attempt: stream frames until EOF. Returns Ok only when the
/// shutdown signal fires (listening on the app handle is out of scope here —
/// the process exits, killing this task). `frame_sink` receives each parsed
/// frame — tests use it to observe reconnect behavior without an app handle.
/// What the connection loop hands its consumer: the moment the daemon
/// accepted the SSE request (§6.3 tray claim waits for this), or a frame.
#[derive(Debug, PartialEq)]
enum SinkEvent {
    Established,
    Frame(WireEvent),
}

async fn read_sse_headers<R>(reader: &mut BufReader<R>) -> Result<(), StreamEnd>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .await
        .map_err(|e| classify_io_error("SSE status read failed", &e))?;
    if n == 0 {
        return Err(StreamEnd::Disconnected(
            "daemon closed connection before HTTP status".into(),
        ));
    }
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            StreamEnd::Disconnected(format!("invalid HTTP status line: {}", status_line.trim()))
        })?;
    if status == 401 || status == 403 {
        return Err(StreamEnd::AuthFailed(format!("HTTP {status}")));
    }
    if status != 200 {
        return Err(StreamEnd::Refused(format!("unexpected HTTP {status}")));
    }

    let mut content_type_ok = false;
    let mut line = String::new();
    loop {
        line.clear();
        reader
            .read_line(&mut line)
            .await
            .map_err(|e| classify_io_error("SSE header read failed", &e))?;
        if line.is_empty() {
            return Err(StreamEnd::Disconnected(
                "daemon closed connection while sending headers".into(),
            ));
        }
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("content-type") {
                content_type_ok = value
                    .trim()
                    .split(';')
                    .next()
                    .is_some_and(|mime| mime.eq_ignore_ascii_case("text/event-stream"));
            }
        }
    }
    if content_type_ok {
        Ok(())
    } else {
        Err(StreamEnd::Refused(
            "missing or invalid text/event-stream Content-Type".into(),
        ))
    }
}

async fn read_sse_line_into<R>(
    reader: &mut BufReader<R>,
    idle: Duration,
    line: &mut String,
) -> Result<(), StreamEnd>
where
    R: tokio::io::AsyncRead + Unpin,
{
    match tokio::time::timeout(idle, async {
        line.clear();
        match reader.read_line(line).await {
            Ok(0) => Err(StreamEnd::Disconnected("daemon closed SSE stream".into())),
            Ok(_) => Ok(()),
            Err(e) => Err(classify_io_error("SSE stream read failed", &e)),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => Err(StreamEnd::TimedOut(format!(
            "SSE stream idle timeout after {}ms",
            idle.as_millis()
        ))),
    }
}

#[cfg(test)]
async fn connect_with<S>(
    port: u16,
    token: &str,
    last_seq: &mut Option<u64>,
    frame_sink: S,
) -> Result<std::convert::Infallible, StreamEnd>
where
    S: FnMut(SinkEvent),
{
    match connect_with_deadlines(
        port,
        token,
        last_seq,
        SSE_HANDSHAKE_TIMEOUT,
        SSE_IDLE_TIMEOUT,
        None,
        frame_sink,
    )
    .await
    {
        Err(end) => Err(end),
        Ok(()) => unreachable!("connect_with has no reconnect signal"),
    }
}

async fn connect_with_deadlines<S>(
    port: u16,
    token: &str,
    last_seq: &mut Option<u64>,
    handshake_timeout: Duration,
    idle_timeout: Duration,
    reconnect: Option<(&mut tokio::sync::watch::Receiver<u64>, u64)>,
    frame_sink: S,
) -> Result<(), StreamEnd>
where
    S: FnMut(SinkEvent),
{
    let fut = connect_inner(
        port,
        token,
        last_seq,
        handshake_timeout,
        idle_timeout,
        frame_sink,
    );
    match reconnect {
        Some((rx, since_gen)) => {
            tokio::select! {
                biased;
                _ = wait_for_reconnect(rx, since_gen) => Ok(()),
                res = fut => match res {
                    Ok(inf) => match inf {},
                    Err(end) => Err(end),
                },
            }
        }
        None => match fut.await {
            Ok(inf) => match inf {},
            Err(end) => Err(end),
        },
    }
}

async fn connect_inner<S>(
    port: u16,
    token: &str,
    last_seq: &mut Option<u64>,
    handshake_timeout: Duration,
    idle_timeout: Duration,
    mut frame_sink: S,
) -> Result<std::convert::Infallible, StreamEnd>
where
    S: FnMut(SinkEvent),
{
    let url_path = match last_seq {
        None => "/api/v1/events".to_string(),
        Some(s) => format!("/api/v1/events?last_event_id={s}"),
    };
    let req = format!(
        "GET {url_path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Authorization: Bearer {token}\r\n\
         Tetherly-Client: tauri/1.0.0\r\n\
         Accept: text/event-stream\r\n\
         Connection: close\r\n\
         \r\n"
    );
    let handshake = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| classify_connect_error(&e))?;
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| classify_io_error("SSE request write failed", &e))?;
        let mut reader = BufReader::new(stream);
        read_sse_headers(&mut reader).await?;
        Ok::<_, StreamEnd>(reader)
    };
    let mut reader = match tokio::time::timeout(handshake_timeout, handshake).await {
        Ok(Ok(reader)) => reader,
        Ok(Err(end)) => return Err(end),
        Err(_) => {
            return Err(StreamEnd::TimedOut(format!(
                "SSE handshake timed out after {}ms",
                handshake_timeout.as_millis()
            )));
        }
    };
    // The handshake is complete only after status and Content-Type have been
    // validated. A legal stream may be idle before its first application frame.
    frame_sink(SinkEvent::Established);
    let mut frame_lines: Vec<String> = Vec::new();
    let mut line = String::with_capacity(256);
    let mut is_first_frame = true;
    loop {
        read_sse_line_into(&mut reader, idle_timeout, &mut line).await?;
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed.is_empty() {
            if frame_lines.is_empty() {
                continue;
            }
            let refs: Vec<&str> = frame_lines.iter().map(String::as_str).collect();
            if let Some(ev) = parse_frame(&refs) {
                // On a freshly established reconnect, a daemon restart whose
                // wall clock stepped backward still starts with a `snapshot`
                // frame; allow it to reset the sequence watermark cleanly.
                let rewound_snapshot = is_first_frame && ev.ty == "snapshot";
                if !rewound_snapshot && last_seq.is_some_and(|previous| ev.seq <= previous) {
                    frame_lines.clear();
                    is_first_frame = false;
                    continue;
                }
                is_first_frame = false;
                *last_seq = Some(ev.seq);
                frame_sink(SinkEvent::Frame(ev));
            }
            frame_lines.clear();
        } else {
            frame_lines.push(trimmed.to_string());
        }
    }
}

#[cfg(test)]
fn sse_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n{body}"
    )
}

#[allow(clippy::too_many_arguments)]
async fn connect<L, F>(
    app: &AppHandle,
    port: u16,
    token: &str,
    last_seq: &mut Option<u64>,
    attempt: &mut usize,
    cell: &std::sync::Arc<LinkStateCell>,
    reconnect_rx: &mut tokio::sync::watch::Receiver<u64>,
    since_gen: u64,
    on_link: &mut L,
    on_frame: &mut F,
) -> Result<(), StreamEnd>
where
    L: FnMut(&AppHandle, LinkState),
    F: FnMut(&AppHandle, &WireEvent) -> bool,
{
    connect_with_deadlines(
        port,
        token,
        last_seq,
        SSE_HANDSHAKE_TIMEOUT,
        SSE_IDLE_TIMEOUT,
        Some((reconnect_rx, since_gen)),
        |ev| match ev {
            SinkEvent::Established => {
                *attempt = 0;
                cell.set(LinkState::Live);
                on_link(app, LinkState::Live);
                emit_to_all_windows(app, LINK_CHANNEL, &LinkState::Live);
                emit_to_all_windows(app, LINK_DETAIL_CHANNEL, &cell.detail());
            }
            SinkEvent::Frame(ev) => {
                if on_frame(app, &ev) {
                    emit_to_visible(app, EVENT_CHANNEL, &ev);
                }
            }
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn parse_frame_reads_envelope_and_ignores_comments() {
        let lines = [
            "id: 7",
            "event: snapshot",
            "data: {\"seq\":7,\"type\":\"snapshot\",\"data\":{\"a\":1}}",
        ];
        let ev = parse_frame(&lines).unwrap();
        assert_eq!(ev.seq, 7);
        assert_eq!(ev.ty, "snapshot");
        assert_eq!(ev.data["a"], 1, "envelope unwrapped to the bare payload");
    }

    #[test]
    fn parse_frame_strips_the_serde_wrapper_key() {
        // Real v0.2.71 wire shape: `data` is the tagged event minus `type`,
        // so the snapshot sits under `data.snapshot`. Feeding that wrapper to
        // TrayFold/the SPA left the tray stuck on "local" and the overview
        // empty; the wrapper must be stripped exactly once.
        let lines = [
            "id: 9",
            "event: snapshot",
            "data: {\"seq\":9,\"type\":\"snapshot\",\"data\":{\"snapshot\":{\"devices\":[{\"id\":\"d1\"}],\"input\":{\"seat\":\"local\"}}}}",
        ];
        let ev = parse_frame(&lines).unwrap();
        assert_eq!(ev.data["devices"][0]["id"], "d1");
        assert_eq!(ev.data["input"]["seat"], "local");
        assert!(ev.data.get("snapshot").is_none());

        let act = parse_frame(&[
            "id: 10",
            "event: activity.changed",
            "data: {\"seq\":10,\"type\":\"activity.changed\",\"data\":{\"activity\":{\"inbox\":[]}}}",
        ])
        .unwrap();
        assert_eq!(act.data, serde_json::json!({"inbox": []}));

        // Non-wrapped events keep their object …
        let rm = parse_frame(&[
            "id: 11",
            "event: device.removed",
            "data: {\"seq\":11,\"type\":\"device.removed\",\"data\":{\"id\":\"d1\"}}",
        ])
        .unwrap();
        assert_eq!(rm.data, serde_json::json!({"id": "d1"}));
        // … and an already-bare payload (legacy/mock) is left alone.
        let bare = parse_frame(&[
            "id: 12",
            "event: snapshot",
            "data: {\"seq\":12,\"type\":\"snapshot\",\"data\":{\"devices\":[]}}",
        ])
        .unwrap();
        assert_eq!(bare.data, serde_json::json!({"devices": []}));
    }

    #[test]
    fn parse_frame_skips_keepalive_and_retry_lines() {
        assert!(parse_frame(&[": ping"]).is_none());
        assert!(parse_frame(&["retry: 2000"]).is_none());
        assert!(parse_frame(&[
            "id: 3",
            "data: {\"seq\":3,\"type\":\"x.changed\",\"data\":null}"
        ])
        .is_some());
    }

    #[test]
    fn parse_frame_rejects_malformed_or_mismatched_v1_envelopes() {
        assert!(parse_frame(&["id: 3", "data: {not-json}"]).is_none());
        assert!(parse_frame(&[
            "id: 3",
            "event: x.changed",
            "data: {\"seq\":4,\"type\":\"x.changed\",\"data\":null}"
        ])
        .is_none());
    }

    #[test]
    fn parse_frame_multi_line_data_concatenates() {
        let lines = [
            "id: 2",
            "event: e",
            "data: {\"seq\":2,",
            "data:  \"type\":\"m\",\"data\":1}",
        ];
        let ev = parse_frame(&lines).unwrap();
        assert_eq!(ev.data, serde_json::json!(1));
    }

    #[test]
    fn hidden_tray_panel_and_hidden_main_never_receive_live_sse_frames() {
        let panel = crate::trayui::TRAY_PANEL_LABEL;
        for event_type in [
            "snapshot",
            "device.updated",
            "device.removed",
            "input.changed",
            "system.changed",
            "pairing.changed",
            "transfers.changed",
            "settings.changed",
            "invalidated",
            "diagnostic",
            "activity.changed",
            "inbox.changed",
            "layout.changed",
        ] {
            assert!(
                !should_forward_event_to_window(panel, false, event_type),
                "hidden tray-panel must NOT forward {event_type}"
            );
            assert!(
                should_forward_event_to_window(panel, true, event_type),
                "visible tray-panel receives {event_type}"
            );
        }
        assert!(!should_forward_event_to_window(
            "drag-badge",
            true,
            "snapshot"
        ));
        assert!(!should_forward_event_to_window("main", false, "snapshot"));
        assert!(should_forward_event_to_window("main", true, "diagnostic"));
    }

    #[test]
    fn hidden_tray_dirty_and_snapshot_cache_track_incremental_updates() {
        let dirty = AtomicBool::new(false);
        let snap = Mutex::new(None);

        // Non-tray events while hidden do NOT dirty the tray.
        let diag = WireEvent {
            seq: 1,
            ty: "diagnostic".into(),
            data: serde_json::json!({"kind": "log_line"}),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, false, &diag);
        assert!(!dirty.load(Ordering::Acquire));

        // Initial snapshot caches and marks tray dirty when hidden.
        let initial = WireEvent {
            seq: 2,
            ty: "snapshot".into(),
            data: serde_json::json!({
                "system": {"name": "Desk"},
                "devices": [{"id": "d1", "name": "Mac", "online": false}],
                "pairing": {"pin_active": false},
                "input": {"seat": "local", "peer": null}
            }),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, false, &initial);
        assert!(dirty.swap(false, Ordering::AcqRel));

        // Incremental core updates fold into cached snapshot even while visible/hidden.
        let input_ev = WireEvent {
            seq: 3,
            ty: "input.changed".into(),
            data: serde_json::json!({"seat": "remote", "peer": "d1"}),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, true, &input_ev);
        assert!(!dirty.load(Ordering::Acquire), "visible tray stays clean");

        let dev_up = WireEvent {
            seq: 4,
            ty: "device.updated".into(),
            data: serde_json::json!({"id": "d1", "name": "Mac", "online": true}),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, false, &dev_up);
        assert!(dirty.swap(false, Ordering::AcqRel));

        let dev_add = WireEvent {
            seq: 5,
            ty: "device.updated".into(),
            data: serde_json::json!({"id": "d2", "name": "Phone", "online": true}),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, false, &dev_add);
        assert!(dirty.swap(false, Ordering::AcqRel));

        let dev_rm = WireEvent {
            seq: 6,
            ty: "device.removed".into(),
            data: serde_json::json!({"id": "d1"}),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, false, &dev_rm);
        assert!(dirty.swap(false, Ordering::AcqRel));

        let inv = WireEvent {
            seq: 7,
            ty: "invalidated".into(),
            data: serde_json::json!({"topic": "settings"}),
            replay: false,
        };
        record_sse_frame_in(&dirty, &snap, false, &inv);
        assert!(dirty.swap(false, Ordering::AcqRel));

        let cached = latest_snapshot_event_from(&snap).expect("cached snapshot");
        assert_eq!(cached.seq, 6);
        assert!(cached.replay, "cached snapshot replay must set replay=true");
        assert_eq!(cached.data["input"]["seat"], "remote");
        assert_eq!(cached.data["devices"].as_array().unwrap().len(), 1);
        assert_eq!(cached.data["devices"][0]["id"], "d2");
        let cached_json = serde_json::to_value(&cached).unwrap();
        assert_eq!(cached_json["replay"], true);
    }

    #[test]
    fn wire_event_serializes_with_type_field() {
        let ev = WireEvent {
            seq: 1,
            ty: "activity.changed".into(),
            data: serde_json::json!({"k": 1}),
            replay: false,
        };
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "activity.changed");
        assert_eq!(v["seq"], 1);
        assert_eq!(v["data"]["k"], 1);
        assert!(
            v.get("replay").is_none(),
            "live WireEvent must omit replay field"
        );
    }

    /// SSE frame bytes as the daemon writes them (§4.3): id + event + data.
    fn sse_frame(seq: u64, ty: &str, data: &serde_json::Value) -> String {
        format!(
            "id: {seq}\nevent: {ty}\ndata: {}\r\n\r\n",
            serde_json::json!({"seq": seq, "type": ty, "data": data})
        )
    }

    /// M3-r3 acceptance: kill the daemon, restart it on the same port, and
    /// the shell reconnects — resuming with last_event_id and folding the
    /// new snapshot. Drives [`connect_with`] directly over a real loopback
    /// listener, no app handle needed.
    #[tokio::test]
    async fn reconnect_after_daemon_restart_resumes_with_last_event_id() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();

        // "Daemon v1": one snapshot frame, then EOF (process killed).
        let v1 = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _n = s.read(&mut buf).await.unwrap();
            let body = sse_response(&sse_frame(7, "snapshot", &serde_json::json!({"gen": 1})));
            let _ = s.write_all(body.as_bytes()).await;
            // Drop = daemon dies mid-stream.
        });
        // "Daemon v2" binds the SAME port after a restart gap. Bind until it
        // succeeds (v1's socket may linger briefly in TIME_WAIT).
        let v2 = tokio::spawn(async move {
            let listener = loop {
                match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                    Ok(l) => break l,
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
                }
            };
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            // The resume contract: the shell tells v2 where v1 left off.
            assert!(
                req.starts_with("GET /api/v1/events?last_event_id=7 HTTP/1.1\r\n"),
                "v2 must receive the resume request, got: {req}"
            );
            assert!(req.contains("Accept: text/event-stream\r\n"), "{req}");
            let body = sse_response(&sse_frame(8, "snapshot", &serde_json::json!({"gen": 2})));
            let _ = s.write_all(body.as_bytes()).await;
            // Hold v2's connection open until the test observed the frame.
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        });

        let mut last_seq: Option<u64> = None;
        let mut frames: Vec<WireEvent> = Vec::new();
        let mut established = 0usize;
        // Attempt loop mirrors `run`: backoff between StreamEnd::Refused.
        for attempt in 0..10 {
            match connect_with(port, "tok", &mut last_seq, |ev| match ev {
                SinkEvent::Established => established += 1,
                SinkEvent::Frame(f) => frames.push(f),
            })
            .await
            {
                Err(StreamEnd::Disconnected(_))
                | Err(StreamEnd::Refused(_))
                | Err(StreamEnd::TimedOut(_)) => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Err(StreamEnd::AuthFailed(_)) => panic!("unexpected auth failure in restart test"),
                Ok(inf) => match inf {},
            }
            if frames.len() >= 2 {
                break;
            }
            let _ = attempt;
        }

        assert_eq!(established, 2, "each daemon generation announces once");
        assert_eq!(frames.len(), 2, "one frame per daemon generation");
        assert_eq!(frames[0].seq, 7);
        assert_eq!(frames[0].data["gen"], 1);
        assert_eq!(frames[1].seq, 8);
        assert_eq!(frames[1].data["gen"], 2);
        v1.await.unwrap();
        v2.await.unwrap();
    }
}

#[cfg(test)]
mod established_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn sse_frame(seq: u64, ty: &str, data: &serde_json::Value) -> String {
        format!(
            "id: {seq}\nevent: {ty}\ndata: {}\r\n\r\n",
            serde_json::json!({"seq": seq, "type": ty, "data": data})
        )
    }

    /// §147: the connection loop must report `Established` — once, before
    /// any frame — when the daemon accepts the SSE request. The §6.3 tray
    /// claim waits for exactly this transition; without it the shell never
    /// claims the tray surface (production 2026-11-17: tray_owner stayed
    /// `daemon` while the shell's SSE sat connected).
    #[tokio::test]
    async fn established_is_announced_before_the_first_frame() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _n = s.read(&mut buf).await.unwrap();
            let body = sse_response(&format!(
                "id: 1\nevent: snapshot\ndata: {}\r\n\r\n",
                serde_json::json!({"seq": 1, "type": "snapshot", "data": {"gen": 1}})
            ));
            let _ = s.write_all(body.as_bytes()).await;
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        });

        let mut last_seq: Option<u64> = None;
        let mut events: Vec<SinkEvent> = Vec::new();
        let _ = connect_with(port, "tok", &mut last_seq, |ev| events.push(ev)).await;
        server.await.unwrap();

        assert!(
            matches!(events.first(), Some(SinkEvent::Established)),
            "first sink event must be Established, got {:?}",
            events.first()
        );
        assert_eq!(events.len(), 2, "Established + one frame");
        assert!(matches!(events[1], SinkEvent::Frame(_)));
    }

    #[tokio::test]
    async fn rejects_non_success_or_non_sse_handshakes() {
        let cases = [
            (
                "401 Unauthorized",
                "text/event-stream",
                OfflineReason::AuthFailed,
            ),
            (
                "403 Forbidden",
                "text/event-stream",
                OfflineReason::AuthFailed,
            ),
            (
                "500 Internal Server Error",
                "text/event-stream",
                OfflineReason::Refused,
            ),
            ("200 OK", "application/json", OfflineReason::Refused),
        ];
        for (status, content_type, expected_reason) in cases {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let status_owned = status.to_string();
            let ct_owned = content_type.to_string();
            let server = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf).await.unwrap();
                let response = format!(
                    "HTTP/1.1 {status_owned}\r\nContent-Type: {ct_owned}\r\nContent-Length: 0\r\n\r\n"
                );
                s.write_all(response.as_bytes()).await.unwrap();
            });
            let mut last_seq = None;
            let mut events = Vec::new();
            let result = connect_with(port, "tok", &mut last_seq, |ev| events.push(ev)).await;
            let end = result.expect_err("invalid handshake must fail");
            assert_eq!(
                end.reason(),
                expected_reason,
                "status={status} ct={content_type}"
            );
            assert!(events.is_empty(), "invalid handshake emitted: {events:?}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn offline_reason_classifies_refused_timeout_and_clean_disconnect() {
        // 1. Refused: unbound local port (immediate ECONNREFUSED on loopback).
        let refused_port = {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            listener.local_addr().unwrap().port()
        };
        let mut last_seq = None;
        let refused = connect_with(refused_port, "tok", &mut last_seq, |_| {})
            .await
            .unwrap_err();
        assert_eq!(refused.reason(), OfflineReason::Refused);

        // 2. Connect/handshake timeout: accepted socket that never writes HTTP headers.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let timeout_port = listener.local_addr().unwrap().port();
        let timeout_srv = tokio::spawn(async move {
            let (_s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let timed_out = connect_with_deadlines(
            timeout_port,
            "tok",
            &mut last_seq,
            Duration::from_millis(25),
            Duration::from_secs(1),
            None,
            |_| {},
        )
        .await
        .unwrap_err();
        assert_eq!(timed_out.reason(), OfflineReason::TimedOut);
        timeout_srv.abort();

        // 3. Clean stream drop after established handshake -> Disconnected.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let drop_port = listener.local_addr().unwrap().port();
        let drop_srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .await
                .unwrap();
            // Drop socket cleanly without more bytes.
        });
        let disconnected = connect_with(drop_port, "tok", &mut last_seq, |_| {})
            .await
            .unwrap_err();
        assert_eq!(disconnected.reason(), OfflineReason::Disconnected);
        drop_srv.await.unwrap();
    }

    #[tokio::test]
    async fn half_open_stream_times_out_after_a_valid_handshake() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await.unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let mut last_seq = None;
        let mut events = Vec::new();
        let result = connect_with_deadlines(
            port,
            "tok",
            &mut last_seq,
            Duration::from_secs(1),
            Duration::from_millis(25),
            None,
            |ev| events.push(ev),
        )
        .await;
        assert_eq!(result.unwrap_err().reason(), OfflineReason::TimedOut);
        assert_eq!(events, vec![SinkEvent::Established]);
        assert_eq!(last_seq, None);
        server.abort();
    }

    #[tokio::test]
    async fn duplicate_and_rewound_sequences_do_not_reach_the_sink() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await.unwrap();
            let body = format!(
                "{}{}{}{}",
                sse_response(&sse_frame(7, "snapshot", &serde_json::json!({"n": 7}))),
                sse_frame(7, "snapshot", &serde_json::json!({"n": 7})),
                sse_frame(6, "snapshot", &serde_json::json!({"n": 6})),
                sse_frame(8, "snapshot", &serde_json::json!({"n": 8})),
            );
            s.write_all(body.as_bytes()).await.unwrap();
        });

        let mut last_seq = None;
        let mut frames = Vec::new();
        let _ = connect_with(port, "tok", &mut last_seq, |ev| {
            if let SinkEvent::Frame(frame) = ev {
                frames.push(frame);
            }
        })
        .await;
        assert_eq!(
            frames.iter().map(|frame| frame.seq).collect::<Vec<_>>(),
            [7, 8]
        );
        assert_eq!(last_seq, Some(8));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn rewound_snapshot_on_fresh_reconnect_resets_sequence_cursor() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await.unwrap();
            let body = sse_response(&sse_frame(
                3,
                "snapshot",
                &serde_json::json!({"reset": true}),
            ));
            s.write_all(body.as_bytes()).await.unwrap();
        });

        let mut last_seq = Some(500);
        let mut frames = Vec::new();
        let _ = connect_with(port, "tok", &mut last_seq, |ev| {
            if let SinkEvent::Frame(frame) = ev {
                frames.push(frame);
            }
        })
        .await;
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].seq, 3);
        assert_eq!(last_seq, Some(3));
        server.await.unwrap();
    }

    #[test]
    fn offline_reason_serializes_snake_case_and_cell_tracks_detail() {
        assert_eq!(
            serde_json::to_value(OfflineReason::Refused).unwrap(),
            serde_json::json!("refused")
        );
        assert_eq!(
            serde_json::to_value(OfflineReason::AuthFailed).unwrap(),
            serde_json::json!("auth_failed")
        );
        assert_eq!(
            serde_json::to_value(OfflineReason::TimedOut).unwrap(),
            serde_json::json!("timed_out")
        );
        assert_eq!(
            serde_json::to_value(OfflineReason::Disconnected).unwrap(),
            serde_json::json!("disconnected")
        );

        let cell = LinkStateCell::default();
        assert_eq!(cell.get(), None);
        assert_eq!(cell.detail().state, "connecting");
        assert_eq!(cell.detail().reason, None);

        cell.set_detail(
            LinkState::Offline,
            Some(OfflineReason::AuthFailed),
            Some("HTTP 401".into()),
        );
        let d = cell.detail();
        assert_eq!(d.state, "offline");
        assert_eq!(d.reason, Some(OfflineReason::AuthFailed));
        assert_eq!(d.last_error.as_deref(), Some("HTTP 401"));
        assert!(d.since_ms > 0);
    }

    #[tokio::test]
    async fn reconnect_notify_wakes_backoff_immediately() {
        let signal = std::sync::Arc::new(ReconnectSignal::new());
        let mut rx = signal.subscribe();
        let since_gen = *rx.borrow_and_update();
        let trigger = signal.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(15)).await;
            trigger.trigger();
        });
        let started = std::time::Instant::now();
        let woken = wait_backoff_or_reconnect(10_000, &mut rx, since_gen).await;
        assert!(woken, "notify must wake backoff sleep before 10s elapses");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "backoff wakeup took {:?}",
            started.elapsed()
        );
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn stalled_connect_is_interrupted_promptly_without_stale_backoff_permit() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            // Accept connection and stall indefinitely before sending HTTP status.
            let (_s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let signal = std::sync::Arc::new(ReconnectSignal::new());
        let mut rx = signal.subscribe();
        let since_gen = *rx.borrow_and_update();
        let trigger = signal.clone();
        let trigger_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(25)).await;
            trigger.trigger();
        });

        let mut last_seq = None;
        let started = std::time::Instant::now();
        let res = connect_with_deadlines(
            port,
            "tok",
            &mut last_seq,
            Duration::from_secs(30),
            Duration::from_secs(30),
            Some((&mut rx, since_gen)),
            |_| {},
        )
        .await;
        assert!(
            res.is_ok(),
            "stalled connect must exit via reconnect trigger, got {res:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stalled connect interrupt took {:?}",
            started.elapsed()
        );
        trigger_task.await.unwrap();
        server.abort();

        // Advance generation snapshot as `events::run` does at the start of the
        // next iteration; subsequent backoff must NOT consume a stale permit.
        let next_gen = *rx.borrow_and_update();
        assert_eq!(next_gen, since_gen + 1);
        let backoff_started = std::time::Instant::now();
        let woken = wait_backoff_or_reconnect(70, &mut rx, next_gen).await;
        assert!(
            !woken,
            "stale reconnect trigger must not skip subsequent backoff"
        );
        assert!(
            backoff_started.elapsed() >= Duration::from_millis(40),
            "backoff elapsed too quickly: {:?}",
            backoff_started.elapsed()
        );
    }
}
