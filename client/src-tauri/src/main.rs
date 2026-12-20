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
pub mod mirrorwin;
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

use tauri::{AppHandle, Emitter, Manager, State};

use crate::trayui::TrayUi;

pub const FULLSCREEN_CHANNEL: &str = "tetherly://fullscreen";

static MAIN_FULLSCREEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn sync_fullscreen_flag(flag: &std::sync::atomic::AtomicBool, next: bool) -> bool {
    flag.swap(next, std::sync::atomic::Ordering::SeqCst) != next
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
        let request_timeout = tetherly_loopback::request_timeout_for(method, path);
        let reply = proxy::request_with_timeouts(
            self.port,
            &tok,
            method,
            path,
            body,
            tetherly_loopback::CONNECT_TIMEOUT,
            request_timeout,
        )
        .await?;
        if reply.status == 401 {
            let refreshed = self.refresh_token();
            if refreshed != tok && !refreshed.is_empty() {
                return proxy::request_with_timeouts(
                    self.port,
                    &refreshed,
                    method,
                    path,
                    body,
                    tetherly_loopback::CONNECT_TIMEOUT,
                    request_timeout,
                )
                .await;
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
            if !refreshed.is_empty() && refreshed != token {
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
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
    fn set(&self, enabled: bool) {
        self.0.store(
            if enabled { BANNER_ON } else { BANNER_OFF },
            std::sync::atomic::Ordering::Release,
        );
    }
    fn invalidate(&self) {
        self.0
            .store(BANNER_UNKNOWN, std::sync::atomic::Ordering::Release);
    }
}

fn spawn_banner_notification(app: AppHandle, notice: tray::Notice) {
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_notification::NotificationExt;
        let _ = app
            .notification()
            .builder()
            .title(notice.title)
            .body(notice.body)
            .show();
    });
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

/// Short-lived canonical path allowlist populated exclusively from native OS
/// drag-drop events (`main` / `phone-mirror`) and the native `pick_send_files`
/// command, preventing compromised frontend code from staging arbitrary files.
#[derive(Debug, Default)]
pub struct SendFileAllowlist {
    entries: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::time::Instant>>,
}

const SEND_ALLOWLIST_TTL: std::time::Duration = std::time::Duration::from_secs(180);
const SEND_ALLOWLIST_MAX_ENTRIES: usize = 512;

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn canonicalize_safe_path(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let meta =
        std::fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if is_symlink_or_reparse(&meta) {
        return Err(format!(
            "symlinks and junctions are not allowed: {}",
            path.display()
        ));
    }
    std::fs::canonicalize(path).map_err(|e| format!("canonicalize {}: {e}", path.display()))
}

impl SendFileAllowlist {
    fn prune_expired(
        map: &mut std::collections::HashMap<std::path::PathBuf, std::time::Instant>,
        now: std::time::Instant,
    ) {
        map.retain(|_, exp| *exp >= now);
    }

    pub fn authorize_paths_at<P: AsRef<std::path::Path>>(
        &self,
        paths: &[P],
        now: std::time::Instant,
        ttl: std::time::Duration,
    ) -> usize {
        let mut authorized = Vec::with_capacity(paths.len());
        for p in paths {
            if let Ok(canon) = canonicalize_safe_path(p.as_ref()) {
                authorized.push(canon);
            }
        }
        if authorized.is_empty() {
            return 0;
        }
        let Ok(mut map) = self.entries.lock() else {
            return 0;
        };
        Self::prune_expired(&mut map, now);
        let exp = now + ttl;
        let mut count = 0usize;
        for canon in authorized {
            if map.len() >= SEND_ALLOWLIST_MAX_ENTRIES && !map.contains_key(&canon) {
                if let Some(oldest_key) =
                    map.iter().min_by_key(|(_, ts)| *ts).map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                }
            }
            map.insert(canon, exp);
            count += 1;
        }
        count
    }

    pub fn authorize_paths<P: AsRef<std::path::Path>>(&self, paths: &[P]) -> usize {
        self.authorize_paths_at(paths, std::time::Instant::now(), SEND_ALLOWLIST_TTL)
    }

    pub fn verify_authorized_at(
        &self,
        raw_paths: &[String],
        now: std::time::Instant,
    ) -> Result<(), String> {
        if raw_paths.is_empty() || raw_paths.len() > 64 {
            return Err("paths must contain 1..=64 entries".into());
        }
        let mut canonicals = Vec::with_capacity(raw_paths.len());
        for raw in raw_paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("empty path in send list".into());
            }
            let path = std::path::Path::new(trimmed);
            canonicals.push((path.to_path_buf(), canonicalize_safe_path(path)?));
        }
        let mut map = self
            .entries
            .lock()
            .map_err(|_| "send allowlist lock poisoned".to_string())?;
        Self::prune_expired(&mut map, now);
        for (orig, canon) in canonicals {
            let allowed = map.get(&canon).is_some_and(|exp| *exp >= now)
                || canon
                    .ancestors()
                    .skip(1)
                    .any(|anc| map.get(anc).is_some_and(|exp| *exp >= now));
            if !allowed {
                return Err(format!(
                    "path is not authorized by native drop or file picker: {}",
                    orig.display()
                ));
            }
        }
        Ok(())
    }

    pub fn verify_authorized(&self, raw_paths: &[String]) -> Result<(), String> {
        self.verify_authorized_at(raw_paths, std::time::Instant::now())
    }
}

async fn expand_send_entries(paths: &[String]) -> Result<Vec<(std::path::PathBuf, u64)>, String> {
    const MAX_FILES: usize = 256;
    const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
    const MAX_TOTAL_BYTES: u64 = 20 * 1024 * 1024 * 1024;
    const MAX_DIR_DEPTH: usize = 16;

    if paths.is_empty() || paths.len() > 64 {
        return Err("paths must contain 1..=64 entries".into());
    }

    let mut out: Vec<(std::path::PathBuf, u64)> = Vec::with_capacity(paths.len());
    let mut total_bytes: u64 = 0;

    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty path in send list".into());
        }
        let root = std::path::PathBuf::from(trimmed);
        let meta = tokio::fs::symlink_metadata(&root)
            .await
            .map_err(|e| format!("stat {}: {e}", root.display()))?;
        if is_symlink_or_reparse(&meta) {
            return Err(format!(
                "symlinks and junctions are not allowed: {}",
                root.display()
            ));
        }
        if meta.is_file() {
            let size = meta.len();
            if size > MAX_FILE_BYTES {
                return Err(format!("file exceeds 10 GiB limit: {}", root.display()));
            }
            if out.len() >= MAX_FILES {
                return Err(format!(
                    "expanded selection exceeds {MAX_FILES} files limit"
                ));
            }
            total_bytes = total_bytes
                .checked_add(size)
                .filter(|&b| b <= MAX_TOTAL_BYTES)
                .ok_or_else(|| "total staged size exceeds 20 GiB limit".to_string())?;
            out.push((root, size));
        } else if meta.is_dir() {
            let mut stack: Vec<(std::path::PathBuf, usize)> = vec![(root, 0)];
            while let Some((dir, depth)) = stack.pop() {
                if depth >= MAX_DIR_DEPTH {
                    return Err(format!(
                        "directory nesting exceeds {MAX_DIR_DEPTH} levels: {}",
                        dir.display()
                    ));
                }
                let mut rd = tokio::fs::read_dir(&dir)
                    .await
                    .map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
                let mut children = Vec::new();
                while let Some(entry) = rd
                    .next_entry()
                    .await
                    .map_err(|e| format!("read_dir {}: {e}", dir.display()))?
                {
                    children.push(entry.path());
                }
                children.sort();
                for child in children.into_iter().rev() {
                    let cmeta = tokio::fs::symlink_metadata(&child)
                        .await
                        .map_err(|e| format!("stat {}: {e}", child.display()))?;
                    if is_symlink_or_reparse(&cmeta) {
                        return Err(format!(
                            "symlinks and junctions are not allowed: {}",
                            child.display()
                        ));
                    }
                    if cmeta.is_dir() {
                        stack.push((child, depth + 1));
                    } else if cmeta.is_file() {
                        let size = cmeta.len();
                        if size > MAX_FILE_BYTES {
                            return Err(format!("file exceeds 10 GiB limit: {}", child.display()));
                        }
                        if out.len() >= MAX_FILES {
                            return Err(format!(
                                "expanded selection exceeds {MAX_FILES} files limit"
                            ));
                        }
                        total_bytes = total_bytes
                            .checked_add(size)
                            .filter(|&b| b <= MAX_TOTAL_BYTES)
                            .ok_or_else(|| "total staged size exceeds 20 GiB limit".to_string())?;
                        out.push((child, size));
                    } else {
                        return Err(format!("not a regular file: {}", child.display()));
                    }
                }
            }
        } else {
            return Err(format!("not a regular file: {}", root.display()));
        }
    }

    if out.is_empty() {
        return Err("not a regular file or empty directory".into());
    }
    Ok(out)
}

