// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Tauri 2 desktop shell binary (M3, ADR-139 §5.1/§5.2).
//!
//! The WebView loads the same SPA the daemon serves at `/next/`, but every
//! API call goes through [`proxy::request`] (the token stays in this
//! process) and every server event arrives on the single SSE connection
//! owned by [`events::run`]. No daemon code is linked here — the shell
//! discovers it by data-dir conventions ([`token`]).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod dragbadge;
pub mod events;
pub mod proxy;
pub mod shelllog;
pub mod token;
pub mod tray;
#[cfg(target_os = "macos")]
mod traymac;
pub mod trayowner;
pub mod traystate;
pub mod trayui;
#[cfg(windows)]
mod traywin;

use tauri::{AppHandle, Listener, Manager, State};

use crate::trayui::TrayUi;

/// Wire constant shared with the SPA (client/src/lib/transport/traybridge.ts):
/// the tray panel window emits its actions on this channel.
pub mod traybridge {
    pub const TRAY_ACTION_CHANNEL: &str = "tetherly://tray-action";
}

/// The embedded tray glyph ([`tray::GLYPH`]); the runtime tints it per state.
pub fn tray_icon_rgba() -> &'static [u8] {
    &tray::GLYPH
}

/// State handed to the `api` command: daemon port + in-memory cached token.
/// The token is refreshed on SSE reconnect, on HTTP 401 retry, or when cache is
/// empty — avoiding synchronous disk reads on every IPC/REST call while still
/// following daemon restart rotation (§4.4).
#[derive(Debug)]
pub struct Daemon {
    pub port: u16,
    cached_token: std::sync::RwLock<String>,
}

impl Daemon {
    pub fn new(port: u16, initial_token: String) -> Self {
        Self {
            port,
            cached_token: std::sync::RwLock::new(initial_token),
        }
    }

    /// Cached daemon token (re-reads disk only if empty or invalidated).
    pub fn token(&self) -> String {
        if let Ok(guard) = self.cached_token.read() {
            if !guard.is_empty() {
                return guard.clone();
            }
        }
        self.refresh_token()
    }

    /// Force-refresh the cached token from env / disk (SSE reconnect & 401 retry).
    pub fn refresh_token(&self) -> String {
        let fallback = self
            .cached_token
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let fresh = token::fresh_or(&fallback);
        if let Ok(mut guard) = self.cached_token.write() {
            *guard = fresh.clone();
        }
        fresh
    }

    /// Execute a loopback proxy request using the cached token, retrying once
    /// with a refreshed token if the daemon restarted and answered `401`.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<proxy::ProxyReply, proxy::ProxyError> {
        let tok = self.token();
        let reply = proxy::request(self.port, &tok, method, path, body).await?;
        if reply.status == 401 {
            let refreshed = self.refresh_token();
            if refreshed != tok && !refreshed.is_empty() {
                return proxy::request(self.port, &refreshed, method, path, body).await;
            }
        }
        Ok(reply)
    }
}

impl Daemon {
    /// Raw binary GET against the loopback daemon with one 401 token refresh retry.
    pub async fn request_bytes(
        &self,
        path: &str,
        request_timeout: std::time::Duration,
    ) -> Result<proxy::ProxyBytesReply, proxy::ProxyError> {
        let token = self.token();
        let reply = proxy::request_bytes_with_timeouts(
            self.port,
            &token,
            path,
            tetherly_loopback::CONNECT_TIMEOUT,
            request_timeout,
        )
        .await?;
        if reply.status == 401 {
            let refreshed = self.refresh_token();
            if refreshed != token {
                return proxy::request_bytes_with_timeouts(
                    self.port,
                    &refreshed,
                    path,
                    tetherly_loopback::CONNECT_TIMEOUT,
                    request_timeout,
                )
                .await;
            }
        }
        Ok(reply)
    }
}

const BANNER_UNKNOWN: u8 = 0;
const BANNER_OFF: u8 = 1;
const BANNER_ON: u8 = 2;

struct BannerSwitchCache(std::sync::atomic::AtomicU8);

