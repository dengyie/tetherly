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
pub mod trayowner;
pub mod trayui;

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

/// State handed to the `api` command: daemon port + token. The token is
/// re-read from disk on every use ([`token::fresh_or`]) because the daemon
/// rotates it on restart; the startup copy is only the fallback. It lives
/// here only; the WebView cannot read app state.
#[derive(Debug)]
pub struct Daemon {
    pub port: u16,
    startup_token: String,
}

impl Daemon {
    /// Current daemon token (follows restart rotation).
    pub fn token(&self) -> String {
        token::fresh_or(&self.startup_token)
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
    // recover manually — `fresh_or` picks up the real token on the next
    // backoff attempt.
    Daemon {
        port: token::ui_port(),
        startup_token: token::read_api_token().unwrap_or_default(),
    }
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
    proxy::request(daemon.port, &daemon.token(), &method, &path, body.as_ref())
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

fn run() {
    let daemon = build_daemon_state();
    tracing::info!(port = daemon.port, "shell starting against loopback daemon");

    tauri::Builder::default()
        // §230: must be the first plugin. A second launch (the daemon's
        // tray "open main window" ShellExecutes tetherly://open, which on
        // Windows starts a NEW process) forwards its deep link to this
        // instance — the deep-link feature re-emits it to on_open_url — and
        // exits, so the click always surfaces the one running client.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args.iter().any(|a| a == "--minimized" || a == "--autostart") {
                trayui::show_main_window(app);
            }
        }))
        // §239: closing the main window hides it (tray app) so 打开主窗口
        // can bring it back; destroying it left the menu item dead.
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if trayui::hide_instead_of_close(window.label()) {
                    api.prevent_close();
                    let _ = window.hide();
                    #[cfg(target_os = "macos")]
                    let _ = window
                        .app_handle()
                        .set_activation_policy(tauri::ActivationPolicy::Accessory);
                    tracing::info!("main window: close -> hide");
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
        .invoke_handler(tauri::generate_handler![api, link_state, stage_send_files])
        .setup(|app| {
            if std::env::args().any(|a| a == "--minimized" || a == "--autostart") {
                if let Some(w) = app.get_webview_window(trayui::MAIN_LABEL) {
                    let _ = w.hide();
                }
                #[cfg(target_os = "macos")]
                let _ = app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            }
            let handle: AppHandle = app.handle().clone();
            let port = handle.state::<Daemon>().port;
            let token = handle.state::<Daemon>().token();
            // The single SSE connection for every window (main + tray panel).
            // §147: BOTH channel listeners register BEFORE the SSE task
            // spawns. The loopback handshake completes in milliseconds —
            // with listeners registered after the spawn, the first
            // `Live`/snapshot lands in the void and (because a healthy
            // connection never reconnects) the shell would never claim the
            // tray (production 2026-11-17).
            let fwd = handle.clone();
            // §177: identity dedup for activity notifications — the daemon
            // republishes the full Activity section on every related change,
            // so the seen-set must live ACROSS frames (owned by this
            // listener), not inside notice_for.
            let notice_seen = std::sync::Mutex::new(tray::NoticeSeen::new());
            handle.listen(events::EVENT_CHANNEL, move |ev| {
                if let Ok(frame) = serde_json::from_str::<events::WireEvent>(ev.payload()) {
                    if let Some(carry) = dragbadge::carry_from_frame(&frame.ty, &frame.data) {
                        dragbadge::apply(&fwd, carry);
                        return;
                    }
                    // Desktop notifications (§6.2): seat takeover/return and
                    // unread activity. `was_remote` is the fold state BEFORE
                    // this frame so repeated remote frames stay silent.
                    let was_remote = fwd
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
                        // §234: desktop notifications are opt-in. The daemon's
                        // banner switch (default OFF) is the single source of
                        // truth — read it per notice so a settings change
                        // applies at once without a cache to invalidate.
                        let app = fwd.clone();
                        tauri::async_runtime::spawn(async move {
                            let d = app.state::<Daemon>();
                            let enabled = matches!(
                                proxy::request(d.port, &d.token(), "GET", "/api/v1/notify/config", None).await,
                                Ok(r) if r.status == 200 && tray::notices_enabled(&r.body)
                            );
                            if enabled {
                                use tauri_plugin_notification::NotificationExt;
                                let _ = app
                                    .notification()
                                    .builder()
                                    .title(notice.title)
                                    .body(notice.body)
                                    .show();
                            }
                        });
                    }
                }
            });
            let fwd = handle.clone();
            handle.listen(events::LINK_CHANNEL, move |ev| {
                let up = matches!(
                    serde_json::from_str::<events::LinkState>(ev.payload()),
                    Ok(events::LinkState::Live | events::LinkState::Resyncing)
                );
                if let Some(ui) = fwd.try_state::<TrayUi<tauri::Wry>>() {
                    ui.on_link(up);
                }
                // §6.3 tray takeover: every down→up edge (re)claims the
                // surface — a restarted daemon or a watchdog reclaim resets
                // the owner, so a once-per-process claim left two icons.
                if fwd.state::<trayowner::Claimed>().on_link(up) {
                    let d = fwd.state::<Daemon>();
                    let (port, token) = (d.port, d.token());
                    tauri::async_runtime::spawn(async move {
                        trayowner::claim(port, &token).await;
                    });
                }
            });
            // §6.3: watchdog reclaims without a link drop (sleep/wake) are
            // invisible to the edge claim above — poll while linked.
            let rc = handle.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(trayowner::RECHECK).await;
                    let linked = rc
                        .state::<trayowner::Claimed>()
                        .0
                        .load(std::sync::atomic::Ordering::SeqCst);
                    if linked {
                        let d = rc.state::<Daemon>();
                        let (port, token) = (d.port, d.token());
                        trayowner::recheck(port, &token).await;
                    }
                }
            });
            let cell = handle
                .state::<std::sync::Arc<events::LinkStateCell>>()
                .inner()
                .clone();
            tauri::async_runtime::spawn(events::run(handle.clone(), port, token, cell));

            // Tray: real-state sync (§6.2). The SSE task forwards frames to
            // the tray through app events; the tray answers menu actions the
            // same way so no shared state crosses the runtime boundary.
            let tray = TrayUi::build(&handle).map_err(|e| format!("tray init: {e}"))?;
            handle.manage(tray);
            // Menu action: the share pause switch is settings.general.advertise
            // (PATCH /api/v1/settings) — the same switch the SPA settings page
            // exposes. Read-modify-write so the patch always sets a field.
            let act = handle.clone();
            handle.listen(trayui::TOGGLE_REQUEST, move |_| {
                let app = act.clone();
                tauri::async_runtime::spawn(async move {
                    let d = app.state::<Daemon>();
                    let current =
                        match proxy::request(d.port, &d.token(), "GET", "/api/v1/settings", None)
                            .await
                        {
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
                    // SettingsPatch is FLAT (deny_unknown_fields): the old
                    // nested `{"general": {...}}` body parsed as a 400.
                    let patch = serde_json::json!({"advertise": !on});
                    match proxy::request(
                        d.port,
                        &d.token(),
                        "PATCH",
                        "/api/v1/settings",
                        Some(&patch),
                    )
                    .await
                    {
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
                    match proxy::request(
                        d.port,
                        &d.token(),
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
            // Tray panel SPA actions (§6.3/§225): 打开主窗口 shows the main
            // shell and hides the popover; 关闭 only hides; 退出 ends the
            // shell. Toggles/errors are already reflected via the
            // settings.changed event loop, so they need no hook here.
            let act = handle.clone();
            handle.listen(traybridge::TRAY_ACTION_CHANNEL, move |ev| {
                if let Ok(payload) = serde_json::from_str::<serde_json::Value>(ev.payload()) {
                    match payload["action"].as_str().unwrap_or_default() {
                        "open-main" => {
                            trayui::show_main_window(&act);
                            trayui::hide_tray_panel(&act);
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
            // Pre-warm the tray popover hidden off the critical startup path so
            // the first status-bar / tray click opens immediately.
            let prewarm_app = handle.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                let inner = prewarm_app.clone();
                let _ = prewarm_app.run_on_main_thread(move || trayui::prewarm_panel(&inner));
            });
            // 深链接 (§6.3): tetherly://open (any tetherly:// url) opens the
            // main window — covers cold start via get_current + runtime via
            // on_open_url. Scheme comes from plugins.deep-link.desktop in
            // tauri.conf.json; the bundler registers it per-platform.
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                let dl = handle.clone();
                handle.deep_link().on_open_url(move |_| {
                    trayui::show_main_window(&dl);
                });
                if handle.deep_link().get_current().is_ok_and(|c| c.is_some()) {
                    trayui::show_main_window(&handle);
                }
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tetherly shell")
        .run(|app, event| {
            // §6.3 tray takeover: clean exit releases the claim so the
            // built-in tray returns immediately, not after the daemon's
            // 10s reclaim window. Best-effort: the watchdog covers crashes.
            // §239: Dock icon click with the main window hidden reopens it.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                trayui::show_main_window(app);
                return;
            }
            if let tauri::RunEvent::ExitRequested { .. } = event {
                let d = app.state::<Daemon>();
                let once = app.state::<trayowner::Claimed>();
                if once.0.load(std::sync::atomic::Ordering::SeqCst) {
                    // Synchronous best-effort on a fresh runtime; the
                    // process is exiting, so a short deadline is plenty.
                    let port = d.port;
                    let token = d.token();
                    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        let _ = rt.block_on(async move {
                            tokio::time::timeout(
                                std::time::Duration::from_secs(2),
                                trayowner::release(port, &token),
                            )
                            .await
                            .ok()
                        });
                    }
                }
            }
        });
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
}