/// Copy 1..=64 regular local files or directories (expanding recursively,
/// rejecting symlinks/junctions and enforcing bounded file/size limits) into `stage_dir`.
pub async fn stage_send_files_into(
    stage_dir: &std::path::Path,
    paths: &[String],
) -> Result<Vec<StagedSendFile>, String> {
    let expanded = expand_send_entries(paths).await?;
    tokio::fs::create_dir_all(stage_dir)
        .await
        .map_err(|e| format!("create send/ui dir: {e}"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut staged_paths: Vec<std::path::PathBuf> = Vec::with_capacity(expanded.len());
    let res: Result<Vec<StagedSendFile>, String> = async {
        let mut out = Vec::with_capacity(expanded.len());
        for (idx, (src, size)) in expanded.into_iter().enumerate() {
            let name = src
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| "file.bin".to_string());
            let safe = sanitize_staged_basename(&name);
            let staged_rel = format!("{stamp:x}_{}_{idx}_{safe}", std::process::id());
            let dst = stage_dir.join(&staged_rel);
            staged_paths.push(dst.clone());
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
    .await;
    if let Err(err) = res {
        for path in &staged_paths {
            let _ = tokio::fs::remove_file(path).await;
        }
        return Err(err);
    }
    res
}

pub async fn stage_send_files_with_allowlist_into(
    stage_dir: &std::path::Path,
    allowlist: &SendFileAllowlist,
    paths: &[String],
) -> Result<Vec<StagedSendFile>, String> {
    allowlist.verify_authorized(paths)?;
    stage_send_files_into(stage_dir, paths).await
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

fn open_native_file_picker() -> Result<Vec<std::path::PathBuf>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;\
            Add-Type -AssemblyName System.Windows.Forms;\
            [System.Windows.Forms.Application]::EnableVisualStyles();\
            $owner=New-Object System.Windows.Forms.Form -Property @{TopMost=$true};\
            $dlg=New-Object System.Windows.Forms.OpenFileDialog;\
            $dlg.Multiselect=$true;\
            if($dlg.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK){\
              $dlg.FileNames|ForEach-Object{[Console]::Out.WriteLine($_)}\
            };\
            $owner.Dispose()";
        let output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-STA",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("open file dialog failed: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("file dialog failed: {}", stderr.trim()));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(std::path::PathBuf::from)
            .collect())
    }
    #[cfg(target_os = "macos")]
    {
        let script = r#"try
set chosen to choose file with multiple selections allowed
on error number -128
return ""
end try
set outText to ""
repeat with f in chosen
set outText to outText & POSIX path of f & linefeed
end repeat
return outText"#;
        let output = std::process::Command::new("osascript")
            .arg("-e")
            .arg(script)
            .output()
            .map_err(|e| format!("open file dialog failed: {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("file dialog failed: {}", stderr.trim()));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        Ok(stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(std::path::PathBuf::from)
            .collect())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let zenity = std::process::Command::new("zenity")
            .args(["--file-selection", "--multiple", "--separator=\n"])
            .output();
        if let Ok(output) = zenity {
            if output.status.code() == Some(1) {
                return Ok(Vec::new());
            }
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                return Ok(stdout
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(std::path::PathBuf::from)
                    .collect());
            }
        }
        let kdialog = std::process::Command::new("kdialog")
            .args(["--getopenfilename", ".", "--multiple", "--separate-output"])
            .output()
            .map_err(|e| format!("open file dialog failed: {e}"))?;
        if kdialog.status.code() == Some(1) {
            return Ok(Vec::new());
        }
        if !kdialog.status.success() {
            let stderr = String::from_utf8_lossy(&kdialog.stderr);
            return Err(format!("file dialog failed: {}", stderr.trim()));
        }
        let stdout = String::from_utf8_lossy(&kdialog.stdout);
        Ok(stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(std::path::PathBuf::from)
            .collect())
    }
}

#[tauri::command]
async fn pick_send_files(
    window: tauri::WebviewWindow,
    allowlist: State<'_, SendFileAllowlist>,
) -> Result<Vec<String>, String> {
    if window.label() == trayui::TRAY_PANEL_LABEL {
        return Err("pick_send_files is not permitted from tray-panel".into());
    }
    let picked = tokio::task::spawn_blocking(open_native_file_picker)
        .await
        .map_err(|e| format!("file picker task failed: {e}"))??;
    if picked.is_empty() {
        return Ok(Vec::new());
    }
    allowlist.authorize_paths(&picked);
    Ok(picked
        .into_iter()
        .filter_map(|p| {
            canonicalize_safe_path(&p)
                .ok()
                .map(|_| p.to_string_lossy().into_owned())
        })
        .collect())
}

/// Copy user-selected local files into `<data_dir>/send/ui/` so even a low-tier
/// `client.token` can send arbitrary-sized files through `POST /api/v1/transfers/client`
/// without granting arbitrary filesystem read access to the daemon.
#[tauri::command]
async fn stage_send_files(
    window: tauri::WebviewWindow,
    allowlist: State<'_, SendFileAllowlist>,
    paths: Vec<String>,
) -> Result<Vec<StagedSendFile>, String> {
    if window.label() == trayui::TRAY_PANEL_LABEL {
        return Err("stage_send_files is not permitted from tray-panel".into());
    }
    let stage_dir = token::daemon_data_dir().join("send").join("ui");
    stage_send_files_with_allowlist_into(&stage_dir, &allowlist, &paths).await
}

const MAX_UNSTAGE_FILES: usize = 256;

fn validate_staged_rel_name(raw: &str) -> Result<&str, String> {
    let clean = raw.trim();
    if clean.is_empty()
        || clean == "."
        || clean == ".."
        || clean.contains(['/', '\\', ':', '\0'])
        || clean.chars().any(char::is_control)
    {
        return Err(format!("invalid staged filename: {raw}"));
    }
    let mut comps = std::path::Path::new(clean).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(clean),
        _ => Err(format!("invalid staged filename: {raw}")),
    }
}

fn unstage_send_files_from(
    stage_dir: &std::path::Path,
    staged_rels: &[String],
) -> Result<usize, String> {
    if staged_rels.is_empty() {
        return Ok(0);
    }
    if staged_rels.len() > MAX_UNSTAGE_FILES {
        return Err(format!(
            "too many staged files to remove (max {MAX_UNSTAGE_FILES})"
        ));
    }
    let validated: Vec<&str> = staged_rels
        .iter()
        .map(|s| validate_staged_rel_name(s))
        .collect::<Result<Vec<_>, _>>()?;
    if !stage_dir.exists() {
        return Ok(0);
    }
    let canon_dir =
        std::fs::canonicalize(stage_dir).map_err(|e| format!("stage dir unavailable: {e}"))?;
    let mut removed = 0usize;
    for rel in validated {
        let candidate = canon_dir.join(rel);
        let meta = match std::fs::symlink_metadata(&candidate) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("inspect staged file {rel}: {e}")),
        };
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(format!(
                "staged path must be a regular non-symlink file: {rel}"
            ));
        }
        let canon_file = std::fs::canonicalize(&candidate)
            .map_err(|e| format!("resolve staged file {rel}: {e}"))?;
        if canon_file.parent() != Some(canon_dir.as_path()) || !canon_file.starts_with(&canon_dir) {
            return Err(format!("staged path escapes staging directory: {rel}"));
        }
        match std::fs::remove_file(&canon_file) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove staged file {rel}: {e}")),
        }
    }
    Ok(removed)
}

/// Remove previously staged files inside `<data_dir>/send/ui/` when the user
/// cancels a transfer or the component unmounts after staging.
#[tauri::command]
async fn unstage_send_files(
    window: tauri::WebviewWindow,
    staged_rels: Vec<String>,
) -> Result<usize, String> {
    if !matches!(window.label(), trayui::MAIN_LABEL | mirrorwin::MIRROR_LABEL) {
        return Err("unstage_send_files is only permitted from main or phone-mirror".into());
    }
    let stage_dir = token::daemon_data_dir().join("send").join("ui");
    tokio::task::spawn_blocking(move || unstage_send_files_from(&stage_dir, &staged_rels))
        .await
        .map_err(|e| format!("unstage task failed: {e}"))?
}

const MAX_SNAPSHOT_BYTES: usize = 24 * 1024 * 1024;
const MAX_SNAPSHOT_B64_BYTES: usize = 33 * 1024 * 1024;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

fn sanitize_snapshot_filename(raw: &str) -> String {
    let leaf = raw
        .trim()
        .rsplit(['/', '\\'])
        .find(|s| !s.trim().is_empty())
        .unwrap_or("tetherly-snapshot");
    let without_ext = if leaf.len() >= 4 && leaf[leaf.len() - 4..].eq_ignore_ascii_case(".png") {
        &leaf[..leaf.len() - 4]
    } else {
        leaf
    };
    let mut stem = String::new();
    for ch in without_ext.chars() {
        if stem.len() >= 88 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            stem.push(ch);
        } else {
            stem.push('_');
        }
    }
    let clean_stem = stem.trim_matches(['.', '_']);
    if clean_stem.is_empty() {
        "tetherly-snapshot.png".to_string()
    } else {
        format!("{clean_stem}.png")
    }
}

fn decode_base64_strict(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty base64 payload".to_string());
    }
    if trimmed.len() > MAX_SNAPSHOT_B64_BYTES {
        return Err("snapshot payload exceeds size limit".to_string());
    }
    let mut clean: Vec<u8> = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        clean.push(b);
    }
    if clean.is_empty() || clean.len() % 4 != 0 {
        return Err("invalid base64 length".to_string());
    }
    let decode_val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (idx, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = (idx + 1) * 4 == clean.len();
        let pad_count = chunk.iter().rev().take_while(|&&b| b == b'=').count();
        if pad_count > 2 || (pad_count > 0 && !is_last) {
            return Err("invalid base64 padding".to_string());
        }
        let a = decode_val(chunk[0]).ok_or_else(|| "invalid base64 character".to_string())?;
        let b = decode_val(chunk[1]).ok_or_else(|| "invalid base64 character".to_string())?;
        let c = if pad_count >= 2 {
            0
        } else {
            decode_val(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?
        };
        let d = if pad_count >= 1 {
            0
        } else {
            decode_val(chunk[3]).ok_or_else(|| "invalid base64 character".to_string())?
        };
        if out.len() + 3 > MAX_SNAPSHOT_BYTES {
            return Err("decoded PNG exceeds 24 MiB limit".to_string());
        }
        out.push((a << 2) | (b >> 4));
        if pad_count < 2 {
            out.push((b << 4) | (c >> 2));
        }
        if pad_count < 1 {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

fn save_snapshot_png_into(
    dir: &std::path::Path,
    filename: &str,
    data_base64: &str,
) -> Result<std::path::PathBuf, String> {
    let bytes = decode_base64_strict(data_base64)?;
    if bytes.len() < PNG_MAGIC.len() || &bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err("snapshot data is not a valid PNG image".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("create snapshot dir: {e}"))?;
    let safe_name = sanitize_snapshot_filename(filename);
    let stem = safe_name.strip_suffix(".png").unwrap_or(&safe_name);
    let mut dst = dir.join(&safe_name);
    let mut suffix = 1u32;
    while dst.exists() && suffix < 1000 {
        dst = dir.join(format!("{stem}-{suffix}.png"));
        suffix += 1;
    }
    std::fs::write(&dst, &bytes).map_err(|e| format!("write snapshot file: {e}"))?;
    Ok(dst)
}

fn validate_external_https_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("URL must be non-empty and <= 2048 bytes".to_string());
    }
    if trimmed.chars().any(|c| {
        c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '\\')
    }) {
        return Err("URL contains forbidden characters".to_string());
    }
    let Some(prefix) = trimmed.get(..8) else {
        return Err("only https:// URLs are permitted".to_string());
    };
    if !prefix.eq_ignore_ascii_case("https://") {
        return Err("only https:// URLs are permitted".to_string());
    }
    let rest = &trimmed[8..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty()
        || authority.contains('@')
        || authority.starts_with('.')
        || authority.ends_with('.')
    {
        return Err("URL host is missing or invalid".to_string());
    }
    Ok(format!("https://{rest}"))
}

fn resolve_safe_inbox_file_path(
    inbox_dir: &std::path::Path,
    name: &str,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let clean = name.trim();
    if clean.is_empty()
        || clean == "."
        || clean == ".."
        || clean.contains(['/', '\\', ':', '\0'])
        || clean.chars().any(char::is_control)
    {
        return Err("invalid inbox filename".to_string());
    }
    let canon_dir =
        std::fs::canonicalize(inbox_dir).map_err(|e| format!("inbox dir unavailable: {e}"))?;
    let candidate = canon_dir.join(clean);
    let meta = std::fs::symlink_metadata(&candidate)
        .map_err(|e| format!("inbox file unavailable: {e}"))?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err("inbox item must be a regular non-symlink file".to_string());
    }
    let canon_file =
        std::fs::canonicalize(&candidate).map_err(|e| format!("resolve inbox file: {e}"))?;
    if canon_file.parent() != Some(canon_dir.as_path()) || !canon_file.starts_with(&canon_dir) {
        return Err("inbox path escapes inbox directory".to_string());
    }
    Ok((canon_dir, canon_file))
}