impl BannerSwitchCache {
    fn new() -> Self {
        Self(std::sync::atomic::AtomicU8::new(BANNER_UNKNOWN))
    }
    fn get(&self) -> u8 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn set(&self, enabled: bool) {
        self.0.store(
            if enabled { BANNER_ON } else { BANNER_OFF },
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    fn invalidate(&self) {
        self.0
            .store(BANNER_UNKNOWN, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Metadata returned when local files are copied into `<data_dir>/send/ui/`
/// for low-tier `client.token` delivery via `POST /api/v1/transfers/client`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct StagedSendFile {
    pub name: String,
    pub staged_rel: String,
    pub size: u64,
}

/// Sanitize a file basename into a safe single-component ASCII filename under 96 bytes.
pub fn sanitize_staged_basename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(96));
    for ch in raw.chars() {
        if out.len() >= 96 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Copy 1..=64 regular local files (<= 10 GiB each, rejecting symlinks) into `stage_dir`.
pub async fn stage_send_files_into(
    stage_dir: &std::path::Path,
    paths: &[String],
) -> Result<Vec<StagedSendFile>, String> {
    const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
    if paths.is_empty() || paths.len() > 64 {
        return Err("paths must contain 1..=64 entries".into());
    }
    tokio::fs::create_dir_all(stage_dir)
        .await
        .map_err(|e| format!("create send/ui dir: {e}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut out = Vec::with_capacity(paths.len());
    for (idx, raw) in paths.iter().enumerate() {
        let src = std::path::PathBuf::from(raw.trim());
        let meta = tokio::fs::symlink_metadata(&src)
            .await
            .map_err(|e| format!("stat {}: {e}", src.display()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("not a regular file: {}", src.display()));
        }
        let size = meta.len();
        if size > MAX_FILE_BYTES {
            return Err(format!("file exceeds 10 GiB limit: {}", src.display()));
        }
        let name = src
            .file_name()
            .and_then(|n| n.to_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| "file.bin".to_string());
        let safe = sanitize_staged_basename(&name);
        let staged_rel = format!("{stamp:x}_{}_{idx}_{safe}", std::process::id());
        let dst = stage_dir.join(&staged_rel);
        tokio::fs::copy(&src, &dst)
            .await
            .map_err(|e| format!("stage copy {}: {e}", src.display()))?;
        out.push(StagedSendFile {
            name,
            staged_rel,
            size,
        });
    }
    Ok(out)
}

/// Read daemon discovery settings at startup. Called from `run` and tests.
///
/// Production 2026-11-25: this used to fail the whole shell when the token
/// could not be read (`exit(1)` in `run`). With daemon autostart (launchd
/// LaunchAgent / scheduled task) installed, login can race: the shell may
/// come up BEFORE the daemon has minted its first `api.token`, and a dead
/// tray is strictly worse than an offline tray. The shell now always starts;
/// the SSE loop retries with backoff and re-reads the token every attempt
/// (`token::fresh_or`), so it links up as soon as the daemon is serving.
pub fn build_daemon_state() -> Daemon {
    // Empty fallback: until the daemon mints a token, every loopback call
    // 401s/REFUSES and the UI shows the existing offline state; nothing to
    // recover manually — `refresh_token` picks up the real token on the next
    // backoff attempt.
    Daemon::new(
        token::ui_port(),
        token::read_api_token().unwrap_or_default(),
    )
}

/// The one custom command the WebView may call: `invoke("api", {method,
/// path, body})`. Mirrors [`proxy::request`]; non-2xx replies are
/// returned as a successful invoke carrying `status` — the TS layer turns
/// them into `ApiError`s so error semantics stay with the contract types.
#[tauri::command]
async fn api(
    daemon: State<'_, Daemon>,
    method: String,
    path: String,
    body: Option<serde_json::Value>,
) -> Result<proxy::ProxyReply, String> {
    daemon
        .request(&method, &path, body.as_ref())
        .await
        .map_err(|e| e.to_string())
}

/// Copy user-selected local files into `<data_dir>/send/ui/` so even a low-tier
/// `client.token` can send arbitrary-sized files through `POST /api/v1/transfers/client`
/// without granting arbitrary filesystem read access to the daemon.
#[tauri::command]
async fn stage_send_files(paths: Vec<String>) -> Result<Vec<StagedSendFile>, String> {
    let stage_dir = token::daemon_data_dir().join("send").join("ui");
    stage_send_files_into(&stage_dir, &paths).await
}

/// The current SSE connection state, PULLED by the SPA right after it
/// subscribes. Tauri emits are broadcast-and-forget and the WebView's JS
/// listeners register long after the loopback SSE handshake — the opening
/// Connecting→Live pair would land in the void and the shell would show
/// "连接中" forever while every page stayed on its waiting placeholder
/// (production 2026-11-23). The push keeps driving later transitions; this
/// pull only closes the startup race.
#[tauri::command]
fn link_state(
    events: State<'_, std::sync::Arc<events::LinkStateCell>>,
) -> Result<&'static str, String> {
    let cell = events.inner();
    Ok(match cell.get() {
        Some(events::LinkState::Live) => "live",
        Some(events::LinkState::Connecting) => "connecting",
        Some(events::LinkState::Resyncing) => "resyncing",
        Some(events::LinkState::Offline) => "offline",
        None => "connecting",
    })
}

#[tauri::command]
fn get_shell_prefs(prefs: State<'_, traystate::ShellPrefsStore>) -> traystate::ShellPrefs {
    prefs.get()
}

#[tauri::command]
fn set_shell_prefs(
    store: State<'_, traystate::ShellPrefsStore>,
    prefs: traystate::ShellPrefs,
) -> Result<traystate::ShellPrefs, String> {
    store.set(prefs).map_err(|e| e.to_string())
}

fn format_screen_bytes_error(status: u16, body: &[u8]) -> String {
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|v| v["error"]["code"].as_str())
        .unwrap_or("http_error");
    let msg = parsed
        .as_ref()
        .and_then(|v| v["error"]["message"].as_str())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("HTTP {status}"));
    serde_json::json!({
        "status": status,
        "code": code,
        "message": msg,
    })
    .to_string()
}

async fn fetch_screen_bytes(
    daemon: &Daemon,
    endpoint: &str,
    after_seq: u64,
    timeout_ms: Option<u64>,
) -> Result<tauri::ipc::Response, String> {
    let wait_ms = timeout_ms.unwrap_or(200).min(5000);
    let path = format!("{endpoint}?after_seq={after_seq}&timeout_ms={wait_ms}");
    let req_timeout = std::time::Duration::from_millis((wait_ms + 2500).clamp(3000, 10_000));
    let reply = daemon
        .request_bytes(&path, req_timeout)
        .await
        .map_err(|e| e.to_string())?;
    if reply.status == 204 {
        return Ok(tauri::ipc::Response::new(Vec::<u8>::new()));
    }
    if reply.status >= 400 {
        return Err(format_screen_bytes_error(reply.status, &reply.body));
    }
    Ok(tauri::ipc::Response::new(reply.body))
}

#[tauri::command]
async fn screen_frame(
    daemon: State<'_, Daemon>,
    after_seq: u64,
    timeout_ms: Option<u64>,
) -> Result<tauri::ipc::Response, String> {
    fetch_screen_bytes(&daemon, "/api/v1/screen/frame", after_seq, timeout_ms).await
}

#[tauri::command]
async fn screen_h264(
    state: State<'_, Daemon>,
    after_seq: u64,
    timeout_ms: Option<u64>,
) -> Result<tauri::ipc::Response, String> {
    fetch_screen_bytes(&state, "/api/v1/screen/frame/h264", after_seq, timeout_ms).await
}

#[tauri::command]
fn daemon_info(state: State<'_, Daemon>) -> serde_json::Value {
    serde_json::json!({ "port": state.port })
}

#[tauri::command]
async fn autostart_status(app: AppHandle) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_autostart::ManagerExt as _;
        app.autolaunch().is_enabled().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn set_autostart(app: AppHandle, enabled: bool) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_autostart::ManagerExt as _;
        let mgr = app.autolaunch();
        if enabled {
            mgr.enable().map_err(|e| e.to_string())?;
        } else {
            mgr.disable().map_err(|e| e.to_string())?;
        }
        let actual = mgr.is_enabled().unwrap_or(enabled);
        if let Some(ui) = app.try_state::<TrayUi<tauri::Wry>>() {
            ui.set_autostart_label(actual);
        }
        Ok(actual)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn set_fullscreen(app: AppHandle, fullscreen: bool) -> Result<(), String> {
    if let Some(w) = app.get_webview_window(trayui::MAIN_LABEL) {
        w.set_fullscreen(fullscreen).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn run() {
    let shell_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .enable_all()
        .build()
        .expect("build shell tokio runtime");
    tauri::async_runtime::set(shell_rt.handle().clone());

    let shell_handle = shell_rt.handle().clone();
    let daemon = build_daemon_state();
    tracing::info!(port = daemon.port, "shell starting against loopback daemon");

    static TRAY_RELEASED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            let has_deep_link = args.iter().any(|a| a.starts_with("tetherly://"));
            if !has_deep_link
                && !args
                    .iter()
                    .any(|a| a == "--minimized" || a == "--autostart")
            {
                trayui::show_main_window(app, None);
            }
        }))
        // Closing "main" or "tray-panel" hides cleanly while keeping WebViews warm.
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if trayui::hide_instead_of_close(window.label()) {
                    api.prevent_close();
                    if window.label() == trayui::TRAY_PANEL_LABEL {
                        trayui::hide_tray_panel(window.app_handle());
                    } else {
                        let app = window.app_handle();
                        if window.is_fullscreen().unwrap_or(false) {
                            let _ = window.set_fullscreen(false);
                        }
                        trayui::set_window_visible_cached(app, trayui::MAIN_LABEL, false);
                        #[cfg(windows)]
                        if let Some(wv) = app.get_webview_window(trayui::MAIN_LABEL) {
                            traywin::hide_windows_window(&wv);
                        } else {
                            let _ = window.hide();
                        }
                        #[cfg(not(windows))]
                        let _ = window.hide();
                        #[cfg(target_os = "macos")]
                        traymac::set_policy_if_needed(app, true);
                        tracing::info!("main window: close -> hide");
                    }
                }
            }
        })
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_deep_link::init())
        .manage(daemon)
        .manage(std::sync::Arc::new(events::LinkStateCell::default()))
        .manage(trayowner::Claimed(std::sync::atomic::AtomicBool::new(
            false,
        )))
        .manage(BannerSwitchCache::new())
        .invoke_handler(tauri::generate_handler![
            api,
            link_state,
            screen_frame,
            screen_h264,
            daemon_info,
            autostart_status,
            set_autostart,
            set_fullscreen,
            stage_send_files,
            get_shell_prefs,
            set_shell_prefs
        ])
        .setup(|app| {
            let start_minimized =
                std::env::args().any(|a| a == "--minimized" || a == "--autostart");
            let handle: AppHandle = app.handle().clone();
            let prefs_path = handle
                .path()
                .app_local_data_dir()
                .unwrap_or_else(|_| token::daemon_data_dir())
                .join("shell-prefs.json");
            handle.manage(traystate::ShellPrefsStore::load_or_default(prefs_path));

            if start_minimized {
                #[cfg(target_os = "macos")]
                {
                    traymac::record_initial_policy(true);
                    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                }
            } else {
                #[cfg(target_os = "macos")]
                traymac::record_initial_policy(false);
            }
            let port = handle.state::<Daemon>().port;
            let notice_seen = std::sync::Mutex::new(tray::NoticeSeen::new());

            let tray = TrayUi::build(&handle).map_err(|e| format!("tray init: {e}"))?;
            handle.manage(tray);
            trayui::prewarm_tray_panel(&handle);
            if !start_minimized {
                trayui::show_main_window(&handle, None);
            }

            // §6.3: watchdog reclaims without a link drop (sleep/wake) fallback
            // poll while linked (steady-state reclaim is driven by SSE).
            let rc = handle.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(trayowner::RECHECK).await;
                    let sse_live = rc.state::<std::sync::Arc<events::LinkStateCell>>().get()
                        == Some(events::LinkState::Live);
                    if sse_live {
                        let d = rc.state::<Daemon>();
                        if trayowner::recheck(&d).await {
                            rc.state::<trayowner::Claimed>().set(true);
                        }
                    }
                }
            });
            let cell = handle
                .state::<std::sync::Arc<events::LinkStateCell>>()
                .inner()
                .clone();
            let sse_app = handle.clone();
            tauri::async_runtime::spawn(events::run(
                sse_app.clone(),
                port,
                {
                    let tok_app = sse_app.clone();
                    move || tok_app.state::<Daemon>().refresh_token()
                },
                cell,
                move |app, link| {
                    let up = matches!(link, events::LinkState::Live | events::LinkState::Resyncing);
                    if let Some(ui) = app.try_state::<TrayUi<tauri::Wry>>() {
                        ui.on_link(up);
                    }
                    // §6.3 tray takeover: only claim once SSE handshake is Live
                    // so we never send a stale token during Resyncing.
                    let live = matches!(link, events::LinkState::Live);
                    if app.state::<trayowner::Claimed>().on_link(live) {
                        let app_claim = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let d = app_claim.state::<Daemon>();
                            if !trayowner::claim(&d).await {
                                app_claim.state::<trayowner::Claimed>().set(false);
                                return;
                            }
                            if let Ok(r) = d.request("GET", "/api/v1/settings", None).await {
                                if r.status == 200 {
                                    if let Some(ui) = app_claim.try_state::<TrayUi<tauri::Wry>>() {
                                        ui.hydrate_settings(true, &r.body);
                                    }
                                }
                            }
                        });
                    }
                },
                move |app, frame| {
                    if let Some(carry) = dragbadge::carry_from_frame(&frame.ty, &frame.data) {
                        dragbadge::apply(app, carry);
                        return false;
                    }
                    if frame.ty == "settings.changed" {
                        app.state::<BannerSwitchCache>().invalidate();
                        let sse_live = app.state::<std::sync::Arc<events::LinkStateCell>>().get()
                            == Some(events::LinkState::Live);
                        if trayowner::needs_reclaim(&frame.data) && sse_live {
                            let app_claim = app.clone();
                            tauri::async_runtime::spawn(async move {
                                let d = app_claim.state::<Daemon>();
                                if trayowner::claim(&d).await {
                                    app_claim.state::<trayowner::Claimed>().set(true);
                                } else {
                                    app_claim.state::<trayowner::Claimed>().set(false);
                                }
                            });
                        }
                    } else if frame.ty == "invalidated"
                        && matches!(
                            frame.data.get("topic").and_then(|v| v.as_str()),
                            Some("settings" | "notify")
                        )
                    {
                        app.state::<BannerSwitchCache>().invalidate();
                    }
                    // Desktop notifications (§6.2): seat takeover/return and unread activity.
                    let was_remote = app
                        .try_state::<TrayUi<tauri::Wry>>()
                        .map(|ui| ui.on_event(true, &frame.ty, &frame.data))
                        .unwrap_or(false);
                    let notice = notice_seen
                        .lock()
                        .map(|mut seen| {
                            tray::notice_for(was_remote, &frame.ty, &frame.data, &mut seen)
                        })
                        .unwrap_or_else(|_| {
                            tray::notice_for(
                                was_remote,
                                &frame.ty,
                                &frame.data,
                                &mut tray::NoticeSeen::new(),
                            )
                        });
                    if let Some(notice) = notice {
                        let cached = app.state::<BannerSwitchCache>().get();
                        match cached {
                            BANNER_OFF => {}
                            BANNER_ON => {
                                use tauri_plugin_notification::NotificationExt;
                                let _ = app
                                    .notification()
                                    .builder()
                                    .title(notice.title)
                                    .body(notice.body)
                                    .show();
                            }
                            _ => {
                                let notify_app = app.clone();
                                tauri::async_runtime::spawn(async move {
                                    let d = notify_app.state::<Daemon>();
                                    let enabled = matches!(
                                        d.request("GET", "/api/v1/notify/config", None).await,
                                        Ok(r) if r.status == 200 && tray::notices_enabled(&r.body)
                                    );
                                    notify_app.state::<BannerSwitchCache>().set(enabled);
                                    if enabled {
                                        use tauri_plugin_notification::NotificationExt;
                                        let _ = notify_app
                                            .notification()
                                            .builder()
                                            .title(notice.title)
                                            .body(notice.body)
                                            .show();
                                    }
                                });
                            }
                        }
                    }
                    true
                },
            ));

            // Menu action: the share pause switch is settings.general.advertise
            let act = handle.clone();
            handle.listen(trayui::TOGGLE_REQUEST, move |_| {
                let app = act.clone();
                tauri::async_runtime::spawn(async move {
                    let d = app.state::<Daemon>();
                    let current = match d.request("GET", "/api/v1/settings", None).await {
                        Ok(r) if r.status == 200 => r.body,
                        Ok(r) => {
                            tracing::warn!("tray toggle: settings read {} ", r.status);
                            return;
                        }
                        Err(e) => {
                            tracing::warn!("tray toggle failed: {e}");
                            return;
                        }
                    };
                    let on = current["general"]["advertise"].as_bool().unwrap_or(true);
                    let patch = serde_json::json!({"advertise": !on});
                    match d.request("PATCH", "/api/v1/settings", Some(&patch)).await {
                        Ok(_) => tracing::info!("tray toggle: advertise -> {}", !on),
                        Err(e) => tracing::warn!("tray toggle failed: {e}"),
                    }
                });
            });
            let reclaim_act = handle.clone();
            handle.listen(trayui::RECLAIM_REQUEST, move |_| {
                let app = reclaim_act.clone();
                tauri::async_runtime::spawn(async move {
                    let d = app.state::<Daemon>();
                    match d
                        .request(
                            "POST",
                            "/api/v1/input/release",
                            Some(&serde_json::json!({})),
                        )
                        .await
                    {
                        Ok(r) if r.status < 300 => tracing::info!("tray reclaim: released input"),
                        Ok(r) => tracing::warn!("tray reclaim: HTTP {}", r.status),
                        Err(e) => tracing::warn!("tray reclaim failed: {e}"),
                    }
                });
            });
            let clip_act = handle.clone();
            handle.listen(trayui::SYNC_CLIP_REQUEST, move |_| {
                let app = clip_act.clone();
                tauri::async_runtime::spawn(async move {
                    let d = app.state::<Daemon>();
                    match d
                        .request("POST", "/api/v1/clip/sync", Some(&serde_json::json!({})))
                        .await
                    {
                        Ok(r) if r.status < 300 => {
                            tracing::info!("tray sync clip: synced clipboard");
                        }
                        Ok(r) => tracing::warn!("tray sync clip: HTTP {}", r.status),
                        Err(e) => tracing::warn!("tray sync clip failed: {e}"),
                    }
                });
            });
            // Tray panel SPA actions (§6.3/§225)
            let act = handle.clone();
            handle.listen(traybridge::TRAY_ACTION_CHANNEL, move |ev| {
                if let Ok(payload) = serde_json::from_str::<serde_json::Value>(ev.payload()) {
                    match payload["action"].as_str().unwrap_or_default() {
                        "open-main" => {
                            let nav = payload["route"].as_str().map(|route| trayui::PendingNav {
                                route: route.to_string(),
                                peer: payload["peer"].as_str().map(ToString::to_string),
                            });
                            trayui::hide_tray_panel(&act);
                            trayui::show_main_window(&act, nav);
                        }
                        "close" => trayui::hide_tray_panel(&act),
                        "quit" => act.exit(0),
                        "resize" => {
                            if let Some(h) = payload["height"].as_f64() {
                                trayui::resize_panel(&act, h);
                            }
                        }
                        _ => {}
                    }
                }
            });
            // 深链接 (§6.3): tetherly://open opens the main window.
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                let dl = handle.clone();
                handle.deep_link().on_open_url(move |_| {
                    trayui::show_main_window(&dl, None);
                });
                if handle.deep_link().get_current().is_ok_and(|c| c.is_some()) {
                    trayui::show_main_window(&handle, None);
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tetherly shell")
        .run(move |app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                trayui::show_main_window(app, None);
                return;
            }
            let exiting = match event {
                tauri::RunEvent::ExitRequested { api, code, .. } => {
                    if code.is_none() {
                        api.prevent_exit();
                        return;
                    }
                    true
                }
                tauri::RunEvent::Exit => true,
                _ => false,
            };
            if exiting && !TRAY_RELEASED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let d = app.state::<Daemon>();
                if app.state::<trayowner::Claimed>().is_claimed() {
                    let _ = shell_handle.block_on(tokio::time::timeout(
                        std::time::Duration::from_millis(500),
                        trayowner::release(&d),
                    ));
                }
            }
        });
    drop(shell_rt);
}