#[tauri::command]
async fn save_snapshot_png(
    app: AppHandle,
    window: tauri::WebviewWindow,
    filename: String,
    data_base64: String,
) -> Result<String, String> {
    if window.label() == trayui::TRAY_PANEL_LABEL {
        return Err("save_snapshot_png is not permitted from tray-panel".into());
    }
    let target_dir = app
        .path()
        .download_dir()
        .ok()
        .filter(|p| p.is_dir())
        .or_else(|| app.path().picture_dir().ok().map(|p| p.join("Tetherly")))
        .unwrap_or_else(|| token::daemon_data_dir().join("snapshots"));
    let saved = tokio::task::spawn_blocking(move || {
        save_snapshot_png_into(&target_dir, &filename, &data_base64)
    })
    .await
    .map_err(|e| format!("snapshot save task failed: {e}"))??;
    Ok(saved.to_string_lossy().into_owned())
}

#[tauri::command]
async fn open_external_url(window: tauri::WebviewWindow, url: String) -> Result<(), String> {
    if window.label() != trayui::MAIN_LABEL {
        return Err("open_external_url is only permitted from main window".into());
    }
    let safe_url = validate_external_https_url(&url)?;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::process::Command::new("rundll32.exe")
                .args(["url.dll,FileProtocolHandler", &safe_url])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("open URL failed: {e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(&safe_url)
                .spawn()
                .map_err(|e| format!("open URL failed: {e}"))?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open")
                .arg(&safe_url)
                .spawn()
                .map_err(|e| format!("open URL failed: {e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("open URL task failed: {e}"))?
}

#[tauri::command]
async fn reveal_inbox_file(
    window: tauri::WebviewWindow,
    daemon: State<'_, Daemon>,
    name: String,
) -> Result<(), String> {
    if window.label() != trayui::MAIN_LABEL {
        return Err("reveal_inbox_file is only permitted from main window".into());
    }
    let inbox_dir = match daemon.request("GET", "/api/v1/storage", None).await {
        Ok(r) if r.status == 200 => r.body["inbox_dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| token::daemon_data_dir().join("inbox")),
        _ => token::daemon_data_dir().join("inbox"),
    };
    let (canon_dir, canon_file) =
        tokio::task::spawn_blocking(move || resolve_safe_inbox_file_path(&inbox_dir, &name))
            .await
            .map_err(|e| format!("resolve inbox file task failed: {e}"))??;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        #[cfg(windows)]
        {
            let _ = &canon_dir;
            std::process::Command::new("explorer.exe")
                .arg(format!("/select,{}", canon_file.display()))
                .spawn()
                .map_err(|e| format!("reveal file failed: {e}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            let _ = &canon_dir;
            std::process::Command::new("open")
                .args(["-R"])
                .arg(&canon_file)
                .spawn()
                .map_err(|e| format!("reveal file failed: {e}"))?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let _ = &canon_file;
            std::process::Command::new("xdg-open")
                .arg(&canon_dir)
                .spawn()
                .map_err(|e| format!("reveal folder failed: {e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("reveal file task failed: {e}"))?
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

fn trigger_reconnect(
    daemon: &Daemon,
    events: &events::LinkStateCell,
    reconnect: &events::ReconnectSignal,
) -> events::LinkDetail {
    let _ = daemon.refresh_token();
    reconnect.trigger();
    events.detail()
}

#[tauri::command]
fn daemon_link_detail(
    events: State<'_, std::sync::Arc<events::LinkStateCell>>,
) -> events::LinkDetail {
    events.detail()
}

#[tauri::command]
fn reconnect_daemon(
    daemon: State<'_, Daemon>,
    events: State<'_, std::sync::Arc<events::LinkStateCell>>,
    reconnect: State<'_, std::sync::Arc<events::ReconnectSignal>>,
) -> events::LinkDetail {
    trigger_reconnect(&daemon, &events, &reconnect)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RestartOutcome {
    ok: bool,
    method: String,
    message: String,
}

#[cfg(any(windows, test))]
fn windows_daemon_candidates(
    current_exe: Option<&std::path::Path>,
    program_files: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("tetherly.exe");
            if sibling != exe {
                out.push(sibling);
            }
        }
    }
    if let Some(pf) = program_files {
        let installed = pf.join("Tetherly").join("tetherly.exe");
        if !out.contains(&installed) && current_exe != Some(installed.as_path()) {
            out.push(installed);
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn macos_daemon_candidates(current_exe: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            for name in ["Tetherly", "tetherly"] {
                let sibling = dir.join(name);
                if sibling != exe && !out.contains(&sibling) {
                    out.push(sibling);
                }
            }
        }
    }
    let app_bin = std::path::PathBuf::from("/Applications/Tetherly.app/Contents/MacOS/Tetherly");
    if current_exe != Some(app_bin.as_path()) && !out.contains(&app_bin) {
        out.push(app_bin);
    }
    out
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn linux_daemon_candidates(current_exe: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("tetherly");
            if sibling != exe {
                out.push(sibling);
            }
        }
    }
    out
}

fn spawn_detached_daemon(candidate: &std::path::Path, method: &str) -> RestartOutcome {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(candidate);
    cmd.arg("run")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    match cmd.spawn() {
        Ok(child) => RestartOutcome {
            ok: true,
            method: method.to_string(),
            message: format!("spawned {} run (pid {})", candidate.display(), child.id()),
        },
        Err(e) => RestartOutcome {
            ok: false,
            method: method.to_string(),
            message: format!("failed to spawn {}: {e}", candidate.display()),
        },
    }
}

#[cfg(any(windows, test))]
fn is_windows_schtasks_access_denied(stderr: &str, stdout: &str) -> bool {
    let combined = format!("{stderr}\n{stdout}").to_ascii_lowercase();
    combined.contains("access is denied")
        || combined.contains("requires elevation")
        || combined.contains("elevation")
        || stderr.contains("拒绝访问")
        || stdout.contains("拒绝访问")
        || stderr.contains("没有权限")
        || stdout.contains("没有权限")
}

#[cfg(any(windows, test))]
fn classify_windows_system_launcher_failure(
    task_name: &str,
    stderr: &str,
    stdout: &str,
    query_exists_or_denied: bool,
) -> Option<RestartOutcome> {
    if task_name != "TetherlySystemLauncher" {
        return None;
    }
    if is_windows_schtasks_access_denied(stderr, stdout) || query_exists_or_denied {
        return Some(RestartOutcome {
            ok: false,
            method: "schtasks:access_denied".to_string(),
            message: "检测到系统服务计划任务 TetherlySystemLauncher，当前普通权限无法直接重启（需要 UAC 管理员权限）。请以管理员身份通过「任务计划程序」/「服务」重启，或在桌面提示提权后重试；为避免端口与凭证冲突，已阻止拉起重复的用户态 Daemon。"
                .to_string(),
        });
    }
    None
}

fn restart_daemon_os_blocking() -> RestartOutcome {
    use std::process::Command;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        for task_name in ["TetherlySystemLauncher", "TetherlyDaemon"] {
            match Command::new("schtasks")
                .args(["/Run", "/TN", task_name])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            {
                Ok(out) if out.status.success() => {
                    return RestartOutcome {
                        ok: true,
                        method: format!("schtasks:{task_name}"),
                        message: format!("started scheduled task {task_name}"),
                    };
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    tracing::debug!(
                        task_name,
                        code = ?out.status.code(),
                        stderr,
                        "schtasks /Run did not succeed"
                    );
                    let query_exists_or_denied = if task_name == "TetherlySystemLauncher" {
                        match Command::new("schtasks")
                            .args(["/Query", "/TN", task_name])
                            .creation_flags(CREATE_NO_WINDOW)
                            .output()
                        {
                            Ok(q) => {
                                let q_err = String::from_utf8_lossy(&q.stderr);
                                let q_out = String::from_utf8_lossy(&q.stdout);
                                q.status.success()
                                    || is_windows_schtasks_access_denied(&q_err, &q_out)
                            }
                            Err(_) => false,
                        }
                    } else {
                        false
                    };
                    if let Some(outcome) = classify_windows_system_launcher_failure(
                        task_name,
                        &stderr,
                        &stdout,
                        query_exists_or_denied,
                    ) {
                        return outcome;
                    }
                }
                Err(e) => {
                    tracing::debug!(task_name, error = %e, "schtasks spawn failed");
                }
            }
        }

        let current_exe = std::env::current_exe().ok();
        let program_files = std::env::var_os("ProgramFiles").map(std::path::PathBuf::from);
        for candidate in windows_daemon_candidates(current_exe.as_deref(), program_files.as_deref())
        {
            if candidate.is_file() {
                return spawn_detached_daemon(&candidate, "spawn:tetherly.exe");
            }
        }

        RestartOutcome {
            ok: false,
            method: "none".to_string(),
            message: "scheduled tasks failed and no tetherly.exe binary was found".to_string(),
        }
    }

    #[cfg(target_os = "macos")]
    {
        let uid = match Command::new("id").arg("-u").output() {
            Ok(out) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
            Ok(out) => {
                return RestartOutcome {
                    ok: false,
                    method: "launchctl".to_string(),
                    message: format!("id -u exited with {:?}", out.status.code()),
                };
            }
            Err(e) => {
                return RestartOutcome {
                    ok: false,
                    method: "launchctl".to_string(),
                    message: format!("id -u failed: {e}"),
                };
            }
        };
        let domain = format!("gui/{uid}");
        let target = format!("{domain}/dev.tetherly.tetherly");
        if let Ok(out) = Command::new("launchctl")
            .args(["kickstart", "-k", &target])
            .output()
        {
            if out.status.success() {
                return RestartOutcome {
                    ok: true,
                    method: "launchctl:kickstart".to_string(),
                    message: format!("kickstarted {target}"),
                };
            }
        }
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            let plist = home.join("Library/LaunchAgents/dev.tetherly.tetherly.plist");
            if plist.is_file() {
                let _ = Command::new("launchctl")
                    .args(["bootstrap", &domain, &plist.to_string_lossy()])
                    .output();
                if let Ok(out) = Command::new("launchctl")
                    .args(["kickstart", "-k", &target])
                    .output()
                {
                    if out.status.success() {
                        return RestartOutcome {
                            ok: true,
                            method: "launchctl:bootstrap+kickstart".to_string(),
                            message: format!("bootstrapped and kickstarted {target}"),
                        };
                    }
                }
            }
        }
        let current_exe = std::env::current_exe().ok();
        for candidate in macos_daemon_candidates(current_exe.as_deref()) {
            if candidate.is_file() {
                return spawn_detached_daemon(&candidate, "spawn:Tetherly");
            }
        }
        RestartOutcome {
            ok: false,
            method: "none".to_string(),
            message: "launchctl kickstart/bootstrap failed and no daemon binary was found"
                .to_string(),
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(out) = Command::new("systemctl")
            .args(["--user", "restart", "tetherly"])
            .output()
        {
            if out.status.success() {
                return RestartOutcome {
                    ok: true,
                    method: "systemctl:user".to_string(),
                    message: "restarted systemd user service tetherly".to_string(),
                };
            }
        }
        let current_exe = std::env::current_exe().ok();
        for candidate in linux_daemon_candidates(current_exe.as_deref()) {
            if candidate.is_file() {
                return spawn_detached_daemon(&candidate, "spawn:tetherly");
            }
        }
        RestartOutcome {
            ok: false,
            method: "none".to_string(),
            message:
                "systemctl --user restart tetherly failed and no sibling tetherly binary was found"
                    .to_string(),
        }
    }
}

async fn restart_daemon_service_inner(
    daemon: &Daemon,
    events: &events::LinkStateCell,
    reconnect: &events::ReconnectSignal,
) -> serde_json::Value {
    let outcome = tokio::task::spawn_blocking(restart_daemon_os_blocking)
        .await
        .unwrap_or_else(|e| RestartOutcome {
            ok: false,
            method: "panic".to_string(),
            message: format!("restart task failed: {e}"),
        });
    if outcome.ok {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    let _ = trigger_reconnect(daemon, events, reconnect);
    serde_json::json!({
        "ok": outcome.ok,
        "method": outcome.method,
        "message": outcome.message,
    })
}

#[tauri::command]
async fn restart_daemon_service(
    window: tauri::WebviewWindow,
    daemon: State<'_, Daemon>,
    events: State<'_, std::sync::Arc<events::LinkStateCell>>,
    reconnect: State<'_, std::sync::Arc<events::ReconnectSignal>>,
) -> Result<serde_json::Value, String> {
    if !matches!(
        window.label(),
        trayui::MAIN_LABEL | trayui::TRAY_PANEL_LABEL
    ) {
        return Err("restart_daemon_service is only permitted from main or tray-panel".into());
    }
    Ok(restart_daemon_service_inner(&daemon, &events, &reconnect).await)
}

#[derive(Debug, Clone, serde::Deserialize)]
struct TrayPanelAction {
    action: String,
    #[serde(default)]
    route: Option<String>,
    #[serde(default)]
    peer: Option<String>,
    #[serde(default)]
    height: Option<f64>,
}

/// Scoped command replacing the unscoped global `tetherly://tray-action` event
/// listener. Strictly restricted to `"tray-panel"` via both Tauri capability
/// ACL (`capabilities/tray-only.json`) and runtime label verification.
#[tauri::command]
fn tray_panel_action(
    window: tauri::WebviewWindow,
    app: AppHandle,
    payload: TrayPanelAction,
) -> Result<(), String> {
    if window.label() != trayui::TRAY_PANEL_LABEL {
        return Err("tray_panel_action is only permitted from tray-panel".into());
    }
    match payload.action.as_str() {
        "open-main" => {
            let nav = payload.route.and_then(|route| {
                let trimmed = route.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trayui::PendingNav {
                        route: trimmed.to_string(),
                        peer: payload.peer.filter(|p| !p.trim().is_empty()),
                    })
                }
            });
            trayui::hide_tray_panel(&app);
            trayui::show_main_window(&app, nav);
        }
        "close" => trayui::hide_tray_panel(&app),
        "quit" => app.exit(0),
        "resize" => {
            if let Some(h) = payload.height.filter(|h| h.is_finite()) {
                trayui::resize_panel(&app, h);
            }
        }
        "toggled" | "error" => {}
        other => return Err(format!("unsupported tray action: {other}")),
    }
    Ok(())
}

fn handle_tray_menu_action(app: &AppHandle, action: trayui::TrayMenuAction) {
    match action {
        trayui::TrayMenuAction::ToggleShare => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let d = app.state::<Daemon>();
                let current = match d.request("GET", "/api/v1/settings", None).await {
                    Ok(r) if r.status == 200 => r.body,
                    Ok(r) => {
                        trayui::report_tray_action_failure(
                            &app,
                            "切换共享状态",
                            &format!("读取设置返回 HTTP {}", r.status),
                        );
                        return;
                    }
                    Err(e) => {
                        trayui::report_tray_action_failure(&app, "切换共享状态", &e.to_string());
                        return;
                    }
                };
                let on = current["general"]["advertise"].as_bool().unwrap_or(true);
                let patch = serde_json::json!({"advertise": !on});
                match d.request("PATCH", "/api/v1/settings", Some(&patch)).await {
                    Ok(r) if r.status < 300 => {
                        tracing::info!("tray toggle: advertise -> {}", !on);
                    }
                    Ok(r) => {
                        trayui::report_tray_action_failure(
                            &app,
                            "切换共享状态",
                            &format!("更新设置返回 HTTP {}", r.status),
                        );
                    }
                    Err(e) => {
                        trayui::report_tray_action_failure(&app, "切换共享状态", &e.to_string());
                    }
                }
            });
        }
        trayui::TrayMenuAction::LockInput => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let d = app.state::<Daemon>();
                match d
                    .request(
                        "POST",
                        "/api/v1/input/lock",
                        Some(&serde_json::json!({ "toggle": true })),
                    )
                    .await
                {
                    Ok(r) if r.status < 300 => tracing::info!("tray lock-input toggled"),
                    Ok(r) => trayui::report_tray_action_failure(
                        &app,
                        "切换键鼠锁定",
                        &format!("HTTP {}", r.status),
                    ),
                    Err(e) => {
                        trayui::report_tray_action_failure(&app, "切换键鼠锁定", &e.to_string());
                    }
                }
            });
        }
        trayui::TrayMenuAction::ReclaimInput => {
            let app = app.clone();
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
                    Ok(r) => trayui::report_tray_action_failure(
                        &app,
                        "收回键鼠",
                        &format!("HTTP {}", r.status),
                    ),
                    Err(e) => {
                        trayui::report_tray_action_failure(&app, "收回键鼠", &e.to_string());
                    }
                }
            });
        }
        trayui::TrayMenuAction::SyncClip => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let d = app.state::<Daemon>();
                match d
                    .request("POST", "/api/v1/clip/sync", Some(&serde_json::json!({})))
                    .await
                {
                    Ok(r) if r.status < 300 => {
                        tracing::info!("tray sync clip: synced clipboard");
                        let _ = app.emit_to(trayui::MAIN_LABEL, trayui::SYNC_CLIP_REQUEST, ());
                    }
                    Ok(r) => trayui::report_tray_action_failure(
                        &app,
                        "同步剪贴板",
                        &format!("HTTP {}", r.status),
                    ),
                    Err(e) => {
                        trayui::report_tray_action_failure(&app, "同步剪贴板", &e.to_string());
                    }
                }
            });
        }
        trayui::TrayMenuAction::ReconnectDaemon => {
            let d = app.state::<Daemon>();
            let ev = app.state::<std::sync::Arc<events::LinkStateCell>>();
            let n = app.state::<std::sync::Arc<events::ReconnectSignal>>();
            let detail = trigger_reconnect(&d, &ev, &n);
            tracing::info!(state = %detail.state, "tray menu: reconnect daemon triggered");
        }
        trayui::TrayMenuAction::RestartDaemon => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let d = app.state::<Daemon>();
                let ev = app.state::<std::sync::Arc<events::LinkStateCell>>();
                let n = app.state::<std::sync::Arc<events::ReconnectSignal>>();
                let res = restart_daemon_service_inner(&d, &ev, &n).await;
                if res["ok"].as_bool() == Some(true) {
                    tracing::info!(
                        method = res["method"].as_str().unwrap_or_default(),
                        "tray menu: daemon service restarted"
                    );
                } else {
                    let detail = res["message"].as_str().unwrap_or("重启失败");
                    trayui::report_tray_action_failure(&app, "重启后台服务", detail);
                }
            });
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct LocalLogsPayload {
    pub shell_log: Vec<String>,
    pub daemon_log: Vec<String>,
    pub last_crash: Option<serde_json::Value>,
}