fn main() {
    // §147/§238: shell diagnostics. Default to a rotating file (Finder and
    // autostart launches discard stderr, which left a dead tray untraceable);
    // fall back to stderr when the log cannot be opened.
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"))
    };
    match shelllog::open() {
        Some((_, file)) => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init(),
        None => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_writer(std::io::stderr)
            .init(),
    }
    run()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Env vars are process-global: take the shared lock from token::tests so
    // parallel cargo tests serialize instead of racing (§124 flake family).
    #[test]
    fn build_daemon_state_sequential() {
        let _guard = token::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // No env token, no data dir: the shell must STILL build state
        // (degraded mode) — it used to exit(1) and die before the tray
        // existed when login raced the daemon's first token mint
        // (production 2026-11-25).
        unsafe { std::env::remove_var("TETHERLY_API_TOKEN") };
        unsafe { std::env::set_var("TETHERLY_DATA_DIR", "/nonexistent-shell-test") };
        let d = build_daemon_state();
        assert_eq!(d.token(), "");
        assert_eq!(d.port, token::DEFAULT_UI_PORT);

        // Env token present: state builds with it, port falls back to default.
        unsafe { std::env::set_var("TETHERLY_API_TOKEN", "tok") };
        let d = build_daemon_state();
        assert_eq!(d.token(), "tok");
        assert_eq!(d.port, token::DEFAULT_UI_PORT);
        unsafe { std::env::remove_var("TETHERLY_API_TOKEN") };
        unsafe { std::env::remove_var("TETHERLY_DATA_DIR") };
    }

    #[test]
    fn sanitize_staged_basename_strips_separators_and_dots() {
        assert_eq!(sanitize_staged_basename("report.pdf"), "report.pdf");
        assert_eq!(
            sanitize_staged_basename("../../etc/passwd"),
            "_.._etc_passwd"
        );
        assert_eq!(sanitize_staged_basename("..."), "file.bin");
        assert_eq!(sanitize_staged_basename("a b/c\\d:e.txt"), "a_b_c_d_e.txt");
    }

    #[tokio::test]
    async fn stage_send_files_into_copies_regular_files_and_rejects_invalid_inputs() {
        let root = std::env::temp_dir().join(format!(
            "tetherly-shell-stage-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let src_dir = root.join("src");
        let stage_dir = root.join("stage");
        std::fs::create_dir_all(&src_dir).expect("create src_dir");

        assert!(stage_send_files_into(&stage_dir, &[]).await.is_err());

        let too_many: Vec<String> = (0..65).map(|i| format!("f{i}.txt")).collect();
        assert!(stage_send_files_into(&stage_dir, &too_many).await.is_err());

        assert!(
            stage_send_files_into(&stage_dir, &[src_dir.to_string_lossy().into_owned()])
                .await
                .is_err()
        );

        let src_file = src_dir.join("hello world.txt");
        std::fs::write(&src_file, b"tetherly-payload").expect("write src file");
        let staged = stage_send_files_into(&stage_dir, &[src_file.to_string_lossy().into_owned()])
            .await
            .expect("stage copy");
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].name, "hello world.txt");
        assert_eq!(staged[0].size, 16);
        assert!(staged[0].staged_rel.ends_with("_hello_world.txt"));
        assert_eq!(
            std::fs::read(stage_dir.join(&staged[0].staged_rel)).expect("read staged copy"),
            b"tetherly-payload"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn daemon_caches_token_until_explicit_refresh() {
        let _guard = token::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("tetherly-cache-tok-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("api.token"), "tok-1\n").unwrap();
        unsafe {
            std::env::remove_var("TETHERLY_API_TOKEN");
            std::env::set_var("TETHERLY_DATA_DIR", &dir);
        }
        let d = build_daemon_state();
        assert_eq!(d.token(), "tok-1");
        std::fs::write(dir.join("api.token"), "tok-2\n").unwrap();
        // Steady-state calls return cached token with zero disk read.
        assert_eq!(d.token(), "tok-1");
        // Explicit refresh picks up daemon rotation.
        assert_eq!(d.refresh_token(), "tok-2");
        assert_eq!(d.token(), "tok-2");
        unsafe { std::env::remove_var("TETHERLY_DATA_DIR") };
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_screen_bytes_error_emits_structured_json() {
        let body = br#"{"error":{"code":"unavailable","message":"no frame"}}"#;
        let v: serde_json::Value =
            serde_json::from_str(&format_screen_bytes_error(503, body)).unwrap();
        assert_eq!(v["status"], 503);
        assert_eq!(v["code"], "unavailable");
        assert_eq!(v["message"], "no frame");

        let v2: serde_json::Value =
            serde_json::from_str(&format_screen_bytes_error(502, b"plain")).unwrap();
        assert_eq!(v2["status"], 502);
        assert_eq!(v2["code"], "http_error");
        assert_eq!(v2["message"], "HTTP 502");
    }
}