const DEFAULT_LOCAL_LOG_LINES: usize = 120;
const MAX_LOCAL_LOG_LINES: usize = 500;
const TAIL_READ_CAP_BYTES: u64 = 512 * 1024;
const CRASH_READ_CAP_BYTES: u64 = 256 * 1024;
const WHITELISTED_SHELL_LOG: &str = "shell.log";
const WHITELISTED_DAEMON_LOG: &str = "tetherly.log";
const WHITELISTED_CRASH_JSON: &str = "last_crash.json";

fn read_whitelisted_tail_lines(
    path: &std::path::Path,
    expected_name: &str,
    max_lines: usize,
) -> Vec<String> {
    use std::io::{Read, Seek, SeekFrom};

    if max_lines == 0
        || !matches!(
            expected_name,
            WHITELISTED_SHELL_LOG | WHITELISTED_DAEMON_LOG
        )
        || path.file_name().and_then(|n| n.to_str()) != Some(expected_name)
    {
        return Vec::new();
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let truncated_head = len > TAIL_READ_CAP_BYTES;
    if truncated_head
        && file
            .seek(SeekFrom::End(-(TAIL_READ_CAP_BYTES as i64)))
            .is_err()
    {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let slice = if truncated_head {
        match text.find('\n') {
            Some(idx) => &text[idx + 1..],
            None => "",
        }
    } else {
        text.as_ref()
    };
    let mut lines: Vec<String> = slice.lines().map(ToString::to_string).collect();
    if lines.len() > max_lines {
        let drop_n = lines.len() - max_lines;
        lines.drain(0..drop_n);
    }
    lines
}

fn read_whitelisted_crash_json(data_dir: &std::path::Path) -> Option<serde_json::Value> {
    let path = data_dir.join(WHITELISTED_CRASH_JSON);
    if path.file_name().and_then(|n| n.to_str()) != Some(WHITELISTED_CRASH_JSON) {
        return None;
    }
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > CRASH_READ_CAP_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn read_local_logs_from(
    shell_log_path: Option<&std::path::Path>,
    data_dir: &std::path::Path,
    max_lines: Option<usize>,
) -> LocalLogsPayload {
    let limit = max_lines
        .unwrap_or(DEFAULT_LOCAL_LOG_LINES)
        .min(MAX_LOCAL_LOG_LINES);
    let shell_log = shell_log_path
        .map(|p| read_whitelisted_tail_lines(p, WHITELISTED_SHELL_LOG, limit))
        .unwrap_or_default();
    let daemon_log = read_whitelisted_tail_lines(
        &data_dir.join(WHITELISTED_DAEMON_LOG),
        WHITELISTED_DAEMON_LOG,
        limit,
    );
    let last_crash = read_whitelisted_crash_json(data_dir);
    LocalLogsPayload {
        shell_log,
        daemon_log,
        last_crash,
    }
}

#[tauri::command]
async fn read_local_logs(max_lines: Option<usize>) -> Result<LocalLogsPayload, String> {
    tokio::task::spawn_blocking(move || {
        let shell_path = shelllog::default_log_path();
        let data_dir = token::daemon_data_dir();
        Ok(read_local_logs_from(
            shell_path.as_deref(),
            &data_dir,
            max_lines,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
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
fn take_pending_nav() -> Option<String> {
    trayui::take_pending_nav()
}

#[tauri::command]
fn get_fullscreen(app: AppHandle) -> bool {
    app.get_webview_window(trayui::MAIN_LABEL)
        .and_then(|w| w.is_fullscreen().ok())
        .unwrap_or(false)
}

#[tauri::command]
fn set_fullscreen(app: AppHandle, fullscreen: bool) -> Result<(), String> {
    if let Some(w) = app.get_webview_window(trayui::MAIN_LABEL) {
        w.set_fullscreen(fullscreen).map_err(|e| e.to_string())?;
        MAIN_FULLSCREEN.store(fullscreen, std::sync::atomic::Ordering::SeqCst);
        let _ = app.emit_to(trayui::MAIN_LABEL, FULLSCREEN_CHANNEL, fullscreen);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteMirrorLaunch {
    session_id: String,
    peer_id: String,
    peer_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

fn parse_remote_mirror_launch(ty: &str, data: &serde_json::Value) -> Option<RemoteMirrorLaunch> {
    if ty != "diagnostic" {
        return None;
    }
    if data.get("kind").and_then(|v| v.as_str()) != Some("remote_mirror_requested") {
        return None;
    }
    let payload = data.get("payload")?.as_object()?;
    let peer_id = payload
        .get("peer_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let session_id = payload
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let peer_name = payload
        .get("peer_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let width = payload
        .get("screen_width")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0);
    let height = payload
        .get("screen_height")
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0);
    Some(RemoteMirrorLaunch {
        session_id,
        peer_id,
        peer_name,
        width,
        height,
    })
}

fn remember_mirror_launch(
    seen: &std::sync::Mutex<std::collections::VecDeque<String>>,
    session_id: &str,
) -> bool {
    if session_id.is_empty() {
        return true;
    }
    let Ok(mut guard) = seen.lock() else {
        return true;
    };
    if guard.iter().any(|s| s == session_id) {
        return false;
    }
    if guard.len() >= 64 {
        guard.pop_front();
    }
    guard.push_back(session_id.to_string());
    true
}

fn clear_mirror_sessions(seen: &std::sync::Mutex<std::collections::VecDeque<String>>) {
    if let Ok(mut guard) = seen.lock() {
        guard.clear();
    }
}

fn forget_mirror_sessions_on_idle(
    seen: &std::sync::Mutex<std::collections::VecDeque<String>>,
    ty: &str,
    data: &serde_json::Value,
) {
    if ty == "snapshot" {
        clear_mirror_sessions(seen);
        return;
    }
    if ty != "diagnostic" {
        return;
    }
    let kind = data.get("kind").and_then(|v| v.as_str());
    let payload = data.get("payload").unwrap_or(data).as_object();
    match kind {
        Some("airplay_status") => {
            if payload
                .and_then(|p| p.get("running"))
                .and_then(|v| v.as_bool())
                == Some(false)
            {
                clear_mirror_sessions(seen);
            }
        }
        Some("screen_state_changed") => {
            if payload
                .and_then(|p| p.get("state"))
                .and_then(|v| v.as_str())
                == Some("idle")
            {
                clear_mirror_sessions(seen);
            }
        }
        Some("remote_session") => {
            let Some(payload) = payload else {
                return;
            };
            let is_idle = payload.get("active").and_then(|v| v.as_bool()) == Some(false)
                || matches!(payload.get("phase").and_then(|v| v.as_str()), Some("idle"))
                || matches!(payload.get("state").and_then(|v| v.as_str()), Some("idle"));
            if !is_idle {
                return;
            }
            let sid = payload
                .get("session_id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let is_airplay = payload.get("peer_id").and_then(|v| v.as_str()) == Some("airplay");
            if let Ok(mut guard) = seen.lock() {
                guard.retain(|s| {
                    if sid.is_some_and(|id| s == id) {
                        return false;
                    }
                    if is_airplay && s.starts_with("rs_airplay") {
                        return false;
                    }
                    true
                });
            }
        }
        _ => {}
    }
}

fn arg_is_deep_link(arg: &str) -> bool {
    const SCHEME: &str = "tetherly://";
    let trimmed = arg.trim();
    trimmed.len() >= SCHEME.len() && trimmed[..SCHEME.len()].eq_ignore_ascii_case(SCHEME)
}

fn normalize_deep_link_route(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.eq_ignore_ascii_case("overview") {
        Some("overview")
    } else if trimmed.eq_ignore_ascii_case("devices") {
        Some("devices")
    } else if trimmed.eq_ignore_ascii_case("remote") {
        Some("remote")
    } else if trimmed.eq_ignore_ascii_case("layout") {
        Some("layout")
    } else if trimmed.eq_ignore_ascii_case("transfers") {
        Some("transfers")
    } else if trimmed.eq_ignore_ascii_case("inbox") {
        Some("inbox")
    } else if trimmed.eq_ignore_ascii_case("activity") {
        Some("activity")
    } else if trimmed.eq_ignore_ascii_case("settings") {
        Some("settings")
    } else if trimmed.eq_ignore_ascii_case("pair") {
        Some("pair")
    } else if trimmed.eq_ignore_ascii_case("dial") || trimmed.eq_ignore_ascii_case("pair-dial") {
        Some("pair-dial")
    } else {
        None
    }
}

fn nav_for_deep_link_url(url: &str) -> Option<trayui::PendingNav> {
    let trimmed = url.trim();
    const SCHEME: &str = "tetherly://";
    if trimmed.len() < SCHEME.len() || !trimmed[..SCHEME.len()].eq_ignore_ascii_case(SCHEME) {
        return None;
    }
    let after_scheme = &trimmed[SCHEME.len()..];
    let without_frag = after_scheme.split('#').next().unwrap_or("");
    let (raw_path, raw_query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    };
    let segments: Vec<&str> = raw_path
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let head = *segments.first()?;
    let second = segments.get(1).copied().filter(|s| !s.is_empty());

    let mut route_param: Option<String> = None;
    let mut peer_param: Option<String> = None;
    let mut kept: Vec<String> = Vec::new();
    if let Some(q) = raw_query {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            if key.eq_ignore_ascii_case("route") {
                route_param = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("peer") {
                peer_param = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("addrs")
                || key.eq_ignore_ascii_case("port")
                || key.eq_ignore_ascii_case("pin")
                || key.eq_ignore_ascii_case("name")
                || key.eq_ignore_ascii_case("relay")
                || key.eq_ignore_ascii_case("device_id")
            {
                kept.push(format!("{}={val}", key.to_ascii_lowercase()));
            }
        }
    }

    let (base_route, peer) = if head.eq_ignore_ascii_case("pair") {
        ("pair", None)
    } else if head.eq_ignore_ascii_case("dial") {
        ("pair-dial", None)
    } else if head.eq_ignore_ascii_case("remote") {
        (
            "remote",
            peer_param.or_else(|| second.map(ToString::to_string)),
        )
    } else if head.eq_ignore_ascii_case("navigate") {
        let target = route_param.as_deref().or(second)?;
        let route = normalize_deep_link_route(target)?;
        (route, peer_param)
    } else if head.eq_ignore_ascii_case("open") {
        if let Some(target) = route_param.as_deref().or(second) {
            let route = normalize_deep_link_route(target)?;
            (route, peer_param)
        } else {
            ("overview", peer_param)
        }
    } else {
        return None;
    };

    let route = if (base_route == "pair" || base_route == "pair-dial") && !kept.is_empty() {
        format!("{base_route}?{}", kept.join("&"))
    } else {
        base_route.to_string()
    };
    Some(trayui::PendingNav { route, peer })
}

async fn stop_mirror_session_on_os_close(app: &AppHandle, mirror_peer: &str) {
    let daemon = app.state::<Daemon>();
    let should_stop = match daemon.request("GET", "/api/v1/remote/session", None).await {
        Ok(reply) if (200..300).contains(&reply.status) => {
            mirrorwin::should_stop_session_for_mirror_close(mirror_peer, &reply.body)
        }
        _ => false,
    };
    if !should_stop {
        return;
    }
    let body = serde_json::json!({ "reason": "mirror window closed" });
    if let Err(err) = daemon
        .request("POST", "/api/v1/remote/session/stop", Some(&body))
        .await
    {
        tracing::warn!("stop mirror session on OS close failed: {err}");
    }
}

fn show_notice_if_enabled(app: &AppHandle, notice: tray::Notice) {
    let cached = app.state::<BannerSwitchCache>().get();
    match cached {
        BANNER_OFF => {}
        BANNER_ON => spawn_banner_notification(app.clone(), notice),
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
                    spawn_banner_notification(notify_app, notice);
                }
            });
        }
    }
}

fn schedule_offer_notice_check(
    app: &AppHandle,
    notice_seen: &std::sync::Arc<std::sync::Mutex<tray::NoticeSeen>>,
    in_flight: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    queued: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    if in_flight.swap(true, Ordering::SeqCst) {
        queued.store(true, Ordering::SeqCst);
        return;
    }
    let offer_app = app.clone();
    let seen = notice_seen.clone();
    let flag = in_flight.clone();
    let req_queued = queued.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            req_queued.store(false, Ordering::SeqCst);
            let d = offer_app.state::<Daemon>();
            if let Ok(r) = d.request("GET", "/api/v1/offers", None).await {
                if r.status == 200 {
                    let offer_notice = seen
                        .lock()
                        .ok()
                        .and_then(|mut s| tray::offer_notice_for(&r.body, &mut s));
                    if let Some(n) = offer_notice {
                        show_notice_if_enabled(&offer_app, n);
                    }
                }
            }
            if !req_queued.load(Ordering::SeqCst) {
                flag.store(false, Ordering::SeqCst);
                if !req_queued.swap(false, Ordering::SeqCst) || flag.swap(true, Ordering::SeqCst) {
                    break;
                }
            }
        }
    });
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
            let has_deep_link = args.iter().any(|a| arg_is_deep_link(a));
            if !has_deep_link
                && !args
                    .iter()
                    .any(|a| a == "--minimized" || a == "--autostart")
            {
                trayui::show_main_window(app, None);
            }
        }))
        // Closing "main" or "tray-panel" hides cleanly while keeping WebViews warm.
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Resized(_) if window.label() == trayui::MAIN_LABEL => {
                if let Ok(fs) = window.is_fullscreen() {
                    if sync_fullscreen_flag(&MAIN_FULLSCREEN, fs) {
                        let _ =
                            window
                                .app_handle()
                                .emit_to(trayui::MAIN_LABEL, FULLSCREEN_CHANNEL, fs);
                    }
                }
                if let Ok(minimized) = window.is_minimized() {
                    if trayui::sync_main_minimized(minimized) {
                        let window_shown = window.is_visible().unwrap_or(true);
                        let effective_visible = !minimized && window_shown;
                        let app = window.app_handle();
                        trayui::set_window_visible_cached(
                            app,
                            trayui::MAIN_LABEL,
                            effective_visible,
                        );
                        #[cfg(windows)]
                        if let Some(wv) = app.get_webview_window(trayui::MAIN_LABEL) {
                            traywin::set_webview2_state(&wv, effective_visible);
                        }
                        if effective_visible {
                            if let Some(snap) = events::latest_snapshot_event() {
                                let _ =
                                    app.emit_to(trayui::MAIN_LABEL, events::EVENT_CHANNEL, snap);
                            }
                        }
                    }
                }
            }
            tauri::WindowEvent::Focused(true) if window.label() == trayui::MAIN_LABEL => {
                if !window.is_minimized().unwrap_or(false) && window.is_visible().unwrap_or(true) {
                    let unminimized = trayui::sync_main_minimized(false);
                    let became_visible = !trayui::is_main_window_visible();
                    if unminimized || became_visible {
                        let app = window.app_handle();
                        trayui::set_window_visible_cached(app, trayui::MAIN_LABEL, true);
                        #[cfg(windows)]
                        if let Some(wv) = app.get_webview_window(trayui::MAIN_LABEL) {
                            traywin::set_webview2_state(&wv, true);
                        }
                        if let Some(snap) = events::latest_snapshot_event() {
                            let _ = app.emit_to(trayui::MAIN_LABEL, events::EVENT_CHANNEL, snap);
                        }
                    }
                }
            }
            tauri::WindowEvent::CloseRequested { api, .. }
                if trayui::hide_instead_of_close(window.label()) =>
            {
                api.prevent_close();
                if window.label() == trayui::TRAY_PANEL_LABEL {
                    trayui::hide_tray_panel(window.app_handle());
                } else {
                    let app = window.app_handle();
                    let was_fs = window.is_fullscreen().unwrap_or(false);
                    if was_fs {
                        let _ = window.set_fullscreen(false);
                    }
                    if was_fs || sync_fullscreen_flag(&MAIN_FULLSCREEN, false) {
                        MAIN_FULLSCREEN.store(false, std::sync::atomic::Ordering::SeqCst);
                        let _ = app.emit_to(trayui::MAIN_LABEL, FULLSCREEN_CHANNEL, false);
                    }
                    trayui::sync_main_minimized(false);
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
            tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. })
                if window.label() != trayui::TRAY_PANEL_LABEL =>
            {
                let allowlist = window.app_handle().state::<SendFileAllowlist>();
                allowlist.authorize_paths(paths);
            }
            tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                if window.label() == mirrorwin::MIRROR_LABEL =>
            {
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    mirrorwin::reset_mirror_loaded();
                }
                if let Some(mirror_peer) = mirrorwin::take_unstopped_mirror_peer() {
                    let app = window.app_handle().clone();
                    tauri::async_runtime::spawn(async move {
                        stop_mirror_session_on_os_close(&app, &mirror_peer).await;
                    });
                }
            }
            _ => {}
        })
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::Builder::new().build())
        .plugin(tauri_plugin_deep_link::init())
        .manage(daemon)
        .manage(std::sync::Arc::new(events::LinkStateCell::default()))
        .manage(std::sync::Arc::new(events::ReconnectSignal::new()))
        .manage(trayowner::Claimed(std::sync::atomic::AtomicBool::new(
            false,
        )))
        .manage(BannerSwitchCache::new())
        .manage(SendFileAllowlist::default())
        .invoke_handler(tauri::generate_handler![
            api,
            link_state,
            daemon_link_detail,
            reconnect_daemon,
            restart_daemon_service,
            read_local_logs,
            screen_frame,
            screen_h264,
            daemon_info,
            autostart_status,
            set_autostart,
            get_fullscreen,
            set_fullscreen,
            take_pending_nav,
            stage_send_files,
            unstage_send_files,
            pick_send_files,
            tray_panel_action,
            save_snapshot_png,
            open_external_url,
            reveal_inbox_file,
            get_shell_prefs,
            set_shell_prefs,
            mirrorwin::open_phone_mirror,
            mirrorwin::take_pending_mirror_peer,
            mirrorwin::resize_phone_mirror,
            mirrorwin::set_phone_mirror_always_on_top,
            mirrorwin::close_phone_mirror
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

            #[cfg(target_os = "macos")]
            {
                if start_minimized {
                    traymac::record_initial_policy(true);
                    app.set_activation_policy(tauri::ActivationPolicy::Accessory);
                } else {
                    traymac::record_initial_policy(false);
                    app.set_activation_policy(tauri::ActivationPolicy::Regular);
                }
            }
            let port = handle.state::<Daemon>().port;
            let notice_seen = std::sync::Arc::new(std::sync::Mutex::new(tray::NoticeSeen::new()));
            let offer_fetch_in_flight =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let offer_fetch_queued = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));

            let tray = TrayUi::build(&handle, handle_tray_menu_action)
                .map_err(|e| format!("tray init: {e}"))?;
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
            let reconnect_signal = handle
                .state::<std::sync::Arc<events::ReconnectSignal>>()
                .inner()
                .clone();
            let sse_app = handle.clone();
            let seen_mirror_sessions = std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::<String>::new(),
            ));
            let seen_mirror_sessions_link = seen_mirror_sessions.clone();
            tauri::async_runtime::spawn(events::run(
                sse_app.clone(),
                port,
                {
                    let tok_app = sse_app.clone();
                    move || tok_app.state::<Daemon>().refresh_token()
                },
                cell,
                reconnect_signal,
                move |app, link| {
                    let up = matches!(link, events::LinkState::Live | events::LinkState::Resyncing);
                    if matches!(link, events::LinkState::Offline) {
                        dragbadge::apply(app, dragbadge::Carry::Inactive);
                        clear_mirror_sessions(&seen_mirror_sessions_link);
                    }
                    let reason = app
                        .state::<std::sync::Arc<events::LinkStateCell>>()
                        .detail()
                        .reason;
                    if let Some(ui) = app.try_state::<TrayUi<tauri::Wry>>() {
                        ui.on_link_detail(up, reason);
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
                    if let Some(launch) = parse_remote_mirror_launch(&frame.ty, &frame.data) {
                        if remember_mirror_launch(&seen_mirror_sessions, &launch.session_id) {
                            let mirror_app = app.clone();
                            tauri::async_runtime::spawn(async move {
                                if let Err(e) = mirrorwin::open_phone_mirror(
                                    mirror_app,
                                    launch.peer_id,
                                    launch.peer_name,
                                    launch.width,
                                    launch.height,
                                    Some(true),
                                )
                                .await
                                {
                                    tracing::warn!(error = %e, "auto-open phone mirror failed");
                                }
                            });
                        }
                    } else {
                        forget_mirror_sessions_on_idle(
                            &seen_mirror_sessions,
                            &frame.ty,
                            &frame.data,
                        );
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
                        show_notice_if_enabled(app, notice);
                    }
                    let offers_invalidated = frame.ty == "invalidated"
                        && frame.data.get("topic").and_then(|v| v.as_str()) == Some("transfers");
                    if frame.ty == "transfers.changed" || offers_invalidated {
                        schedule_offer_notice_check(
                            app,
                            &notice_seen,
                            &offer_fetch_in_flight,
                            &offer_fetch_queued,
                        );
                    }
                    true
                },
            ));

            // 深链接 (§6.3): tetherly://open opens the main window; tetherly://pair opens pairing modal.
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                let dl = handle.clone();
                handle.deep_link().on_open_url(move |event| {
                    let nav = event
                        .urls()
                        .iter()
                        .find_map(|u| nav_for_deep_link_url(u.as_str()));
                    trayui::show_main_window(&dl, nav);
                });
                if let Ok(Some(urls)) = handle.deep_link().get_current() {
                    if !urls.is_empty() {
                        let nav = urls.iter().find_map(|u| nav_for_deep_link_url(u.as_str()));
                        trayui::show_main_window(&handle, nav);
                    }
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
            .with_writer(shelllog::NonBlockingLogWriter::new(file))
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
        std::fs::create_dir_all(&stage_dir).expect("create stage_dir");

        assert!(stage_send_files_into(&stage_dir, &[]).await.is_err());

        let too_many: Vec<String> = (0..65).map(|i| format!("f{i}.txt")).collect();
        assert!(stage_send_files_into(&stage_dir, &too_many).await.is_err());

        // Empty directory must fail rather than silently returning an empty list.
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

        // Populated nested directory expands recursively while preserving regular files.
        let nested_dir = src_dir.join("sub").join("deep");
        std::fs::create_dir_all(&nested_dir).expect("create nested_dir");
        std::fs::write(nested_dir.join("nested.bin"), b"12345").expect("write nested.bin");
        let dir_staged =
            stage_send_files_into(&stage_dir, &[src_dir.to_string_lossy().into_owned()])
                .await
                .expect("stage populated directory recursively");
        assert_eq!(dir_staged.len(), 2);
        let dir_names: std::collections::BTreeSet<_> =
            dir_staged.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            dir_names,
            ["hello world.txt", "nested.bin"].into_iter().collect()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn send_file_allowlist_authorizes_drop_and_rejects_unlisted_or_expired() {
        let root = std::env::temp_dir().join(format!(
            "tetherly-shell-allowlist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let src_dir = root.join("src");
        let stage_dir = root.join("stage");
        std::fs::create_dir_all(&src_dir).expect("create src_dir");
        std::fs::create_dir_all(&stage_dir).expect("create stage_dir");
        let f1 = src_dir.join("allowed.txt");
        let f2 = src_dir.join("secret.txt");
        std::fs::write(&f1, b"ok").expect("write allowed");
        std::fs::write(&f2, b"no").expect("write secret");

        let allowlist = SendFileAllowlist::default();
        let raw_f1 = f1.to_string_lossy().into_owned();
        let raw_f2 = f2.to_string_lossy().into_owned();

        // Unlisted path must fail before copying.
        assert!(stage_send_files_with_allowlist_into(
            &stage_dir,
            &allowlist,
            std::slice::from_ref(&raw_f2)
        )
        .await
        .is_err());

        // Authorized path succeeds.
        assert_eq!(allowlist.authorize_paths(&[&f1]), 1);
        let staged = stage_send_files_with_allowlist_into(
            &stage_dir,
            &allowlist,
            std::slice::from_ref(&raw_f1),
        )
        .await
        .expect("authorized file must stage");
        assert_eq!(staged.len(), 1);
        assert!(
            stage_send_files_with_allowlist_into(&stage_dir, &allowlist, &[raw_f2])
                .await
                .is_err()
        );

        // Expired entry is rejected.
        let exp_allowlist = SendFileAllowlist::default();
        let now = std::time::Instant::now();
        exp_allowlist.authorize_paths_at(&[&src_dir], now, std::time::Duration::from_secs(10));
        assert!(exp_allowlist
            .verify_authorized_at(
                std::slice::from_ref(&raw_f1),
                now + std::time::Duration::from_secs(5)
            )
            .is_ok());
        assert!(exp_allowlist
            .verify_authorized_at(&[raw_f1], now + std::time::Duration::from_secs(11))
            .is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn stage_send_files_into_removes_partial_files_on_error() {
        let root = std::env::temp_dir().join(format!(
            "tetherly-shell-stage-cleanup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let src_dir = root.join("src");
        let stage_dir = root.join("stage");
        std::fs::create_dir_all(&src_dir).expect("create src_dir");
        std::fs::create_dir_all(&stage_dir).expect("create stage_dir");

        let ok_file = src_dir.join("first.txt");
        std::fs::write(&ok_file, b"first-payload").expect("write ok_file");
        let missing = src_dir.join("does-not-exist.txt");

        let err = stage_send_files_into(
            &stage_dir,
            &[
                ok_file.to_string_lossy().into_owned(),
                missing.to_string_lossy().into_owned(),
            ],
        )
        .await
        .expect_err("staging with second missing file must fail");
        assert!(err.contains("stat "));
        let leftover: Vec<_> = std::fs::read_dir(&stage_dir)
            .expect("read stage_dir")
            .collect();
        assert!(
            leftover.is_empty(),
            "failed staging must clean up all partial files, found {leftover:?}"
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

    #[test]
    fn read_local_logs_from_reads_tail_and_enforces_whitelist() {
        let root = std::env::temp_dir().join(format!(
            "tetherly-local-logs-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let logs_dir = root.join("logs");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&logs_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let shell_log = logs_dir.join("shell.log");
        let shell_lines: String = (1..=10).map(|i| format!("shell line {i}\r\n")).collect();
        std::fs::write(&shell_log, shell_lines).unwrap();

        let daemon_log = data_dir.join("tetherly.log");
        let daemon_lines: String = (1..=8).map(|i| format!("daemon line {i}\n")).collect();
        std::fs::write(&daemon_log, daemon_lines).unwrap();

        std::fs::write(data_dir.join("api.token"), "super-secret-token\n").unwrap();
        std::fs::write(
            data_dir.join("last_crash.json"),
            r#"{"panic":"boom","ts":12345}"#,
        )
        .unwrap();

        let payload = read_local_logs_from(Some(&shell_log), &data_dir, Some(3));
        assert_eq!(
            payload.shell_log,
            vec!["shell line 8", "shell line 9", "shell line 10"]
        );
        assert_eq!(
            payload.daemon_log,
            vec!["daemon line 6", "daemon line 7", "daemon line 8"]
        );
        assert_eq!(
            payload.last_crash,
            Some(serde_json::json!({"panic": "boom", "ts": 12345}))
        );

        // Non-whitelisted shell log path (e.g. api.token) is strictly rejected.
        let blocked = read_local_logs_from(Some(&data_dir.join("api.token")), &data_dir, Some(10));
        assert!(blocked.shell_log.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn daemon_candidate_paths_exclude_current_exe() {
        #[cfg(windows)]
        let win_pf = std::path::PathBuf::from(r"C:\Program Files");
        #[cfg(not(windows))]
        let win_pf = std::path::PathBuf::from("/Program Files");
        let win_dir = win_pf.join("Tetherly");
        let win_exe = win_dir.join("tetherly-shell.exe");
        let self_win = win_dir.join("tetherly.exe");
        let win_cands = windows_daemon_candidates(Some(&win_exe), Some(&win_pf));
        assert_eq!(win_cands, vec![self_win.clone()]);
        assert!(windows_daemon_candidates(Some(&self_win), Some(&win_pf)).is_empty());

        let mac_exe =
            std::path::Path::new("/Applications/Tetherly.app/Contents/MacOS/tetherly-shell");
        let mac_cands = macos_daemon_candidates(Some(mac_exe));
        assert_eq!(
            mac_cands[0],
            std::path::PathBuf::from("/Applications/Tetherly.app/Contents/MacOS/Tetherly")
        );

        let lin_exe = std::path::Path::new("/usr/bin/tetherly-shell");
        assert_eq!(
            linux_daemon_candidates(Some(lin_exe)),
            vec![std::path::PathBuf::from("/usr/bin/tetherly")]
        );
    }

    #[test]
    fn parses_remote_mirror_requested_diagnostic_and_dedups_sessions() {
        let diag = serde_json::json!({
            "kind": "remote_mirror_requested",
            "payload": {
                "kind": "remote_mirror_requested",
                "session_id": "rs_airplay_7",
                "peer_id": "airplay",
                "peer_name": "Living Room iPhone",
                "peer_platform": "ios",
                "allow_control": false,
                "screen_width": 1170,
                "screen_height": 2532,
                "timestamp_ms": 42
            }
        });
        let parsed = parse_remote_mirror_launch("diagnostic", &diag).expect("parsed launch");
        assert_eq!(
            parsed,
            RemoteMirrorLaunch {
                session_id: "rs_airplay_7".into(),
                peer_id: "airplay".into(),
                peer_name: Some("Living Room iPhone".into()),
                width: Some(1170),
                height: Some(2532),
            }
        );
        assert!(parse_remote_mirror_launch("system.changed", &diag).is_none());

        let seen = std::sync::Mutex::new(std::collections::VecDeque::new());
        assert!(remember_mirror_launch(&seen, "rs_airplay_7"));
        assert!(!remember_mirror_launch(&seen, "rs_airplay_7"));

        let idle = serde_json::json!({
            "kind": "remote_session",
            "payload": {
                "active": false,
                "peer_id": "airplay",
                "session_id": "rs_airplay_7"
            }
        });
        forget_mirror_sessions_on_idle(&seen, "diagnostic", &idle);
        assert!(remember_mirror_launch(&seen, "rs_airplay_7"));

        // snapshot clears all seen mirror sessions
        assert!(!remember_mirror_launch(&seen, "rs_airplay_7"));
        forget_mirror_sessions_on_idle(&seen, "snapshot", &serde_json::json!({}));
        assert!(remember_mirror_launch(&seen, "rs_airplay_7"));

        // airplay_status(running: false) clears seen mirror sessions
        assert!(!remember_mirror_launch(&seen, "rs_airplay_7"));
        forget_mirror_sessions_on_idle(
            &seen,
            "diagnostic",
            &serde_json::json!({"kind": "airplay_status", "payload": {"running": false}}),
        );
        assert!(remember_mirror_launch(&seen, "rs_airplay_7"));

        // screen_state_changed(state: "idle") clears seen mirror sessions
        assert!(!remember_mirror_launch(&seen, "rs_airplay_7"));
        forget_mirror_sessions_on_idle(
            &seen,
            "diagnostic",
            &serde_json::json!({"kind": "screen_state_changed", "payload": {"state": "idle"}}),
        );
        assert!(remember_mirror_launch(&seen, "rs_airplay_7"));

        // Offline link state helper clears seen mirror sessions
        assert!(!remember_mirror_launch(&seen, "rs_airplay_7"));
        clear_mirror_sessions(&seen);
        assert!(remember_mirror_launch(&seen, "rs_airplay_7"));
    }

    #[test]
    fn sync_fullscreen_flag_reports_transitions_only() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        assert!(!sync_fullscreen_flag(&flag, false));
        assert!(sync_fullscreen_flag(&flag, true));
        assert!(!sync_fullscreen_flag(&flag, true));
        assert!(sync_fullscreen_flag(&flag, false));
    }

    #[test]
    fn deep_link_pair_url_maps_to_pair_navigation() {
        assert_eq!(
            nav_for_deep_link_url(
                "tetherly://pair?addrs=192.168.1.10&port=45717&pin=12345678&name=Desk&relay=relay%2Btls%3A%2F%2F1.2.3.4%3A45718&device_id=tdev_abc123&relay_token=skip"
            ),
            Some(trayui::PendingNav {
                route: "pair?addrs=192.168.1.10&port=45717&pin=12345678&name=Desk&relay=relay%2Btls%3A%2F%2F1.2.3.4%3A45718&device_id=tdev_abc123".to_string(),
                peer: None,
            })
        );
        assert_eq!(
            nav_for_deep_link_url("TETHERLY://PAIR?addrs=10.0.0.2"),
            Some(trayui::PendingNav {
                route: "pair?addrs=10.0.0.2".to_string(),
                peer: None,
            })
        );
        assert_eq!(
            nav_for_deep_link_url("tetherly://pair"),
            Some(trayui::PendingNav {
                route: "pair".to_string(),
                peer: None,
            })
        );
        assert_eq!(
            nav_for_deep_link_url("tetherly://dial?addrs=10.0.0.9&pin=9988"),
            Some(trayui::PendingNav {
                route: "pair-dial?addrs=10.0.0.9&pin=9988".to_string(),
                peer: None,
            })
        );
        assert_eq!(
            nav_for_deep_link_url("tetherly://remote/android-1"),
            Some(trayui::PendingNav {
                route: "remote".to_string(),
                peer: Some("android-1".to_string()),
            })
        );
        assert_eq!(
            nav_for_deep_link_url("tetherly://navigate?route=devices"),
            Some(trayui::PendingNav {
                route: "devices".to_string(),
                peer: None,
            })
        );
        assert_eq!(
            nav_for_deep_link_url("tetherly://open"),
            Some(trayui::PendingNav {
                route: "overview".to_string(),
                peer: None,
            })
        );
        assert_eq!(
            nav_for_deep_link_url("tetherly://open?route=activity"),
            Some(trayui::PendingNav {
                route: "activity".to_string(),
                peer: None,
            })
        );
        assert!(arg_is_deep_link("TETHERLY://PAIR?addrs=10.0.0.2"));
        assert!(!arg_is_deep_link("https://example.com"));
        assert_eq!(nav_for_deep_link_url("tetherly://pair_other?x=1"), None);
    }

    #[test]
    fn windows_system_launcher_access_denied_aborts_user_spawn() {
        let out = classify_windows_schtasks_failure_check();
        assert!(out.is_some());
        let outcome = out.unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.method, "schtasks:access_denied");
        assert!(outcome.message.contains("UAC"));
    }

    fn classify_windows_schtasks_failure_check() -> Option<RestartOutcome> {
        classify_windows_system_launcher_failure(
            "TetherlySystemLauncher",
            "ERROR: Access is denied.",
            "",
            false,
        )
    }

    #[test]
    fn save_snapshot_png_validates_png_header_and_sanitizes_path() {
        let root = std::env::temp_dir().join(format!(
            "tetherly-snap-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let mut png_bytes = PNG_MAGIC.to_vec();
        png_bytes.extend_from_slice(b"IHDR-dummy");
        // Base64 of "\x89PNG\r\n\x1a\nIHDR-dummy"
        let b64 = "iVBORw0KGgo=iVBORw0KGgo=";
        assert!(decode_base64_strict(b64).is_err());

        // Real valid base64 of PNG_MAGIC + "IHDR":
        let valid_b64 = "iVBORw0KGgoAAAANSUhEUg==";
        let saved = save_snapshot_png_into(&root, "../../evil/snap shot?.png", valid_b64)
            .expect("valid PNG saves");
        assert_eq!(saved.parent(), Some(root.as_path()));
        let fname = saved.file_name().unwrap().to_string_lossy();
        assert!(fname.ends_with(".png"));
        assert!(!fname.contains(".."));
        assert!(!fname.contains('/'));
        assert!(std::fs::read(&saved).unwrap().starts_with(PNG_MAGIC));

        // Second save with same sanitized name writes collision-free suffixed file
        let saved2 = save_snapshot_png_into(&root, "../../evil/snap shot?.png", valid_b64)
            .expect("second save gets unique suffix");
        assert_ne!(saved, saved2);

        // Non-PNG bytes ("hello") must be rejected
        assert!(save_snapshot_png_into(&root, "bad.png", "aGVsbG8=").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn external_https_url_and_inbox_file_validation_enforces_strict_allowlist() {
        assert_eq!(
            validate_external_https_url("HTTPS://github.com/dengyie/tetherly/releases?v=1")
                .unwrap(),
            "https://github.com/dengyie/tetherly/releases?v=1"
        );
        assert!(validate_external_https_url("http://example.com").is_err());
        assert!(validate_external_https_url("javascript:alert(1)").is_err());
        assert!(validate_external_https_url("file:///etc/passwd").is_err());
        assert!(validate_external_https_url("https://example.com/a b").is_err());
        assert!(validate_external_https_url("https://example.com/\"q\"").is_err());
        assert!(validate_external_https_url("https://").is_err());

        let root = std::env::temp_dir().join(format!(
            "tetherly-inbox-reveal-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("report.pdf"), b"pdf").unwrap();
        let (_dir, file) =
            resolve_safe_inbox_file_path(&root, "report.pdf").expect("valid inbox file");
        assert_eq!(file.file_name().unwrap().to_string_lossy(), "report.pdf");
        assert!(resolve_safe_inbox_file_path(&root, "../secret").is_err());
        assert!(resolve_safe_inbox_file_path(&root, "a/b.txt").is_err());
        assert!(resolve_safe_inbox_file_path(&root, "missing.pdf").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn capability_manifests_enforce_least_privilege_boundaries() {
        let default_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json"))
                .expect("parse default.json");
        let main_only_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main-only.json"))
                .expect("parse main-only.json");
        let tray_and_main_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/tray-and-main.json"))
                .expect("parse tray-and-main.json");
        let tray_only_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/tray-only.json"))
                .expect("parse tray-only.json");
        let send_files_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/send-files.json"))
                .expect("parse send-files.json");
        let snapshot_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/save-snapshot.json"))
                .expect("parse save-snapshot.json");
        let phone_mirror_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/phone-mirror.json"))
                .expect("parse phone-mirror.json");
        let main_drag_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/main-drag.json"))
                .expect("parse main-drag.json");

        let all_caps = [
            &default_cap,
            &main_only_cap,
            &tray_and_main_cap,
            &tray_only_cap,
            &send_files_cap,
            &snapshot_cap,
            &phone_mirror_cap,
            &main_drag_cap,
        ];

        fn perms_of(v: &serde_json::Value) -> Vec<&str> {
            v["permissions"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default()
        }
        fn windows_of(v: &serde_json::Value) -> Vec<&str> {
            v["windows"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default()
        }
        let window_has_perm = |window: &str, perm: &str| -> bool {
            all_caps
                .iter()
                .any(|cap| windows_of(cap).contains(&window) && perms_of(cap).contains(&perm))
        };

        let main_only_perms = [
            "allow-read-local-logs",
            "allow-set-autostart",
            "allow-set-fullscreen",
            "allow-set-shell-prefs",
            "allow-open-external-url",
            "allow-reveal-inbox-file",
        ];
        let def_p = perms_of(&default_cap);
        for p in main_only_perms {
            assert!(
                !def_p.contains(&p),
                "default.json must not grant main-only permission {p}"
            );
            assert!(
                perms_of(&main_only_cap).contains(&p),
                "main-only.json missing {p}"
            );
            assert!(window_has_perm("main", p));
            assert!(!window_has_perm("tray-panel", p));
            assert!(!window_has_perm("phone-mirror", p));
        }

        // Daemon recovery is permitted on main and tray-panel, strictly denied on phone-mirror.
        assert!(!def_p.contains(&"allow-restart-daemon-service"));
        assert_eq!(windows_of(&tray_and_main_cap), vec!["main", "tray-panel"]);
        assert!(window_has_perm("main", "allow-restart-daemon-service"));
        assert!(window_has_perm(
            "tray-panel",
            "allow-restart-daemon-service"
        ));
        assert!(
            !window_has_perm("phone-mirror", "allow-restart-daemon-service"),
            "phone-mirror must be denied restart_daemon_service"
        );

        // Tray actions (including quit/open-main/resize) are restricted exclusively to tray-panel.
        assert!(!def_p.contains(&"allow-tray-panel-action"));
        assert_eq!(windows_of(&tray_only_cap), vec!["tray-panel"]);
        assert!(window_has_perm("tray-panel", "allow-tray-panel-action"));
        assert!(!window_has_perm("main", "allow-tray-panel-action"));
        assert!(
            !window_has_perm("phone-mirror", "allow-tray-panel-action"),
            "phone-mirror must have no tray quit/action command permission"
        );

        // File staging/unstaging/picking and snapshots are denied to tray-panel.
        assert!(!def_p.contains(&"allow-save-snapshot-png"));
        assert!(!def_p.contains(&"allow-stage-send-files"));
        assert!(!def_p.contains(&"allow-unstage-send-files"));
        assert!(!def_p.contains(&"allow-pick-send-files"));
        assert_eq!(windows_of(&main_only_cap), vec!["main"]);
        assert_eq!(windows_of(&send_files_cap), vec!["main", "phone-mirror"]);
        assert_eq!(windows_of(&snapshot_cap), vec!["main", "phone-mirror"]);
        assert!(window_has_perm("main", "allow-unstage-send-files"));
        assert!(window_has_perm("phone-mirror", "allow-unstage-send-files"));
        assert!(!window_has_perm("tray-panel", "allow-unstage-send-files"));
        assert!(perms_of(&snapshot_cap).contains(&"allow-save-snapshot-png"));
    }

    #[test]
    fn unstage_send_files_rejects_traversal_symlinks_and_removes_valid_staged_files() {
        let root = std::env::temp_dir().join(format!(
            "tetherly-unstage-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let stage_dir = root.join("send").join("ui");
        std::fs::create_dir_all(&stage_dir).unwrap();
        let outside = root.join("secret.txt");
        std::fs::write(&outside, b"keep-me").unwrap();
        let staged_a = stage_dir.join("1234-a.bin");
        let staged_b = stage_dir.join("1235-b.bin");
        let subdir = stage_dir.join("nested");
        std::fs::write(&staged_a, b"aaa").unwrap();
        std::fs::write(&staged_b, b"bbb").unwrap();
        std::fs::create_dir_all(&subdir).unwrap();

        // Reject traversal, path separators, drive/colon, empty, dots, and directories.
        for bad in [
            "",
            ".",
            "..",
            "../secret.txt",
            "..\\secret.txt",
            "nested/file.bin",
            "nested\\file.bin",
            "C:evil.bin",
            "bad\0name",
        ] {
            assert!(
                unstage_send_files_from(&stage_dir, &[bad.to_string()]).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert!(unstage_send_files_from(&stage_dir, &["nested".to_string()]).is_err());

        // Reject symlink inside stage_dir when the OS permits symlink creation.
        #[cfg(unix)]
        {
            let link_path = stage_dir.join("link.bin");
            std::os::unix::fs::symlink(&outside, &link_path).unwrap();
            assert!(unstage_send_files_from(&stage_dir, &["link.bin".to_string()]).is_err());
            assert!(outside.exists());
        }
        #[cfg(windows)]
        {
            let link_path = stage_dir.join("link.bin");
            if std::os::windows::fs::symlink_file(&outside, &link_path).is_ok() {
                assert!(unstage_send_files_from(&stage_dir, &["link.bin".to_string()]).is_err());
                assert!(outside.exists());
            }
        }

        // Valid staged files are removed; already-missing names are idempotent.
        let removed = unstage_send_files_from(
            &stage_dir,
            &[
                "1234-a.bin".to_string(),
                "already-gone.bin".to_string(),
                "1235-b.bin".to_string(),
            ],
        )
        .expect("unstage valid files");
        assert_eq!(removed, 2);
        assert!(!staged_a.exists());
        assert!(!staged_b.exists());
        assert!(outside.exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
