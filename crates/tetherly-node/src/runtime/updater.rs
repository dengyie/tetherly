// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Built-in GitHub Releases (`dengyie/tetherly`) auto-updater and self-swap orchestrator.
//!
//! Fetches official release metadata and `SHA256SUMS` via the platform's system HTTP
//! client (`System32\curl.exe` on Windows, `/usr/bin/curl` on macOS/Linux) so the daemon
//! requires zero new OpenSSL/rustls/reqwest dependencies in `Cargo.lock`, preserves
//! Linux glibc <= 2.31 portability, and still honors the console user's WinINET HTTP
//! proxy even when running as `LocalSystem` on Windows.

use super::*;
use crate::store::{clamp_update_check_interval_secs, save_update_config};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tetherly_api::{UpdateApplyRequest, UpdateConfigPatch, UpdatePhase, UpdateStatus};
use tetherly_core::CoreError;
use tokio::process::Command;
use tracing::{debug, info, warn};

#[cfg(any(target_os = "macos", test))]
const MACOS_SHELL_APP_PATH: &str = "/Applications/Tetherly Client.app";
#[cfg(any(target_os = "macos", test))]
const MACOS_SHELL_BUNDLE_ID: &str = "app.tetherly.shell";
#[cfg(any(target_os = "macos", test))]
const MACOS_DAEMON_BUNDLE_ID: &str = "dev.tetherly.tetherly";

#[cfg(any(target_os = "macos", test))]
fn extract_plist_string_value(plist_xml: &str, key: &str) -> Option<String> {
    let key_tag = format!("<key>{key}</key>");
    let start = plist_xml.find(&key_tag)? + key_tag.len();
    let after_key = plist_xml[start..].trim_start();
    let val_start = after_key.strip_prefix("<string>")?;
    let end = val_start.find("</string>")?;
    Some(val_start[..end].trim().to_string())
}

#[cfg(any(target_os = "macos", test))]
fn update_plist_short_version(plist_xml: &str, version: &str) -> Option<String> {
    let key_tag = "<key>CFBundleShortVersionString</key>";
    let key_pos = plist_xml.find(key_tag)?;
    let after_key_pos = key_pos + key_tag.len();
    let rest = &plist_xml[after_key_pos..];
    let str_open_rel = rest.find("<string>")?;
    let val_start = after_key_pos + str_open_rel + "<string>".len();
    let str_close_rel = plist_xml[val_start..].find("</string>")?;
    let val_end = val_start + str_close_rel;
    let mut out = String::with_capacity(plist_xml.len() + version.len());
    out.push_str(&plist_xml[..val_start]);
    out.push_str(version);
    out.push_str(&plist_xml[val_end..]);
    Some(out)
}

#[cfg(any(target_os = "macos", test))]
fn read_macos_bundle_id(app_dir: &Path) -> Option<String> {
    let plist_path = app_dir.join("Contents").join("Info.plist");
    let raw = std::fs::read_to_string(&plist_path).ok()?;
    extract_plist_string_value(&raw, "CFBundleIdentifier")
}

#[cfg(any(target_os = "macos", test))]
fn detect_macos_daemon_bundle_root(exe: &Path) -> Option<PathBuf> {
    if exe.file_name()?.to_str()? != "Tetherly" {
        return None;
    }
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    if app_dir.extension()?.to_str()? != "app" {
        return None;
    }
    if read_macos_bundle_id(app_dir).as_deref() == Some(MACOS_DAEMON_BUNDLE_ID) {
        Some(app_dir.to_path_buf())
    } else {
        None
    }
}

pub const UPDATE_REPO: &str = "dengyie/tetherly";
const UPDATE_CHECK_MIN_STARTUP_DELAY: Duration = Duration::from_secs(30);
const UPDATE_DEFERRED_RECHECK_DELAY: Duration = Duration::from_secs(300);
const CURL_META_MAX_SECS: u64 = 12;
const CURL_BINARY_MAX_SECS: u64 = 300;
const MAX_META_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
const RELEASE_CACHE_KEEP_COUNT: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct GitHubReleaseMeta {
    pub tag_name: String,
    pub version: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub body: Option<String>,
    pub assets: HashMap<String, ReleaseAssetMeta>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReleaseAssetMeta {
    pub download_url: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateRuntimeState {
    pub phase: UpdatePhase,
    pub update_available: bool,
    pub latest_tag: Option<String>,
    pub latest_version: Option<String>,
    pub release_url: Option<String>,
    pub published_at: Option<String>,
    pub release_notes: Option<String>,
    pub active_asset: Option<String>,
    pub bytes_downloaded: u64,
    pub bytes_total: u64,
    pub last_checked_ms: Option<u64>,
    pub last_error: Option<String>,
    pub etag: Option<String>,
    pub(crate) latest_release: Option<GitHubReleaseMeta>,
    pub in_flight: bool,
}

#[derive(Debug, Clone)]
struct PlatformUpdateSpec {
    daemon_asset: &'static str,
    cli_asset: Option<&'static str>,
    viewer_asset: Option<&'static str>,
    shell_ext: Option<ShellInstallerKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellInstallerKind {
    WindowsMsi,
    MacosDmg,
}

impl PlatformUpdateSpec {
    fn shell_asset(&self, version: &str) -> Option<String> {
        match self.shell_ext {
            Some(ShellInstallerKind::WindowsMsi) => {
                Some(format!("Tetherly_{version}_x64_en-US.msi"))
            }
            Some(ShellInstallerKind::MacosDmg) => Some(format!("Tetherly_{version}_aarch64.dmg")),
            None => None,
        }
    }
}

fn platform_spec(os: &str, arch: &str) -> Result<PlatformUpdateSpec, String> {
    match (os, arch) {
        ("windows", "x86_64") => Ok(PlatformUpdateSpec {
            daemon_asset: "tetherly-windows-x86_64.exe",
            cli_asset: Some("tetherly-cli-windows-x86_64.exe"),
            viewer_asset: None,
            shell_ext: Some(ShellInstallerKind::WindowsMsi),
        }),
        ("macos", "aarch64") => Ok(PlatformUpdateSpec {
            daemon_asset: "tetherly-macos-arm64",
            cli_asset: Some("tetherly-cli-macos-arm64"),
            viewer_asset: Some("tetherly-viewer-macos-arm64"),
            shell_ext: Some(ShellInstallerKind::MacosDmg),
        }),
        ("linux", "x86_64") => Ok(PlatformUpdateSpec {
            daemon_asset: "tetherly-linux-x86_64",
            cli_asset: Some("tetherly-cli-linux-x86_64"),
            viewer_asset: None,
            shell_ext: None,
        }),
        _ => Err(format!(
            "no official self-update release binary published for {os}/{arch}"
        )),
    }
}

fn current_platform_spec() -> Result<PlatformUpdateSpec, String> {
    platform_spec(std::env::consts::OS, std::env::consts::ARCH)
}

fn base_url_override() -> Option<String> {
    std::env::var("TETHERLY_UPDATE_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

/// Parse a strict `X.Y.Z` semantic version triple (no `v` prefix, no prerelease suffix).
pub(crate) fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let mut parts = trimmed.split('.');
    let major = parse_decimal_segment(parts.next()?)?;
    let minor = parse_decimal_segment(parts.next()?)?;
    let patch = parse_decimal_segment(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_decimal_segment(seg: &str) -> Option<u64> {
    if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if seg.len() > 1 && seg.starts_with('0') {
        return None;
    }
    seg.parse::<u64>().ok()
}

/// Validate a release tag (`vX.Y.Z`). Returns `(normalized_tag, parsed_semver)`.
pub(crate) fn validate_release_tag(raw: &str) -> Result<(String, (u64, u64, u64)), CoreError> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('v') {
        return Err(CoreError::InvalidConfig(format!(
            "invalid release tag '{trimmed}': must match vX.Y.Z"
        )));
    }
    let parsed = parse_semver(trimmed).ok_or_else(|| {
        CoreError::InvalidConfig(format!(
            "invalid release tag '{trimmed}': must match vX.Y.Z"
        ))
    })?;
    Ok((trimmed.to_string(), parsed))
}

/// Strictly validate asset download URLs before fetching them via curl.
/// Rejects arbitrary hosts, path traversal, or unexpected schemes.
pub(crate) fn validate_download_url(
    url: &str,
    expected_tag: &str,
    asset_name: &str,
    override_base: Option<&str>,
) -> Result<(), CoreError> {
    if url.chars().any(char::is_control)
        || url.contains('?')
        || url.contains('#')
        || url.contains("..")
    {
        return Err(CoreError::InvalidConfig(format!(
            "refusing unsafe release download URL for {asset_name}"
        )));
    }
    let suffix = format!("/{asset_name}");
    if !url.ends_with(&suffix) {
        return Err(CoreError::InvalidConfig(format!(
            "release asset URL mismatch for {asset_name}"
        )));
    }
    if let Some(base) = override_base {
        let base_trimmed = base.trim_end_matches('/');
        let valid_scheme = base_trimmed.starts_with("http://127.0.0.1:")
            || base_trimmed.starts_with("http://[::1]:")
            || base_trimmed.starts_with("https://");
        if !valid_scheme {
            return Err(CoreError::InvalidConfig(
                "TETHERLY_UPDATE_BASE_URL must be https:// or loopback http://".into(),
            ));
        }
        let expected_prefix = format!("{base_trimmed}/download/{expected_tag}/");
        let alt_prefix = format!("{base_trimmed}/{expected_tag}/");
        if !(url.starts_with(&expected_prefix) || url.starts_with(&alt_prefix)) {
            return Err(CoreError::InvalidConfig(format!(
                "override asset URL escaped allowed prefix for {asset_name}"
            )));
        }
        return Ok(());
    }
    let expected_prefix =
        format!("https://github.com/{UPDATE_REPO}/releases/download/{expected_tag}/");
    if !url.starts_with(&expected_prefix) {
        return Err(CoreError::InvalidConfig(format!(
            "refusing non-official asset host for {asset_name}: {url}"
        )));
    }
    Ok(())
}

/// Parse `SHA256SUMS` manifests produced by GitHub Actions `sha256sum`:
/// `<64-hex>  ./filename` or `<64-hex> *filename`.
pub(crate) fn parse_sha256sums(raw: &str) -> Result<HashMap<String, String>, String> {
    let mut digests = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((hash_part, name_part)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        let hash_lower = hash_part.trim().to_ascii_lowercase();
        if hash_lower.len() != 64 || !hash_lower.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let mut name = name_part.trim();
        name = name.strip_prefix('*').unwrap_or(name).trim();
        name = name.strip_prefix("./").unwrap_or(name).trim();
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            continue;
        }
        digests.insert(name.to_string(), hash_lower);
    }
    if digests.is_empty() {
        return Err("no valid SHA-256 entries found in SHA256SUMS".to_string());
    }
    Ok(digests)
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    let sym = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat {} for sha256: {e}", path.display()))?;
    if sym.file_type().is_symlink() || !sym.is_file() {
        return Err(format!(
            "refusing non-regular file {} for sha256",
            path.display()
        ));
    }
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("open {} for sha256: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read {} for sha256: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

async fn sha256_file_async(path: PathBuf) -> Result<String, String> {
    tokio::task::spawn_blocking(move || sha256_file(&path))
        .await
        .map_err(|e| format!("sha256 worker failed: {e}"))?
}

/// Normalize Windows WinINET `ProxyServer` strings into a curl `--proxy` URL.
/// Handles both `127.0.0.1:7897` and `http=127.0.0.1:7897;https=127.0.0.1:7897`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_win_proxy_server(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let mut chosen: Option<&str> = None;
    if trimmed.contains('=') {
        for segment in trimmed.split(';') {
            let seg = segment.trim();
            if let Some(rest) = seg.strip_prefix("https=") {
                let r = rest.trim();
                if !r.is_empty() {
                    chosen = Some(r);
                    break;
                }
            }
            if chosen.is_none() {
                if let Some(rest) = seg.strip_prefix("http=") {
                    let r = rest.trim();
                    if !r.is_empty() {
                        chosen = Some(r);
                    }
                }
            }
            if chosen.is_none() {
                if let Some(rest) = seg.strip_prefix("socks=") {
                    let r = rest.trim();
                    if !r.is_empty() {
                        chosen = Some(r);
                    }
                }
            }
        }
    } else {
        chosen = Some(trimmed);
    }
    let val = chosen?.trim();
    if val.is_empty() || val.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if val.contains("://") {
        if val.starts_with("http://")
            || val.starts_with("https://")
            || val.starts_with("socks5://")
            || val.starts_with("socks5h://")
        {
            Some(val.to_string())
        } else {
            None
        }
    } else {
        Some(format!("http://{val}"))
    }
}

fn resolve_proxy_for_system_curl() -> Option<String> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                return Some(trimmed.to_string());
            }
        }
    }
    #[cfg(windows)]
    {
        read_windows_user_wininet_proxy()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(windows)]
fn read_windows_user_wininet_proxy() -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_USERS,
        KEY_READ, REG_DWORD, REG_SZ,
    };

    const SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let (root, path): (HKEY, String) = if crate::cred::process_runs_as_local_system() {
        let sid = crate::cred::console_user_sid()?;
        (HKEY_USERS, format!(r"{sid}\{SUBKEY}"))
    } else {
        (HKEY_CURRENT_USER, SUBKEY.to_string())
    };
    let to_wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let path_w = to_wide(&path);
    let mut key: HKEY = std::ptr::null_mut();
    if unsafe { RegOpenKeyExW(root, path_w.as_ptr(), 0, KEY_READ, &mut key) } != ERROR_SUCCESS {
        return None;
    }

    let enable_w = to_wide("ProxyEnable");
    let mut kind: u32 = 0;
    let mut enable_val: u32 = 0;
    let mut enable_len: u32 = std::mem::size_of::<u32>() as u32;
    let rc_enable = unsafe {
        RegQueryValueExW(
            key,
            enable_w.as_ptr(),
            std::ptr::null_mut(),
            &mut kind,
            (&mut enable_val as *mut u32).cast(),
            &mut enable_len,
        )
    };
    if rc_enable != ERROR_SUCCESS || kind != REG_DWORD || enable_val == 0 {
        unsafe { RegCloseKey(key) };
        return None;
    }

    let server_w = to_wide("ProxyServer");
    let mut skind: u32 = 0;
    let mut buf = vec![0u16; 512];
    let mut byte_len: u32 = (buf.len() * 2) as u32;
    let rc_server = unsafe {
        RegQueryValueExW(
            key,
            server_w.as_ptr(),
            std::ptr::null_mut(),
            &mut skind,
            buf.as_mut_ptr().cast(),
            &mut byte_len,
        )
    };
    unsafe { RegCloseKey(key) };
    if rc_server != ERROR_SUCCESS || skind != REG_SZ || byte_len == 0 {
        return None;
    }
    let word_len = (byte_len as usize / 2).min(buf.len());
    let slice = &buf[..word_len];
    let nul_pos = slice.iter().position(|&w| w == 0).unwrap_or(slice.len());
    let server_str = String::from_utf16_lossy(&slice[..nul_pos]);
    parse_win_proxy_server(&server_str)
}

fn system_curl_path() -> PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        PathBuf::from(root).join("System32").join("curl.exe")
    }
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/usr/bin/curl")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let p = PathBuf::from("/usr/bin/curl");
        if p.exists() {
            p
        } else {
            PathBuf::from("curl")
        }
    }
}

fn curl_retryable_with_direct(code: Option<i32>) -> bool {
    matches!(code, Some(5 | 6 | 7 | 28 | 35 | 56))
}

#[derive(Debug)]
struct CurlTextResponse {
    status: u16,
    etag: Option<String>,
    body: String,
}

async fn curl_fetch_text(
    url: &str,
    if_none_match: Option<&str>,
    accept: &str,
    allow_http_loopback: bool,
) -> Result<CurlTextResponse, String> {
    let proxy = if url.starts_with("http://127.0.0.1:") || url.starts_with("http://[::1]:") {
        None
    } else {
        resolve_proxy_for_system_curl()
    };
    match curl_fetch_text_once(
        url,
        if_none_match,
        accept,
        allow_http_loopback,
        proxy.as_deref(),
    )
    .await
    {
        Ok(ok) => Ok(ok),
        Err((code, err)) if proxy.is_some() && curl_retryable_with_direct(code) => {
            debug!(%url, %err, "curl via proxy failed; retrying direct connection");
            curl_fetch_text_once(url, if_none_match, accept, allow_http_loopback, None)
                .await
                .map_err(|(_, e)| e)
        }
        Err((_, err)) => Err(err),
    }
}

struct TempFilesGuard(Vec<PathBuf>);

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn random_temp_nonce() -> String {
    let mut raw = [0u8; 16];
    if getrandom::getrandom(&mut raw).is_ok() {
        let mut s = String::with_capacity(32);
        for b in raw {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_string()
    }
}

async fn curl_fetch_text_once(
    url: &str,
    if_none_match: Option<&str>,
    accept: &str,
    allow_http_loopback: bool,
    proxy: Option<&str>,
) -> Result<CurlTextResponse, (Option<i32>, String)> {
    let nonce = random_temp_nonce();
    let temp_dir = std::env::temp_dir();
    let header_path = temp_dir.join(format!(
        "tetherly-upd-hdr-{}-{nonce}.txt",
        std::process::id()
    ));
    let body_path = temp_dir.join(format!(
        "tetherly-upd-body-{}-{nonce}.txt",
        std::process::id()
    ));
    let _temp_guard = TempFilesGuard(vec![header_path.clone(), body_path.clone()]);
    for p in [&header_path, &body_path] {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p);
    }

    let mut cmd = Command::new(system_curl_path());
    cmd.kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let proto_rule = if allow_http_loopback {
        "=http,https"
    } else {
        "=https"
    };
    cmd.args([
        "--silent",
        "--show-error",
        "--location",
        "--max-redirs",
        "5",
        "--proto",
        proto_rule,
        "--proto-redir",
        proto_rule,
        "--connect-timeout",
        "15",
        "--max-time",
        &CURL_META_MAX_SECS.to_string(),
        "--max-filesize",
        &MAX_META_BYTES.to_string(),
        "-H",
        &format!("User-Agent: Tetherly/{}", env!("CARGO_PKG_VERSION")),
        "-H",
        &format!("Accept: {accept}"),
    ]);
    if let Some(etag) = if_none_match.filter(|s| !s.trim().is_empty()) {
        cmd.args(["-H", &format!("If-None-Match: {}", etag.trim())]);
    }
    if let Some(p) = proxy {
        cmd.args(["--proxy", p]);
    }
    cmd.arg("-D")
        .arg(&header_path)
        .arg("-o")
        .arg(&body_path)
        .args(["-w", "%{http_code}"])
        .arg("--")
        .arg(url);

    let output = cmd
        .output()
        .await
        .map_err(|e| (None, format!("spawn curl: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let code = output.status.code();
        return Err((
            code,
            if stderr.is_empty() {
                format!("curl exited with {:?}", code)
            } else {
                stderr
            },
        ));
    }

    let status_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let status: u16 = status_str.parse().unwrap_or(0);
    let headers_raw = std::fs::read_to_string(&header_path).unwrap_or_default();
    let body = if status == 304 {
        String::new()
    } else {
        std::fs::read_to_string(&body_path).unwrap_or_default()
    };

    let etag = extract_last_etag(&headers_raw);
    Ok(CurlTextResponse { status, etag, body })
}

fn extract_last_etag(headers_raw: &str) -> Option<String> {
    let mut found = None;
    for line in headers_raw.lines() {
        let trimmed = line.trim();
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("etag") {
                let val = v.trim();
                if !val.is_empty() {
                    found = Some(val.to_string());
                }
            }
        }
    }
    found
}

fn parse_github_release_json(
    raw: &str,
    ignore_prerelease_draft: bool,
) -> Result<GitHubReleaseMeta, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("parse GitHub release JSON: {e}"))?;
    if ignore_prerelease_draft {
        if v.get("draft").and_then(|b| b.as_bool()) == Some(true) {
            return Err("latest release entry is marked draft".into());
        }
        if v.get("prerelease").and_then(|b| b.as_bool()) == Some(true) {
            return Err("latest release entry is marked prerelease".into());
        }
    }
    let tag_raw = v
        .get("tag_name")
        .and_then(|s| s.as_str())
        .ok_or_else(|| "GitHub release response missing tag_name".to_string())?;
    let (tag_name, _) = validate_release_tag(tag_raw).map_err(|e| e.to_string())?;
    let version = tag_name.trim_start_matches('v').to_string();
    let html_url = v
        .get("html_url")
        .and_then(|s| s.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{UPDATE_REPO}/releases/tag/{tag_name}"));
    let published_at = v
        .get("published_at")
        .and_then(|s| s.as_str())
        .map(str::to_string);
    let body = v
        .get("body")
        .and_then(|s| s.as_str())
        .map(|s| s.chars().take(4096).collect::<String>());

    let mut assets = HashMap::new();
    if let Some(arr) = v.get("assets").and_then(|a| a.as_array()) {
        for item in arr {
            let Some(name) = item.get("name").and_then(|s| s.as_str()) else {
                continue;
            };
            let Some(url) = item.get("browser_download_url").and_then(|s| s.as_str()) else {
                continue;
            };
            let size = item.get("size").and_then(|n| n.as_u64()).unwrap_or(0);
            assets.insert(
                name.to_string(),
                ReleaseAssetMeta {
                    download_url: url.to_string(),
                    size,
                },
            );
        }
    }

    Ok(GitHubReleaseMeta {
        tag_name,
        version,
        html_url,
        published_at,
        body,
        assets,
    })
}

fn phase_str(p: UpdatePhase) -> &'static str {
    match p {
        UpdatePhase::Idle => "idle",
        UpdatePhase::Checking => "checking",
        UpdatePhase::Available => "available",
        UpdatePhase::Downloading => "downloading",
        UpdatePhase::Verifying => "verifying",
        UpdatePhase::Installing => "installing",
        UpdatePhase::Restarting => "restarting",
        UpdatePhase::Deferred => "deferred",
        UpdatePhase::UpToDate => "up_to_date",
        UpdatePhase::Error => "error",
    }
}

fn cleanup_old_update_caches_in(updates_dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(updates_dir) else {
        return;
    };
    let mut dirs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_symlink()) {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let path = entry.path();
        if crate::store::verify_system_security_if_needed(&path).is_err() {
            continue;
        }
        if path.is_dir() && name_str.starts_with("release-") {
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            dirs.push((modified, path));
        } else if path.is_file()
            && name_str.starts_with("tetherly-v")
            && (name_str.ends_with(".exe") || !name_str.contains('.'))
        {
            if let Ok(meta) = entry.metadata() {
                if let Ok(mod_t) = meta.modified() {
                    if mod_t + Duration::from_secs(7 * 24 * 3600) < SystemTime::now() {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
    }
    dirs.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, old_dir) in dirs.into_iter().skip(keep) {
        let _ = std::fs::remove_dir_all(old_dir);
    }
}

struct InFlightResetGuard {
    node: Node,
}

impl Drop for InFlightResetGuard {
    fn drop(&mut self) {
        let mut st = self.node.shared.update_state.lock().expect("update_state");
        st.in_flight = false;
    }
}

/// Restarts the desktop shell if it was stopped for an installer and the
/// installer fails, times out, or its future is cancelled before completion.
#[cfg(any(windows, target_os = "macos", test))]
struct ShellRelaunchGuard<F: FnOnce()> {
    relaunch: Option<F>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl<F: FnOnce()> ShellRelaunchGuard<F> {
    fn new(was_running: bool, relaunch: F) -> Self {
        Self {
            relaunch: was_running.then_some(relaunch),
        }
    }

    #[cfg(any(windows, test))]
    fn trigger_now(&mut self) {
        if let Some(f) = self.relaunch.take() {
            f();
        }
    }

    #[cfg(any(target_os = "macos", test))]
    fn disarm(&mut self) {
        self.relaunch = None;
    }
}

#[cfg(any(windows, target_os = "macos", test))]
impl<F: FnOnce()> Drop for ShellRelaunchGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.relaunch.take() {
            f();
        }
    }
}

struct PartFileGuard<'a> {
    path: Option<&'a Path>,
}

impl<'a> PartFileGuard<'a> {
    fn new(path: &'a Path) -> Self {
        Self { path: Some(path) }
    }

    fn defuse(&mut self) {
        self.path = None;
    }

    async fn cleanup_async(&mut self) {
        let Some(p) = self.path.take() else {
            return;
        };
        for attempt in 0..5 {
            match tokio::fs::remove_file(p).await {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(e)
                    if attempt < 4
                        && (e.kind() == std::io::ErrorKind::PermissionDenied
                            || matches!(e.raw_os_error(), Some(5) | Some(32))) =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(_) => return,
            }
        }
    }
}

impl Drop for PartFileGuard<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

struct MonitorStopGuard {
    stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
    abort: Option<tokio::task::AbortHandle>,
}

impl MonitorStopGuard {
    async fn finish(mut self, handle: tokio::task::JoinHandle<()>) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        self.abort = None;
        let _ = handle.await;
    }
}

impl Drop for MonitorStopGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
    }
}

impl Node {
    pub fn update_status_v1(&self) -> UpdateStatus {
        let cfg = self
            .shared
            .update_config
            .lock()
            .expect("update_config")
            .clone();
        let st = self
            .shared
            .update_state
            .lock()
            .expect("update_state")
            .clone();
        let (can_self_update, unsupported_reason) = match current_platform_spec() {
            Ok(_) => (true, None),
            Err(reason) => (false, Some(reason)),
        };
        UpdateStatus {
            repo: UPDATE_REPO.to_string(),
            current_version: env!("CARGO_PKG_VERSION").to_string(),
            phase: st.phase,
            auto_check: cfg.auto_check,
            auto_install: cfg.auto_install,
            check_interval_secs: cfg.check_interval_secs,
            can_self_update,
            unsupported_reason,
            update_available: st.update_available,
            latest_tag: st.latest_tag,
            latest_version: st.latest_version,
            release_url: st.release_url,
            published_at: st.published_at,
            release_notes: st.release_notes,
            active_asset: st.active_asset,
            bytes_downloaded: st.bytes_downloaded,
            bytes_total: st.bytes_total,
            last_checked_ms: st.last_checked_ms,
            last_error: st.last_error,
        }
    }

    pub fn set_update_config(&self, patch: UpdateConfigPatch) -> Result<UpdateStatus, CoreError> {
        if patch.is_empty() {
            return Err(CoreError::InvalidConfig("patch sets no field".into()));
        }
        let mut next = self
            .shared
            .update_config
            .lock()
            .expect("update_config")
            .clone();
        if let Some(auto_check) = patch.auto_check {
            next.auto_check = auto_check;
        }
        if let Some(auto_install) = patch.auto_install {
            next.auto_install = auto_install;
        }
        if let Some(secs) = patch.check_interval_secs {
            next.check_interval_secs = clamp_update_check_interval_secs(secs);
        }
        save_update_config(&self.shared.cfg.data_dir, &next)
            .map_err(|e| CoreError::File(e.to_string()))?;
        *self.shared.update_config.lock().expect("update_config") = next;
        self.shared.update_notify.notify_one();
        self.emit_update_status_changed();
        Ok(self.update_status_v1())
    }

    fn emit_update_status_changed(&self) {
        let st = self
            .shared
            .update_state
            .lock()
            .expect("update_state")
            .clone();
        self.emit(UiEvent::UpdateStatusChanged {
            phase: phase_str(st.phase).to_string(),
            latest_tag: st.latest_tag,
            latest_version: st.latest_version,
            update_available: st.update_available,
            bytes_downloaded: st.bytes_downloaded,
            bytes_total: st.bytes_total,
            last_error: st.last_error,
        });
    }

    fn set_update_phase_error(&self, msg: String) {
        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            st.phase = UpdatePhase::Error;
            st.active_asset = None;
            st.last_error = Some(msg);
        }
        self.emit_update_status_changed();
    }

    pub(super) fn cleanup_old_update_caches(&self) {
        let updates_dir = crate::store::resolve_system_updates_dir(&self.shared.cfg.data_dir);
        if updates_dir.is_dir()
            && crate::store::verify_system_security_if_needed(&updates_dir).is_ok()
        {
            cleanup_old_update_caches_in(&updates_dir, RELEASE_CACHE_KEEP_COUNT);
        }
    }

    /// True if an active interactive remote screen/control session or active file transfer
    /// makes an unattended background restart undesirable right now.
    pub(crate) fn is_busy_for_auto_update(&self) -> bool {
        if self.is_embedded_remote_session() {
            return true;
        }
        if self
            .shared
            .pending_reverse_mirror
            .lock()
            .expect("pending_reverse_mirror")
            .is_some()
        {
            return true;
        }
        if self
            .shared
            .screen_streaming_active
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return true;
        }
        if self
            .shared
            .screen_peer
            .lock()
            .expect("screen_peer")
            .is_some()
        {
            return true;
        }
        let active_tx = self
            .shared
            .active_transfers
            .lock()
            .expect("active_transfers");
        active_tx.values().any(|t| {
            matches!(
                t.phase,
                crate::runtime::TransferPhase::Transferring
                    | crate::runtime::TransferPhase::Verifying
            )
        })
    }

    async fn fetch_release_meta(
        &self,
        explicit_tag: Option<&str>,
    ) -> Result<GitHubReleaseMeta, String> {
        let override_base = base_url_override();
        let allow_http = override_base.is_some();

        if let Some(raw_tag) = explicit_tag.filter(|s| !s.trim().is_empty()) {
            let (tag, _) = validate_release_tag(raw_tag).map_err(|e| e.to_string())?;
            let url = match &override_base {
                Some(b) => format!("{b}/releases/tags/{tag}"),
                None => format!("https://api.github.com/repos/{UPDATE_REPO}/releases/tags/{tag}"),
            };
            let resp =
                curl_fetch_text(&url, None, "application/vnd.github+json", allow_http).await?;
            if resp.status == 404 {
                return Err(format!("GitHub release {tag} not found"));
            }
            if !(200..300).contains(&resp.status) {
                return Err(format!(
                    "GitHub API returned HTTP {} for tag {tag}",
                    resp.status
                ));
            }
            return parse_github_release_json(&resp.body, false);
        }

        let (cached_etag, cached_release) = {
            let st = self.shared.update_state.lock().expect("update_state");
            (st.etag.clone(), st.latest_release.clone())
        };
        let url = match &override_base {
            Some(b) => format!("{b}/releases/latest"),
            None => format!("https://api.github.com/repos/{UPDATE_REPO}/releases/latest"),
        };
        let resp = curl_fetch_text(
            &url,
            cached_etag.as_deref(),
            "application/vnd.github+json",
            allow_http,
        )
        .await?;

        if resp.status == 304 {
            if let Some(meta) = cached_release {
                return Ok(meta);
            }
            // Cache vanished somehow; refetch unconditionally.
            let fresh =
                curl_fetch_text(&url, None, "application/vnd.github+json", allow_http).await?;
            if !(200..300).contains(&fresh.status) {
                return Err(format!(
                    "GitHub API returned HTTP {} for latest release",
                    fresh.status
                ));
            }
            let meta = parse_github_release_json(&fresh.body, true)?;
            if let Some(et) = fresh.etag {
                self.shared.update_state.lock().expect("update_state").etag = Some(et);
            }
            return Ok(meta);
        }

        if !(200..300).contains(&resp.status) {
            return Err(format!(
                "GitHub API returned HTTP {} for latest release",
                resp.status
            ));
        }
        let meta = parse_github_release_json(&resp.body, true)?;
        if let Some(et) = resp.etag {
            self.shared.update_state.lock().expect("update_state").etag = Some(et);
        }
        Ok(meta)
    }

    pub async fn check_for_update(
        &self,
        explicit_tag: Option<&str>,
    ) -> Result<UpdateStatus, String> {
        let requested_tag = match explicit_tag.filter(|s| !s.trim().is_empty()) {
            Some(raw) => Some(validate_release_tag(raw).map_err(|e| e.to_string())?.0),
            None => None,
        };
        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            if !st.in_flight {
                st.phase = UpdatePhase::Checking;
                st.last_error = None;
            }
        }
        self.emit_update_status_changed();

        let meta = match self.fetch_release_meta(requested_tag.as_deref()).await {
            Ok(m) => m,
            Err(err) => {
                {
                    let mut st = self.shared.update_state.lock().expect("update_state");
                    st.last_checked_ms = Some(self.shared.clock.unix_ms());
                    if !st.in_flight {
                        st.phase = UpdatePhase::Error;
                        st.last_error = Some(err.clone());
                    }
                }
                self.emit_update_status_changed();
                return Err(err);
            }
        };

        let cur_ver = parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0));
        let target_ver = parse_semver(&meta.version).unwrap_or((0, 0, 0));
        let is_newer = target_ver > cur_ver;
        let now_ms = self.shared.clock.unix_ms();

        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            st.latest_tag = Some(meta.tag_name.clone());
            st.latest_version = Some(meta.version.clone());
            st.release_url = Some(meta.html_url.clone());
            st.published_at = meta.published_at.clone();
            st.release_notes = meta.body.clone();
            st.update_available = is_newer;
            st.last_checked_ms = Some(now_ms);
            st.last_error = None;
            if requested_tag.is_none() {
                st.latest_release = Some(meta);
            }
            if !st.in_flight {
                st.phase = if is_newer {
                    UpdatePhase::Available
                } else {
                    UpdatePhase::UpToDate
                };
            }
        }
        self.emit_update_status_changed();
        Ok(self.update_status_v1())
    }

    pub fn start_update_apply(&self, req: UpdateApplyRequest) -> Result<UpdateStatus, CoreError> {
        if let Err(reason) = current_platform_spec() {
            return Err(CoreError::InvalidConfig(reason));
        }
        let validated_tag = match req.tag.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(raw) => Some(validate_release_tag(raw)?.0),
            None => None,
        };

        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            if st.in_flight {
                return Err(CoreError::InvalidConfig(
                    "update already in progress".into(),
                ));
            }
            st.in_flight = true;
            st.phase = UpdatePhase::Checking;
            st.active_asset = None;
            st.bytes_downloaded = 0;
            st.bytes_total = 0;
            st.last_error = None;
        }
        self.emit_update_status_changed();

        let node = self.clone_handle();
        let include_shell = req.include_shell.unwrap_or(true);
        let force = req.force.unwrap_or(false);
        tokio::spawn(async move {
            node.run_update_apply(validated_tag, include_shell, force)
                .await;
        });

        Ok(self.update_status_v1())
    }

    async fn run_update_apply(
        &self,
        explicit_tag: Option<String>,
        include_shell: bool,
        force: bool,
    ) {
        let _guard = InFlightResetGuard {
            node: self.clone_handle(),
        };
        let mut stop = self.shared.shutdown.subscribe();
        let timed_out = {
            let inner = self.run_update_apply_inner(explicit_tag, include_shell, force);
            tokio::pin!(inner);
            tokio::select! {
                biased;
                _ = super::wait_for_shutdown(&mut stop) => {
                    tokio::time::timeout(Duration::from_secs(2), &mut inner)
                        .await
                        .is_err()
                }
                _ = &mut inner => false,
            }
        };
        if timed_out {
            self.set_update_phase_error("update aborted: node shutting down".to_string());
        }
    }

    async fn run_update_apply_inner(
        &self,
        explicit_tag: Option<String>,
        include_shell: bool,
        force: bool,
    ) {
        let spec = match current_platform_spec() {
            Ok(s) => s,
            Err(reason) => {
                self.set_update_phase_error(reason);
                return;
            }
        };

        let meta = match self.fetch_release_meta(explicit_tag.as_deref()).await {
            Ok(m) => m,
            Err(e) => {
                self.set_update_phase_error(e);
                return;
            }
        };

        let cur_semver = parse_semver(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0));
        let target_semver = match parse_semver(&meta.version) {
            Some(v) => v,
            None => {
                self.set_update_phase_error(format!("invalid release version: {}", meta.version));
                return;
            }
        };

        if target_semver < cur_semver {
            self.set_update_phase_error(format!(
                "refusing to downgrade from {} to {}",
                env!("CARGO_PKG_VERSION"),
                meta.version
            ));
            return;
        }

        if target_semver == cur_semver && !force {
            {
                let mut st = self.shared.update_state.lock().expect("update_state");
                st.latest_tag = Some(meta.tag_name.clone());
                st.latest_version = Some(meta.version.clone());
                st.release_url = Some(meta.html_url.clone());
                st.published_at = meta.published_at.clone();
                st.release_notes = meta.body.clone();
                st.update_available = false;
                st.last_checked_ms = Some(self.shared.clock.unix_ms());
                st.phase = UpdatePhase::UpToDate;
                st.last_error = None;
            }
            self.emit_update_status_changed();
            return;
        }

        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            st.latest_tag = Some(meta.tag_name.clone());
            st.latest_version = Some(meta.version.clone());
            st.release_url = Some(meta.html_url.clone());
            st.published_at = meta.published_at.clone();
            st.release_notes = meta.body.clone();
            st.update_available = target_semver > cur_semver;
            st.last_checked_ms = Some(self.shared.clock.unix_ms());
        }

        let updates_dir = match crate::store::ensure_updates_dir(&self.shared.cfg.data_dir) {
            Ok(d) => d,
            Err(e) => {
                self.set_update_phase_error(format!("cannot prepare updates staging dir: {e}"));
                return;
            }
        };
        let release_dir = updates_dir.join(format!("release-{}", meta.tag_name));
        let release_dir = match crate::store::ensure_system_or_private_dir(&release_dir) {
            Ok(d) => d,
            Err(e) => {
                self.set_update_phase_error(format!("cannot create release dir: {e}"));
                return;
            }
        };
        if let Err(e) = crate::store::verify_system_security_if_needed(&updates_dir)
            .and_then(|()| crate::store::verify_system_security_if_needed(&release_dir))
        {
            self.set_update_phase_error(format!(
                "update staging security verification failed: {e}"
            ));
            return;
        }

        let override_base = base_url_override();
        let allow_http = override_base.is_some();

        // 1. Download & parse SHA256SUMS manifest.
        let sums_url = match meta.assets.get("SHA256SUMS") {
            Some(a) => a.download_url.clone(),
            None => {
                self.set_update_phase_error(format!(
                    "release {} is missing required SHA256SUMS asset",
                    meta.tag_name
                ));
                return;
            }
        };
        if let Err(e) = validate_download_url(
            &sums_url,
            &meta.tag_name,
            "SHA256SUMS",
            override_base.as_deref(),
        ) {
            self.set_update_phase_error(e.to_string());
            return;
        }
        let sums_resp = match curl_fetch_text(&sums_url, None, "text/plain", allow_http).await {
            Ok(r) if (200..300).contains(&r.status) => r.body,
            Ok(r) => {
                self.set_update_phase_error(format!("HTTP {} downloading SHA256SUMS", r.status));
                return;
            }
            Err(e) => {
                self.set_update_phase_error(format!("failed to download SHA256SUMS: {e}"));
                return;
            }
        };
        let digest_map = match parse_sha256sums(&sums_resp) {
            Ok(m) => m,
            Err(e) => {
                self.set_update_phase_error(e);
                return;
            }
        };
        let _ = crate::store::atomic_write(&release_dir.join("SHA256SUMS"), sums_resp.as_bytes());

        // Plan required + optional assets present in release.
        let mut plan: Vec<(&'static str, String)> = vec![("daemon", spec.daemon_asset.to_string())];
        if let Some(cli) = spec.cli_asset {
            if meta.assets.contains_key(cli) && digest_map.contains_key(cli) {
                plan.push(("cli", cli.to_string()));
            }
        }
        if let Some(viewer) = spec.viewer_asset {
            if meta.assets.contains_key(viewer) && digest_map.contains_key(viewer) {
                plan.push(("viewer", viewer.to_string()));
            }
        }
        let shell_asset_name = if include_shell {
            spec.shell_asset(&meta.version).filter(|name| {
                meta.assets.contains_key(name)
                    && digest_map.contains_key(name)
                    && can_install_desktop_shell(spec.shell_ext)
            })
        } else {
            None
        };
        if let Some(ref shell) = shell_asset_name {
            plan.push(("shell", shell.clone()));
        }

        let total_bytes: u64 = plan
            .iter()
            .filter_map(|(_, name)| meta.assets.get(name).map(|a| a.size))
            .sum();

        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            st.phase = UpdatePhase::Downloading;
            st.bytes_downloaded = 0;
            st.bytes_total = total_bytes;
        }
        self.emit_update_status_changed();

        let mut downloaded_paths: HashMap<&'static str, PathBuf> = HashMap::new();
        let mut completed_bytes: u64 = 0;

        for (role, asset_name) in plan {
            let Some(expected_sha) = digest_map.get(&asset_name).cloned() else {
                self.set_update_phase_error(format!(
                    "SHA256SUMS missing digest entry for {asset_name}"
                ));
                return;
            };
            let Some(asset_meta) = meta.assets.get(&asset_name).cloned() else {
                self.set_update_phase_error(format!(
                    "release {} missing asset {asset_name}",
                    meta.tag_name
                ));
                return;
            };
            if let Err(e) = validate_download_url(
                &asset_meta.download_url,
                &meta.tag_name,
                &asset_name,
                override_base.as_deref(),
            ) {
                self.set_update_phase_error(e.to_string());
                return;
            }

            let dest = release_dir.join(&asset_name);
            if let Err(e) = crate::store::verify_system_security_if_needed(&updates_dir)
                .and_then(|()| crate::store::verify_system_security_if_needed(&release_dir))
            {
                self.set_update_phase_error(format!(
                    "update staging security check failed before {asset_name}: {e}"
                ));
                return;
            }
            let mut reused = false;
            if dest.is_file() && crate::store::verify_system_security_if_needed(&dest).is_ok() {
                if let Ok(existing_sha) = sha256_file_async(dest.clone()).await {
                    if existing_sha == expected_sha {
                        reused = true;
                    }
                }
            }

            if !reused {
                {
                    let mut st = self.shared.update_state.lock().expect("update_state");
                    st.phase = UpdatePhase::Downloading;
                    st.active_asset = Some(asset_name.clone());
                }
                self.emit_update_status_changed();

                if let Err(e) = self
                    .download_asset_with_progress(
                        &asset_meta.download_url,
                        &dest,
                        completed_bytes,
                        allow_http,
                    )
                    .await
                {
                    self.set_update_phase_error(format!("failed downloading {asset_name}: {e}"));
                    return;
                }

                if *self.shared.shutdown.borrow() {
                    self.set_update_phase_error("update aborted: node shutting down".to_string());
                    return;
                }

                {
                    let mut st = self.shared.update_state.lock().expect("update_state");
                    st.phase = UpdatePhase::Verifying;
                    st.active_asset = Some(asset_name.clone());
                }
                self.emit_update_status_changed();

                if let Err(e) = crate::store::verify_system_security_if_needed(&dest) {
                    let _ = std::fs::remove_file(&dest);
                    self.set_update_phase_error(format!(
                        "downloaded asset {asset_name} failed security verification: {e}"
                    ));
                    return;
                }

                let actual_sha = match sha256_file_async(dest.clone()).await {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = std::fs::remove_file(&dest);
                        self.set_update_phase_error(e);
                        return;
                    }
                };
                if actual_sha != expected_sha {
                    let _ = std::fs::remove_file(&dest);
                    self.set_update_phase_error(format!(
                        "SHA-256 mismatch for {asset_name} (expected {expected_sha}, got {actual_sha})"
                    ));
                    return;
                }
            }

            completed_bytes = completed_bytes.saturating_add(asset_meta.size);
            {
                let mut st = self.shared.update_state.lock().expect("update_state");
                st.bytes_downloaded = completed_bytes;
            }
            self.emit_update_status_changed();
            downloaded_paths.insert(role, dest);
        }

        let Some(daemon_download) = downloaded_paths.get("daemon").cloned() else {
            self.set_update_phase_error("missing verified daemon binary after download".into());
            return;
        };

        if *self.shared.shutdown.borrow() {
            self.set_update_phase_error("update aborted: node shutting down".to_string());
            return;
        }

        // Install companions & optional desktop shell before hot-swapping daemon.
        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            st.phase = UpdatePhase::Installing;
            st.active_asset = Some(spec.daemon_asset.to_string());
        }
        self.emit_update_status_changed();

        #[cfg(target_os = "macos")]
        let macos_bundle_root = std::env::current_exe()
            .ok()
            .as_deref()
            .and_then(detect_macos_daemon_bundle_root);

        #[cfg(target_os = "macos")]
        let mut macos_cli_staged: Option<PathBuf> = None;
        #[cfg(target_os = "macos")]
        let mut macos_viewer_staged: Option<PathBuf> = None;

        if let Some(cli_src) = downloaded_paths.get("cli") {
            if let Err(e) = crate::store::verify_system_security_if_needed(cli_src) {
                self.set_update_phase_error(format!(
                    "cli binary failed staging security verification: {e}"
                ));
                return;
            }
            #[cfg(target_os = "macos")]
            if macos_bundle_root.is_some() {
                macos_cli_staged = Some(cli_src.clone());
            } else {
                deploy_companion_binary(cli_src, "tetherly-cli");
            }
            #[cfg(not(target_os = "macos"))]
            deploy_companion_binary(cli_src, "tetherly-cli");
        }
        if let Some(viewer_src) = downloaded_paths.get("viewer") {
            if let Err(e) = crate::store::verify_system_security_if_needed(viewer_src) {
                self.set_update_phase_error(format!(
                    "viewer binary failed staging security verification: {e}"
                ));
                return;
            }
            #[cfg(target_os = "macos")]
            if macos_bundle_root.is_some() {
                macos_viewer_staged = Some(viewer_src.clone());
            } else {
                deploy_companion_binary(viewer_src, "tetherly-viewer");
            }
            #[cfg(not(target_os = "macos"))]
            deploy_companion_binary(viewer_src, "tetherly-viewer");
        }

        if let Some(shell_src) = downloaded_paths.get("shell") {
            if let Err(e) = crate::store::verify_system_security_if_needed(&updates_dir)
                .and_then(|()| crate::store::verify_system_security_if_needed(shell_src))
            {
                self.set_update_phase_error(format!(
                    "desktop installer failed staging security verification: {e}"
                ));
                return;
            }
            if let Err(e) = install_desktop_shell_bundle(
                shell_src,
                spec.shell_ext,
                &meta.tag_name,
                &updates_dir,
            )
            .await
            {
                self.set_update_phase_error(e);
                return;
            }
        }

        // Stage the verified daemon binary directly inside `updates_dir` (canonical root required by restart_daemon).
        if let Err(e) = crate::store::verify_system_security_if_needed(&updates_dir)
            .and_then(|()| crate::store::verify_system_security_if_needed(&daemon_download))
        {
            self.set_update_phase_error(format!(
                "daemon staging security verification failed: {e}"
            ));
            return;
        }
        let ext = if cfg!(windows) { ".exe" } else { "" };
        let staged_daemon = updates_dir.join(format!("tetherly-{}{}", meta.tag_name, ext));
        let staged_tmp = updates_dir.join(format!("tetherly-{}.staged.tmp", meta.tag_name));
        let daemon_download_bg = daemon_download.clone();
        let staged_tmp_bg = staged_tmp.clone();
        let staged_daemon_bg = staged_daemon.clone();
        let stage_res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let _ = std::fs::remove_file(&staged_tmp_bg);
            std::fs::copy(&daemon_download_bg, &staged_tmp_bg).map_err(|e| {
                let _ = std::fs::remove_file(&staged_tmp_bg);
                format!("failed staging daemon binary: {e}")
            })?;
            if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&staged_tmp_bg) {
                let _ = f.sync_all();
                drop(f);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &staged_tmp_bg,
                    std::fs::Permissions::from_mode(0o755),
                );
            }
            std::fs::rename(&staged_tmp_bg, &staged_daemon_bg).map_err(|e| {
                let _ = std::fs::remove_file(&staged_tmp_bg);
                format!("failed finalizing staged daemon binary: {e}")
            })?;
            crate::store::verify_system_security_if_needed(&staged_daemon_bg).map_err(|e| {
                let _ = std::fs::remove_file(&staged_daemon_bg);
                format!("staged daemon binary failed security verification: {e}")
            })?;
            Ok(())
        })
        .await
        .map_err(|e| format!("daemon staging worker panicked: {e}"))
        .and_then(|r| r);
        if let Err(e) = stage_res {
            self.set_update_phase_error(e);
            return;
        }

        #[cfg(target_os = "macos")]
        if let Some(bundle_root) = macos_bundle_root {
            let backup_app = match stage_and_swap_macos_daemon_bundle(
                &bundle_root,
                &staged_daemon,
                macos_cli_staged.as_deref(),
                macos_viewer_staged.as_deref(),
                &meta.tag_name,
            )
            .await
            {
                Ok(backup) => backup,
                Err(e) => {
                    let _ = tokio::fs::remove_file(&staged_daemon).await;
                    self.set_update_phase_error(format!("failed updating macOS app bundle: {e}"));
                    return;
                }
            };
            let _ = tokio::fs::remove_file(&staged_daemon).await;
            {
                let mut st = self.shared.update_state.lock().expect("update_state");
                st.phase = UpdatePhase::Restarting;
                st.active_asset = None;
                st.last_error = None;
            }
            self.emit_update_status_changed();
            tokio::time::sleep(Duration::from_millis(150)).await;
            let relaunch_exe = bundle_root.join("Contents").join("MacOS").join("Tetherly");
            let node_bg = self.clone_handle();
            let relaunch_bg = relaunch_exe.clone();
            let restart_res = tokio::task::spawn_blocking(move || {
                node_bg.restart_daemon_with_exe(&relaunch_bg, Some(300))
            })
            .await
            .map_err(|e| format!("bundle restart worker panicked: {e}"))
            .and_then(|r| r);
            if let Err(e) = restart_res {
                let mut err_msg = format!("failed triggering bundle restart: {e}");
                let bundle_bg = bundle_root.clone();
                let backup_bg = backup_app.clone();
                let rollback_res = tokio::task::spawn_blocking(move || {
                    if bundle_bg.exists() {
                        let failed_tmp =
                            bundle_bg.with_extension(format!("app.failed.{}", std::process::id()));
                        let _ = std::fs::remove_dir_all(&failed_tmp);
                        std::fs::rename(&bundle_bg, &failed_tmp)?;
                        match std::fs::rename(&backup_bg, &bundle_bg) {
                            Ok(()) => {
                                let _ = std::fs::remove_dir_all(&failed_tmp);
                                Ok(())
                            }
                            Err(rb_err) => {
                                let _ = std::fs::rename(&failed_tmp, &bundle_bg);
                                Err(rb_err)
                            }
                        }
                    } else {
                        std::fs::rename(&backup_bg, &bundle_bg)
                    }
                })
                .await;
                match rollback_res {
                    Ok(Ok(())) => {}
                    Ok(Err(rb_err)) => {
                        err_msg = format!("{err_msg}; rollback failed: {rb_err}");
                    }
                    Err(join_err) => {
                        err_msg = format!("{err_msg}; rollback worker panicked: {join_err}");
                    }
                }
                self.set_update_phase_error(err_msg);
            } else {
                info!(
                    tag = %meta.tag_name,
                    backup = %backup_app.display(),
                    "self-update macOS bundle hot-restart scheduled"
                );
            }
            return;
        }

        if *self.shared.shutdown.borrow() {
            self.set_update_phase_error("update aborted: node shutting down".to_string());
            return;
        }

        {
            let mut st = self.shared.update_state.lock().expect("update_state");
            st.phase = UpdatePhase::Restarting;
            st.active_asset = None;
            st.last_error = None;
        }
        self.emit_update_status_changed();
        // Give SSE / UI subscribers a brief moment to flush the Restarting event.
        tokio::time::sleep(Duration::from_millis(150)).await;

        let staged_str = staged_daemon.to_string_lossy().into_owned();
        let node_bg = self.clone_handle();
        let restart_res = tokio::task::spawn_blocking(move || {
            node_bg.restart_daemon(Some(&staged_str), Some(300))
        })
        .await
        .map_err(|e| format!("atomic restart worker panicked: {e}"))
        .and_then(|r| r);
        if let Err(e) = restart_res {
            self.set_update_phase_error(format!("failed triggering atomic restart: {e}"));
        } else {
            info!(tag = %meta.tag_name, "self-update hot-restart scheduled");
        }
    }

    async fn download_asset_with_progress(
        &self,
        url: &str,
        dest: &Path,
        base_bytes: u64,
        allow_http_loopback: bool,
    ) -> Result<(), String> {
        let proxy = if url.starts_with("http://127.0.0.1:") || url.starts_with("http://[::1]:") {
            None
        } else {
            resolve_proxy_for_system_curl()
        };
        match self
            .download_asset_once(url, dest, base_bytes, allow_http_loopback, proxy.as_deref())
            .await
        {
            Ok(()) => Ok(()),
            Err((code, err))
                if proxy.is_some()
                    && curl_retryable_with_direct(code)
                    && !*self.shared.shutdown.borrow() =>
            {
                debug!(%url, %err, "asset download via proxy failed; retrying direct");
                self.download_asset_once(url, dest, base_bytes, allow_http_loopback, None)
                    .await
                    .map_err(|(_, e)| e)
            }
            Err((_, err)) => Err(err),
        }
    }

    async fn download_asset_once(
        &self,
        url: &str,
        dest: &Path,
        base_bytes: u64,
        allow_http_loopback: bool,
        proxy: Option<&str>,
    ) -> Result<(), (Option<i32>, String)> {
        let part_path = append_part_extension(dest);
        if std::fs::symlink_metadata(&part_path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err((None, "refusing symlinked download part file".to_string()));
        }
        #[cfg(windows)]
        if crate::store::is_windows_reparse_point(&part_path).unwrap_or(false) {
            return Err((
                None,
                "refusing reparse point download part file".to_string(),
            ));
        }
        let _ = std::fs::remove_file(&part_path);
        let mut stop = self.shared.shutdown.subscribe();
        if *stop.borrow() {
            return Err((None, "update aborted: node shutting down".to_string()));
        }
        let mut part_guard = PartFileGuard::new(&part_path);

        let mut cmd = Command::new(system_curl_path());
        cmd.kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let proto_rule = if allow_http_loopback {
            "=http,https"
        } else {
            "=https"
        };
        cmd.args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-redirs",
            "5",
            "--proto",
            proto_rule,
            "--proto-redir",
            proto_rule,
            "--connect-timeout",
            "15",
            "--max-time",
            &CURL_BINARY_MAX_SECS.to_string(),
            "--max-filesize",
            &MAX_ASSET_BYTES.to_string(),
            "-H",
            &format!("User-Agent: Tetherly/{}", env!("CARGO_PKG_VERSION")),
        ]);
        if let Some(p) = proxy {
            cmd.args(["--proxy", p]);
        }
        cmd.arg("-o").arg(&part_path).arg("--").arg(url);

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| (None, format!("spawn curl download: {e}")))?;
        let stderr_task = child.stderr.take().map(|mut pipe| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let _ = tokio::io::AsyncReadExt::read_to_end(&mut pipe, &mut buf).await;
                buf
            })
        });

        let monitor_node = self.clone_handle();
        let monitor_part = part_path.clone();
        let (stop_tx, mut stop_rx) = tokio::sync::oneshot::channel::<()>();
        let monitor = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = interval.tick() => {
                        if let Ok(meta) = tokio::fs::metadata(&monitor_part).await {
                            let total = base_bytes.saturating_add(meta.len());
                            let changed = {
                                let mut st = monitor_node.shared.update_state.lock().expect("update_state");
                                if total > st.bytes_downloaded {
                                    st.bytes_downloaded = total;
                                    true
                                } else {
                                    false
                                }
                            };
                            if changed {
                                monitor_node.emit_update_status_changed();
                            }
                        }
                    }
                }
            }
        });

        let monitor_guard = MonitorStopGuard {
            stop_tx: Some(stop_tx),
            abort: Some(monitor.abort_handle()),
        };

        let wait_res = tokio::select! {
            biased;
            _ = super::wait_for_shutdown(&mut stop) => {
                let _ = child.kill().await;
                Err("update aborted: node shutting down".to_string())
            }
            status = child.wait() => Ok(status),
        };
        monitor_guard.finish(monitor).await;

        let status = match wait_res {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                if let Some(t) = stderr_task {
                    t.abort();
                }
                part_guard.cleanup_async().await;
                return Err((None, format!("wait curl download: {e}")));
            }
            Err(abort_msg) => {
                if let Some(t) = stderr_task {
                    t.abort();
                }
                part_guard.cleanup_async().await;
                return Err((None, abort_msg));
            }
        };
        let stderr_bytes = match stderr_task {
            Some(t) => t.await.unwrap_or_default(),
            None => Vec::new(),
        };
        if !status.success() {
            let stderr = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
            let code = status.code();
            part_guard.cleanup_async().await;
            return Err((
                code,
                if stderr.is_empty() {
                    format!("curl exited with {:?}", code)
                } else {
                    stderr
                },
            ));
        }

        if let Err(e) = std::fs::rename(&part_path, dest) {
            return Err((None, format!("finalize downloaded asset: {e}")));
        }
        part_guard.defuse();
        Ok(())
    }

    pub(super) fn spawn_updater(&self) {
        if std::env::var("TETHERLY_DISABLE_AUTO_UPDATE").as_deref() == Ok("1") {
            return;
        }
        if self.shared.cfg.loopback_only && base_url_override().is_none() {
            return;
        }
        let node = self.clone_handle();
        let notify = self.shared.update_notify.clone();
        tokio::spawn(async move {
            let mut stop = node.shared.shutdown.subscribe();

            // Wait briefly after startup before first check so listeners settle.
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() { return; }
                }
                _ = tokio::time::sleep(UPDATE_CHECK_MIN_STARTUP_DELAY) => {}
                _ = notify.notified() => {}
            }

            loop {
                if *stop.borrow() {
                    break;
                }
                let cfg = node
                    .shared
                    .update_config
                    .lock()
                    .expect("update_config")
                    .clone();
                if !cfg.auto_check {
                    tokio::select! {
                        _ = stop.changed() => {
                            if *stop.borrow() { break; }
                        }
                        _ = notify.notified() => {}
                    }
                    continue;
                }

                if let Ok(status) = node.check_for_update(None).await {
                    if cfg.auto_install && status.update_available && status.can_self_update {
                        if node.is_busy_for_auto_update() {
                            {
                                let mut st = node.shared.update_state.lock().expect("update_state");
                                if !st.in_flight {
                                    st.phase = UpdatePhase::Deferred;
                                }
                            }
                            node.emit_update_status_changed();
                            tokio::select! {
                                _ = stop.changed() => {
                                    if *stop.borrow() { break; }
                                }
                                _ = tokio::time::sleep(UPDATE_DEFERRED_RECHECK_DELAY) => {
                                    continue;
                                }
                                _ = notify.notified() => {
                                    continue;
                                }
                            }
                        } else if !node
                            .shared
                            .update_state
                            .lock()
                            .expect("update_state")
                            .in_flight
                        {
                            if let Err(e) = node.start_update_apply(UpdateApplyRequest {
                                tag: status.latest_tag,
                                include_shell: Some(true),
                                force: Some(false),
                            }) {
                                warn!(%e, "background auto-update start refused");
                            }
                        }
                    }
                }

                let sleep_dur =
                    Duration::from_secs(clamp_update_check_interval_secs(cfg.check_interval_secs));
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() { break; }
                    }
                    _ = tokio::time::sleep(sleep_dur) => {}
                    _ = notify.notified() => {}
                }
            }
        });
    }
}

fn deploy_companion_binary(src: &Path, base_name: &str) {
    let exe_name = if cfg!(windows) {
        format!("{base_name}.exe")
    } else {
        base_name.to_string()
    };
    let mut target_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(cur_exe) = std::env::current_exe() {
        if let Some(parent) = cur_exe.parent() {
            target_dirs.push(parent.to_path_buf());
        }
    }
    #[cfg(windows)]
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let pf_tetherly = PathBuf::from(pf).join("Tetherly");
        if pf_tetherly.is_dir() && !target_dirs.iter().any(|d| d == &pf_tetherly) {
            target_dirs.push(pf_tetherly);
        }
    }

    for dir in target_dirs {
        if let Err(e) = crate::store::verify_system_security_if_needed(&dir) {
            warn!(
                dir = %dir.display(),
                %exe_name,
                %e,
                "skipping companion binary deploy in untrusted directory"
            );
            continue;
        }
        if let Err(e) = deploy_companion_to_dir(src, &dir, &exe_name) {
            warn!(dir = %dir.display(), %exe_name, %e, "companion binary deploy failed");
        }
    }
}

fn deploy_companion_to_dir(src: &Path, dir: &Path, exe_name: &str) -> Result<(), String> {
    deploy_companion_to_dir_with_rename(src, dir, exe_name, |from, to| std::fs::rename(from, to))
}

fn deploy_companion_to_dir_with_rename<F>(
    src: &Path,
    dir: &Path,
    exe_name: &str,
    mut rename_fn: F,
) -> Result<(), String>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let dest = dir.join(exe_name);
    let tmp = dir.join(format!("{exe_name}.new.tmp"));
    let _ = std::fs::remove_file(&tmp);

    // 1. Copy and fsync into `.new.tmp` BEFORE moving the live binary aside.
    std::fs::copy(src, &tmp).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("copy companion binary to {}: {e}", tmp.display())
    })?;
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&tmp) {
        let _ = f.sync_all();
        drop(f);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }

    // 2. Move the existing live binary to `.old.<ts>` only after staging succeeded.
    let backup = if dest.is_file() {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let backup_path = dir.join(format!("{exe_name}.old.{ts}"));
        if let Err(e) = rename_fn(&dest, &backup_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("backup existing {exe_name}: {e}"));
        }
        Some(backup_path)
    } else {
        None
    };

    // 3. Place `.new.tmp` into `dest`, rolling back `.old.<ts>` on failure.
    if let Err(e) = rename_fn(&tmp, &dest) {
        let _ = std::fs::remove_file(&tmp);
        if let Some(ref backup_path) = backup {
            let _ = std::fs::rename(backup_path, &dest);
        }
        return Err(format!("place companion binary {exe_name}: {e}"));
    }

    // 4. Prune prior `.old.*` backups after successful placement.
    let backup_prefix = format!("{exe_name}.old.");
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if backup.as_ref().is_some_and(|cur| cur == &entry_path) {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_symlink()) {
                continue;
            }
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(&backup_prefix) {
                let _ = std::fs::remove_file(entry_path);
            }
        }
    }
    Ok(())
}

fn can_install_desktop_shell(kind: Option<ShellInstallerKind>) -> bool {
    match kind {
        Some(ShellInstallerKind::WindowsMsi) => {
            #[cfg(windows)]
            {
                let pf_exists = std::env::var_os("ProgramFiles")
                    .map(|p| {
                        PathBuf::from(p)
                            .join("Tetherly")
                            .join("tetherly-shell.exe")
                            .is_file()
                    })
                    .unwrap_or(false);
                pf_exists && (crate::cred::process_runs_as_local_system() || is_dir_writable_pf())
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
        Some(ShellInstallerKind::MacosDmg) => {
            #[cfg(target_os = "macos")]
            {
                let app = Path::new(MACOS_SHELL_APP_PATH);
                if !app.is_dir() {
                    return false;
                }
                if read_macos_bundle_id(app).as_deref() != Some(MACOS_SHELL_BUNDLE_ID) {
                    return false;
                }
                let probe = app.join(".tetherly-write-probe");
                if std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .open(&probe)
                    .is_ok()
                {
                    let _ = std::fs::remove_file(&probe);
                    true
                } else {
                    false
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                false
            }
        }
        None => false,
    }
}

#[cfg(windows)]
fn is_dir_writable_pf() -> bool {
    let Some(pf) = std::env::var_os("ProgramFiles") else {
        return false;
    };
    let dir = PathBuf::from(pf).join("Tetherly");
    let probe = dir.join(format!(".tetherly-write-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

async fn install_desktop_shell_bundle(
    installer_path: &Path,
    kind: Option<ShellInstallerKind>,
    tag: &str,
    updates_dir: &Path,
) -> Result<(), String> {
    match kind {
        Some(ShellInstallerKind::WindowsMsi) => {
            #[cfg(windows)]
            {
                return install_windows_shell_msi(installer_path, tag, updates_dir).await;
            }
            #[cfg(not(windows))]
            {
                let _ = (installer_path, tag, updates_dir);
                Ok(())
            }
        }
        Some(ShellInstallerKind::MacosDmg) => {
            #[cfg(target_os = "macos")]
            {
                return install_macos_shell_dmg(installer_path, tag, updates_dir).await;
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (installer_path, tag, updates_dir);
                Ok(())
            }
        }
        None => Ok(()),
    }
}

/// Strip Windows `\\?\` / `\\?\UNC\` extended-length path prefixes so Win32 tools such as `msiexec.exe`
/// can open staged installers and write verbose logs when `updates_dir` was canonicalized.
#[cfg(any(windows, test))]
fn strip_win_verbatim_prefix(raw: &str) -> String {
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc_rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

#[cfg(windows)]
fn is_tetherly_shell_candidate_name(name: &str) -> bool {
    if name.eq_ignore_ascii_case("tetherly-shell.exe") {
        return true;
    }
    let upper = name.to_ascii_uppercase();
    if let Some(mid) = upper
        .strip_prefix("TETHER~")
        .and_then(|s| s.strip_suffix(".EXE"))
    {
        return !mid.is_empty() && mid.chars().all(|c| c.is_ascii_digit());
    }
    false
}

#[cfg(windows)]
fn known_tetherly_shell_install_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(var) {
            let p = PathBuf::from(root).join("Tetherly");
            if let Ok(canon) = std::fs::canonicalize(&p) {
                dirs.push(canon);
            }
        }
    }
    if let Some(local) = std::env::var_os("LocalAppData") {
        let local_root = PathBuf::from(local);
        for candidate in [
            local_root.join("Tetherly"),
            local_root.join("Programs").join("Tetherly"),
        ] {
            if let Ok(canon) = std::fs::canonicalize(&candidate) {
                dirs.push(canon);
            }
        }
    }
    if let Ok(cur_exe) = std::env::current_exe() {
        if let Some(parent) = cur_exe.parent() {
            if let Ok(canon) = std::fs::canonicalize(parent) {
                dirs.push(canon);
            }
        }
    }
    dirs
}

#[cfg(windows)]
fn bytes_contain_utf16le_subslice(haystack: &[u8], ascii: &str) -> bool {
    let pat: Vec<u8> = ascii.bytes().flat_map(|b| [b, 0u8]).collect();
    !pat.is_empty() && haystack.windows(pat.len()).any(|w| w == pat.as_slice())
}

#[cfg(windows)]
fn has_tetherly_pe_product_metadata(path: &Path) -> bool {
    const MAX_SCAN_BYTES: usize = 16 * 1024 * 1024;
    const CHUNK_SIZE: usize = 128 * 1024;
    const OVERLAP: usize = 64;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = Vec::with_capacity(CHUNK_SIZE + OVERLAP);
    let mut chunk = vec![0u8; CHUNK_SIZE];
    let mut scanned = 0usize;
    let mut saw_tetherly = false;
    let mut saw_shell_meta = false;
    while scanned < MAX_SCAN_BYTES {
        let n = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return false,
        };
        scanned += n;
        let carry_start = buf.len().saturating_sub(OVERLAP);
        let mut window = Vec::with_capacity((buf.len() - carry_start) + n);
        window.extend_from_slice(&buf[carry_start..]);
        window.extend_from_slice(&chunk[..n]);
        if bytes_contain_utf16le_subslice(&window, "Tetherly") {
            saw_tetherly = true;
        }
        if bytes_contain_utf16le_subslice(&window, "tetherly-shell")
            || bytes_contain_utf16le_subslice(&window, "ProductName")
            || bytes_contain_utf16le_subslice(&window, "OriginalFilename")
        {
            saw_shell_meta = true;
        }
        if saw_tetherly && saw_shell_meta {
            return true;
        }
        buf.clear();
        let keep_from = window.len().saturating_sub(OVERLAP);
        buf.extend_from_slice(&window[keep_from..]);
    }
    false
}

#[cfg(windows)]
fn is_verified_tetherly_shell_binary(exe_path: &Path) -> bool {
    if std::fs::symlink_metadata(exe_path).is_ok_and(|m| m.file_type().is_symlink())
        || crate::store::is_windows_reparse_point(exe_path).unwrap_or(true)
    {
        return false;
    }
    let Ok(canonical) = std::fs::canonicalize(exe_path) else {
        return false;
    };
    let Some(fname) = canonical.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if !fname.eq_ignore_ascii_case("tetherly-shell.exe") {
        return false;
    }
    if canonical.parent().is_some_and(|parent| {
        known_tetherly_shell_install_dirs()
            .into_iter()
            .any(|known| known == parent)
    }) {
        return true;
    }
    has_tetherly_pe_product_metadata(&canonical)
}

#[cfg(windows)]
fn stop_verified_windows_shell_processes() -> bool {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return false;
    }
    struct SnapGuard(windows_sys::Win32::Foundation::HANDLE);
    impl Drop for SnapGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _snap_guard = SnapGuard(snap);

    let self_pid = std::process::id();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    if unsafe { Process32FirstW(snap, &mut entry) } == 0 {
        return false;
    }

    let mut terminated_any = false;
    loop {
        if entry.th32ProcessID != 0 && entry.th32ProcessID != self_pid {
            let nul_pos = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let short_or_long_name = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);
            if is_tetherly_shell_candidate_name(&short_or_long_name) {
                let handle = unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                        0,
                        entry.th32ProcessID,
                    )
                };
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    let mut path_buf = vec![0u16; 4096];
                    let mut path_len = path_buf.len() as u32;
                    let ok_path = unsafe {
                        QueryFullProcessImageNameW(handle, 0, path_buf.as_mut_ptr(), &mut path_len)
                    };
                    if ok_path != 0 && path_len > 0 {
                        let exe_path = PathBuf::from(std::ffi::OsString::from_wide(
                            &path_buf[..path_len as usize],
                        ));
                        if is_verified_tetherly_shell_binary(&exe_path) {
                            if unsafe { TerminateProcess(handle, 1) } != 0 {
                                unsafe {
                                    let _ = WaitForSingleObject(handle, 3000);
                                }
                                terminated_any = true;
                            }
                        } else {
                            warn!(
                                pid = entry.th32ProcessID,
                                path = %exe_path.display(),
                                "refusing to terminate unverified TETHER~1/shell candidate process"
                            );
                        }
                    }
                    unsafe {
                        let _ = CloseHandle(handle);
                    }
                }
            }
        }
        entry.szExeFile.fill(0);
        if unsafe { Process32NextW(snap, &mut entry) } == 0 {
            break;
        }
    }
    terminated_any
}

#[cfg(windows)]
fn relaunch_windows_shell() {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let shell_exe = PathBuf::from(pf)
            .join("Tetherly")
            .join("tetherly-shell.exe");
        if shell_exe.is_file() {
            let shell_str = shell_exe.to_string_lossy().into_owned();
            let line = format!("{} --minimized", crate::platform::quote_win_arg(&shell_str));
            if crate::cred::process_runs_as_local_system() {
                if let Ok(child) = crate::platform::spawn_as_console_user(&shell_str, &line, &[]) {
                    unsafe {
                        windows_sys::Win32::Foundation::CloseHandle(child.thread);
                        windows_sys::Win32::Foundation::CloseHandle(child.process);
                    }
                }
            } else {
                use std::os::windows::process::CommandExt;
                let mut c = std::process::Command::new(&shell_exe);
                c.arg("--minimized").creation_flags(CREATE_NO_WINDOW);
                let _ = c.spawn();
            }
        }
    }
}

#[cfg(windows)]
async fn install_windows_shell_msi(
    msi_src: &Path,
    tag: &str,
    updates_dir: &Path,
) -> Result<(), String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let was_shell_running = tokio::task::spawn_blocking(stop_verified_windows_shell_processes)
        .await
        .unwrap_or(false);
    let mut relaunch_guard = ShellRelaunchGuard::new(was_shell_running, relaunch_windows_shell);
    if was_shell_running {
        tokio::time::sleep(Duration::from_millis(350)).await;
    }

    let msi_src_bg = msi_src.to_path_buf();
    let updates_dir_bg = updates_dir.to_path_buf();
    let staged_msi = updates_dir.join(format!("tetherly-shell-{tag}.msi"));
    let log_path = updates_dir.join(format!("tetherly-shell-{tag}.msi.log"));
    let staged_msi_bg = staged_msi.clone();
    let log_path_bg = log_path.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        crate::store::verify_system_security_if_needed(&updates_dir_bg)
            .and_then(|()| crate::store::verify_system_security_if_needed(&msi_src_bg))
            .map_err(|e| format!("msi staging security check failed: {e}"))?;

        for p in [&staged_msi_bg, &log_path_bg] {
            if let Ok(meta) = std::fs::symlink_metadata(p) {
                if meta.file_type().is_symlink()
                    || crate::store::is_windows_reparse_point(p).unwrap_or(false)
                {
                    return Err(format!("refusing symlink/reparse msi path {}", p.display()));
                }
                let _ = std::fs::remove_file(p);
            }
        }
        std::fs::copy(&msi_src_bg, &staged_msi_bg)
            .map_err(|e| format!("copy staged msi failed: {e}"))?;
        crate::store::verify_system_security_if_needed(&staged_msi_bg)
            .map_err(|e| format!("staged msi security check failed: {e}"))?;
        Ok(())
    })
    .await
    .map_err(|e| format!("msi staging worker panicked: {e}"))??;

    let staged_msi_arg = strip_win_verbatim_prefix(&staged_msi.to_string_lossy());
    let log_path_arg = strip_win_verbatim_prefix(&log_path.to_string_lossy());
    let msiexec =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32")
            .join("msiexec.exe");
    let mut cmd = Command::new(msiexec);
    cmd.kill_on_drop(true).creation_flags(CREATE_NO_WINDOW);
    cmd.arg("/i")
        .arg(&staged_msi_arg)
        .arg("/qn")
        .arg("/norestart")
        .arg("/l*v")
        .arg(&log_path_arg);

    let res = tokio::time::timeout(Duration::from_secs(180), cmd.output()).await;
    let _ = std::fs::remove_file(&staged_msi);

    let output = match res {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(format!("msiexec failed to launch: {e}")),
        Err(_) => return Err("msiexec timed out after 180s".into()),
    };
    let code = output.status.code().unwrap_or(-1);
    if code != 0 && code != 3010 {
        return Err(format!(
            "msiexec exited with code {code} (see {})",
            log_path.display()
        ));
    }

    relaunch_guard.trigger_now();
    Ok(())
}

fn append_part_extension(dest: &Path) -> PathBuf {
    let mut part_os = dest.as_os_str().to_os_string();
    part_os.push(".part");
    PathBuf::from(part_os)
}

#[cfg(target_os = "macos")]
fn relaunch_macos_shell() {
    let _ = std::process::Command::new("/usr/bin/open")
        .args(["-a", MACOS_SHELL_APP_PATH, "--args", "--minimized"])
        .spawn();
}

#[cfg(target_os = "macos")]
async fn install_macos_shell_dmg(
    dmg_path: &Path,
    tag: &str,
    updates_dir: &Path,
) -> Result<(), String> {
    let was_running = Command::new("/usr/bin/pgrep")
        .args(["-x", "tetherly-shell"])
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false);

    if was_running {
        let _ = Command::new("/usr/bin/pkill")
            .args(["-x", "tetherly-shell"])
            .output()
            .await;
    }
    let mut relaunch_guard = ShellRelaunchGuard::new(was_running, relaunch_macos_shell);
    if was_running {
        tokio::time::sleep(Duration::from_millis(350)).await;
    }

    let mut rand_bytes = [0u8; 8];
    let _ = getrandom::getrandom(&mut rand_bytes);
    let rand_hex = u64::from_le_bytes(rand_bytes);
    let mount_dir = updates_dir.join(format!(
        "dmg-mount-{tag}-{}-{rand_hex:016x}",
        std::process::id()
    ));
    std::fs::create_dir_all(&mount_dir)
        .map_err(|e| format!("create private dmg mountpoint failed: {e}"))?;
    let attach = Command::new("/usr/bin/hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount_dir)
        .arg(dmg_path)
        .output()
        .await
        .map_err(|e| format!("hdiutil attach failed: {e}"))?;
    if !attach.status.success() {
        let _ = std::fs::remove_dir_all(&mount_dir);
        return Err(format!(
            "hdiutil attach failed: {}",
            String::from_utf8_lossy(&attach.stderr).trim()
        ));
    }

    let copy_result: Result<(), String> = async {
        let src_app = mount_dir.join("Tetherly.app");
        if !src_app.is_dir() {
            return Err("Tetherly.app not found inside dmg".into());
        }
        let src_bundle_id = read_macos_bundle_id(&src_app);
        if src_bundle_id.as_deref() != Some(MACOS_SHELL_BUNDLE_ID) {
            return Err(format!(
                "refusing dmg app with unexpected bundle id: {:?}",
                src_bundle_id
            ));
        }

        let target_app = PathBuf::from(MACOS_SHELL_APP_PATH);
        if target_app.exists() {
            let target_id = read_macos_bundle_id(&target_app);
            if target_id.as_deref() != Some(MACOS_SHELL_BUNDLE_ID) {
                return Err(format!(
                    "refusing to overwrite {} with bundle id {:?}",
                    target_app.display(),
                    target_id
                ));
            }
        }
        let staged_app = PathBuf::from(format!("{MACOS_SHELL_APP_PATH}.new.{tag}"));
        let backup_app =
            PathBuf::from(format!("{MACOS_SHELL_APP_PATH}.old.{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staged_app);
        let _ = std::fs::remove_dir_all(&backup_app);

        let cp = Command::new("/usr/bin/ditto")
            .arg(&src_app)
            .arg(&staged_app)
            .output()
            .await
            .map_err(|e| format!("ditto Tetherly Client.app failed: {e}"))?;
        if !cp.status.success() {
            let _ = std::fs::remove_dir_all(&staged_app);
            return Err(format!(
                "ditto failed: {}",
                String::from_utf8_lossy(&cp.stderr).trim()
            ));
        }
        if target_app.exists() {
            std::fs::rename(&target_app, &backup_app)
                .map_err(|e| format!("backup existing Tetherly Client.app failed: {e}"))?;
        }
        if let Err(e) = std::fs::rename(&staged_app, &target_app) {
            if backup_app.exists() {
                let _ = std::fs::rename(&backup_app, &target_app);
            }
            return Err(format!("swap Tetherly Client.app failed: {e}"));
        }
        let _ = std::fs::remove_dir_all(&backup_app);
        Ok(())
    }
    .await;

    let _ = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-force"])
        .arg(&mount_dir)
        .output()
        .await;
    let _ = std::fs::remove_dir_all(&mount_dir);
    copy_result?;

    let _ = Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine", MACOS_SHELL_APP_PATH])
        .output()
        .await;
    let _ = Command::new("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister")
        .args(["-f", MACOS_SHELL_APP_PATH])
        .output()
        .await;

    if was_running {
        relaunch_guard.disarm();
        let _ = Command::new("/usr/bin/open")
            .args(["-a", MACOS_SHELL_APP_PATH, "--args", "--minimized"])
            .output()
            .await;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
async fn stage_and_swap_macos_daemon_bundle(
    bundle_root: &Path,
    staged_daemon: &Path,
    cli_src: Option<&Path>,
    viewer_src: Option<&Path>,
    tag: &str,
) -> Result<PathBuf, String> {
    let bundle_parent = bundle_root
        .parent()
        .ok_or_else(|| "daemon bundle has no parent directory".to_string())?;
    let bundle_name = bundle_root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "invalid daemon bundle directory name".to_string())?;
    let pid = std::process::id();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let staged_app = bundle_parent.join(format!("{bundle_name}.new.{tag}-{pid}"));
    let backup_app = bundle_parent.join(format!("{bundle_name}.old.{timestamp}"));
    let _ = std::fs::remove_dir_all(&staged_app);
    if backup_app.exists() {
        let _ = std::fs::remove_dir_all(&backup_app);
    }

    let cp = Command::new("/usr/bin/ditto")
        .arg(bundle_root)
        .arg(&staged_app)
        .output()
        .await
        .map_err(|e| format!("ditto daemon bundle failed: {e}"))?;
    if !cp.status.success() {
        let _ = std::fs::remove_dir_all(&staged_app);
        return Err(format!(
            "ditto daemon bundle failed: {}",
            String::from_utf8_lossy(&cp.stderr).trim()
        ));
    }

    let stage_res: Result<(), String> = async {
        let macos_dir = staged_app.join("Contents").join("MacOS");
        let daemon_dst = macos_dir.join("Tetherly");
        let viewer_dst = macos_dir.join("tetherly-viewer");
        let cli_dst = macos_dir.join("tetherly-cli");
        let plist_path = staged_app.join("Contents").join("Info.plist");

        let staged_daemon_bg = staged_daemon.to_path_buf();
        let daemon_dst_bg = daemon_dst.clone();
        let viewer_src_bg = viewer_src.map(Path::to_path_buf);
        let viewer_dst_bg = viewer_dst.clone();
        let cli_src_bg = cli_src.map(Path::to_path_buf);
        let cli_dst_bg = cli_dst.clone();
        let plist_path_bg = plist_path.clone();
        let tag_bg = tag.to_string();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            use std::os::unix::fs::PermissionsExt;

            std::fs::copy(&staged_daemon_bg, &daemon_dst_bg)
                .map_err(|e| format!("copy daemon into staged bundle failed: {e}"))?;
            std::fs::set_permissions(&daemon_dst_bg, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("chmod daemon failed: {e}"))?;

            if let Some(v_src) = viewer_src_bg {
                std::fs::copy(&v_src, &viewer_dst_bg)
                    .map_err(|e| format!("copy viewer into staged bundle failed: {e}"))?;
                std::fs::set_permissions(&viewer_dst_bg, std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| format!("chmod viewer failed: {e}"))?;
            }

            if let Some(c_src) = cli_src_bg {
                if cli_dst_bg.exists() {
                    std::fs::copy(&c_src, &cli_dst_bg)
                        .map_err(|e| format!("copy cli into staged bundle failed: {e}"))?;
                    std::fs::set_permissions(&cli_dst_bg, std::fs::Permissions::from_mode(0o755))
                        .map_err(|e| format!("chmod cli failed: {e}"))?;
                }
            }

            if let Ok(xml) = std::fs::read_to_string(&plist_path_bg) {
                let ver = tag_bg.strip_prefix('v').unwrap_or(&tag_bg);
                if let Some(updated) = update_plist_short_version(&xml, ver) {
                    std::fs::write(&plist_path_bg, updated)
                        .map_err(|e| format!("update Info.plist version failed: {e}"))?;
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("macOS bundle copy worker panicked: {e}"))??;

        let _ = Command::new("/usr/bin/find")
            .arg(&staged_app)
            .args(["-name", ".DS_Store", "-delete"])
            .output()
            .await;

        let dr_rule = format!("designated => identifier \"{MACOS_DAEMON_BUNDLE_ID}\"");
        for (bin_path, bin_id, use_dr) in [
            (&daemon_dst, MACOS_DAEMON_BUNDLE_ID.to_string(), true),
            (
                &viewer_dst,
                format!("{MACOS_DAEMON_BUNDLE_ID}.viewer"),
                false,
            ),
            (&cli_dst, format!("{MACOS_DAEMON_BUNDLE_ID}.cli"), false),
        ] {
            if !bin_path.is_file() {
                continue;
            }
            let mut sign_cmd = Command::new("/usr/bin/codesign");
            sign_cmd.args(["-f", "-s", "-", "--identifier", &bin_id]);
            if use_dr {
                sign_cmd.arg(format!("-r={dr_rule}"));
            }
            sign_cmd.arg(bin_path);
            let out = sign_cmd
                .output()
                .await
                .map_err(|e| format!("codesign {} failed: {e}", bin_path.display()))?;
            if !out.status.success() {
                return Err(format!(
                    "codesign {} failed: {}",
                    bin_path.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }

        let sign_bundle = Command::new("/usr/bin/codesign")
            .args([
                "-f",
                "-s",
                "-",
                "--identifier",
                MACOS_DAEMON_BUNDLE_ID,
                &format!("-r={dr_rule}"),
            ])
            .arg(&staged_app)
            .output()
            .await
            .map_err(|e| format!("codesign staged app failed: {e}"))?;
        if !sign_bundle.status.success() {
            return Err(format!(
                "codesign staged app failed: {}",
                String::from_utf8_lossy(&sign_bundle.stderr).trim()
            ));
        }
        let mut preflight_cmd = Command::new(&daemon_dst);
        preflight_cmd
            .arg("--help")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(Duration::from_secs(5), preflight_cmd.output()).await {
            Ok(Ok(o)) if o.status.success() => {}
            Ok(Ok(o)) => {
                return Err(format!(
                    "staged macOS daemon failed preflight with status {:?}",
                    o.status.code()
                ));
            }
            Ok(Err(e)) => {
                return Err(format!("staged macOS daemon failed preflight launch: {e}"));
            }
            Err(_) => {
                return Err("staged macOS daemon preflight timed out after 5s".to_string());
            }
        }
        Ok(())
    }
    .await;
    if let Err(e) = stage_res {
        let _ = std::fs::remove_dir_all(&staged_app);
        return Err(e);
    }

    std::fs::rename(bundle_root, &backup_app)
        .map_err(|e| format!("backup daemon app failed: {e}"))?;
    if let Err(e) = std::fs::rename(&staged_app, bundle_root) {
        if backup_app.exists() {
            let _ = std::fs::rename(&backup_app, bundle_root);
        }
        let _ = std::fs::remove_dir_all(&staged_app);
        return Err(format!("swap staged daemon app failed: {e}"));
    }
    Ok(backup_app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static UPDATE_TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct EnvOverrideGuard {
        _guard: (),
    }

    impl EnvOverrideGuard {
        fn set(url: &str) -> Self {
            std::env::set_var("TETHERLY_UPDATE_BASE_URL", url);
            Self { _guard: () }
        }
    }

    impl Drop for EnvOverrideGuard {
        fn drop(&mut self) {
            std::env::remove_var("TETHERLY_UPDATE_BASE_URL");
        }
    }

    #[test]
    fn parse_semver_and_tag_validation() {
        assert_eq!(parse_semver("0.6.5"), Some((0, 6, 5)));
        assert_eq!(parse_semver("v1.12.0"), Some((1, 12, 0)));
        assert_eq!(parse_semver("01.2.3"), None);
        assert_eq!(parse_semver("1.2.3-rc1"), None);
        assert_eq!(parse_semver("1.2"), None);

        assert!(validate_release_tag("v0.6.6").is_ok());
        assert!(validate_release_tag("0.6.6").is_err());
        assert!(validate_release_tag("v0.6.6/../main").is_err());
    }

    #[test]
    fn validate_download_url_blocks_host_escape_and_traversal() {
        assert!(validate_download_url(
            "https://github.com/dengyie/tetherly/releases/download/v0.6.6/SHA256SUMS",
            "v0.6.6",
            "SHA256SUMS",
            None
        )
        .is_ok());
        assert!(validate_download_url(
            "https://evil.example.com/dengyie/tetherly/releases/download/v0.6.6/SHA256SUMS",
            "v0.6.6",
            "SHA256SUMS",
            None
        )
        .is_err());
        assert!(validate_download_url(
            "http://github.com/dengyie/tetherly/releases/download/v0.6.6/SHA256SUMS",
            "v0.6.6",
            "SHA256SUMS",
            None
        )
        .is_err());
        assert!(validate_download_url(
            "http://127.0.0.1:8080/download/v0.6.6/tetherly-windows-x86_64.exe",
            "v0.6.6",
            "tetherly-windows-x86_64.exe",
            Some("http://127.0.0.1:8080")
        )
        .is_ok());
    }

    #[test]
    fn parse_sha256sums_handles_ci_dot_slash_and_asterisk() {
        let txt = "\
53c1f3f166d21563d9556c81d64d1c3c71d8592a39454634b9391e83c82be140  ./tetherly-windows-x86_64.exe\n\
E865BDEFBE216604C3705DBA0CF4F0EF5B63C043B6ABE63D5B5A55BF60D789A5 *tetherly-cli-windows-x86_64.exe\n\
badline\n\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  ../escape.exe\n";
        let map = parse_sha256sums(txt).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("tetherly-windows-x86_64.exe").map(String::as_str),
            Some("53c1f3f166d21563d9556c81d64d1c3c71d8592a39454634b9391e83c82be140")
        );
        assert_eq!(
            map.get("tetherly-cli-windows-x86_64.exe")
                .map(String::as_str),
            Some("e865bdefbe216604c3705dba0cf4f0ef5b63c043b6abe63d5b5a55bf60d789a5")
        );
    }

    #[test]
    fn parse_win_proxy_server_handles_bare_and_per_scheme() {
        assert_eq!(
            parse_win_proxy_server("127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_win_proxy_server("http=127.0.0.1:8080;https=127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            parse_win_proxy_server("socks=127.0.0.1:1080").as_deref(),
            Some("http://127.0.0.1:1080")
        );
        assert_eq!(parse_win_proxy_server(""), None);
        assert_eq!(parse_win_proxy_server("bad proxy\nline"), None);
    }

    #[test]
    fn platform_spec_maps_ci_targets_and_rejects_unknown() {
        assert_eq!(
            platform_spec("windows", "x86_64").unwrap().daemon_asset,
            "tetherly-windows-x86_64.exe"
        );
        assert_eq!(
            platform_spec("macos", "aarch64").unwrap().viewer_asset,
            Some("tetherly-viewer-macos-arm64")
        );
        assert_eq!(
            platform_spec("linux", "x86_64").unwrap().daemon_asset,
            "tetherly-linux-x86_64"
        );
        assert!(platform_spec("freebsd", "riscv64").is_err());
    }

    #[tokio::test]
    async fn updater_check_and_etag_against_mock_server() {
        let _lock = UPDATE_TEST_ENV_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let srv = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if idx == 1
                    && req
                        .to_ascii_lowercase()
                        .contains("if-none-match: \"etag-v99\"")
                {
                    let resp = "HTTP/1.1 304 Not Modified\r\nETag: \"etag-v99\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let body = serde_json::json!({
                        "tag_name": "v99.0.0",
                        "html_url": "https://github.com/dengyie/tetherly/releases/tag/v99.0.0",
                        "published_at": "2026-12-10T00:00:00Z",
                        "body": "Test release notes",
                        "draft": false,
                        "prerelease": false,
                        "assets": []
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"etag-v99\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("updater-mock-check");
        let _env = EnvOverrideGuard::set(&base);
        let st1 = node.check_for_update(None).await.expect("first check");
        assert!(st1.update_available);
        assert_eq!(st1.latest_tag.as_deref(), Some("v99.0.0"));
        assert_eq!(st1.phase, UpdatePhase::Available);
        assert_eq!(st1.release_notes.as_deref(), Some("Test release notes"));

        let st2 = node.check_for_update(None).await.expect("second check 304");
        assert!(st2.update_available);
        assert_eq!(st2.latest_tag.as_deref(), Some("v99.0.0"));
        drop(_env);

        srv.await.unwrap();
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn updater_rejects_sha256_mismatch_and_downgrade() {
        let _lock = UPDATE_TEST_ENV_LOCK.lock().await;
        let spec = current_platform_spec().expect("supported test host");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let base_srv = base.clone();
        let daemon_asset = spec.daemon_asset.to_string();

        let srv = tokio::spawn(async move {
            // Serve up to 4 HTTP requests: 1) v99.0.0 release meta, 2) SHA256SUMS,
            // 3) daemon binary (tampered bytes), 4) v0.1.0 release meta.
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");

                let (status, ctype, body): (&str, &str, Vec<u8>) = if path == "/releases/latest" {
                    let json = serde_json::json!({
                        "tag_name": "v99.0.0",
                        "html_url": "https://github.com/dengyie/tetherly/releases/tag/v99.0.0",
                        "draft": false,
                        "prerelease": false,
                        "assets": [
                            {
                                "name": "SHA256SUMS",
                                "browser_download_url": format!("{base_srv}/download/v99.0.0/SHA256SUMS"),
                                "size": 120
                            },
                            {
                                "name": daemon_asset,
                                "browser_download_url": format!("{base_srv}/download/v99.0.0/{daemon_asset}"),
                                "size": 12
                            }
                        ]
                    })
                    .to_string();
                    ("200 OK", "application/json", json.into_bytes())
                } else if path == "/download/v99.0.0/SHA256SUMS" {
                    let expected_zero_sha = "0".repeat(64);
                    let txt = format!("{expected_zero_sha}  ./{daemon_asset}\n");
                    ("200 OK", "text/plain", txt.into_bytes())
                } else if path == format!("/download/v99.0.0/{daemon_asset}") {
                    (
                        "200 OK",
                        "application/octet-stream",
                        b"tampered-bin".to_vec(),
                    )
                } else if path == "/releases/tags/v0.1.0" {
                    let json = serde_json::json!({
                        "tag_name": "v0.1.0",
                        "html_url": "https://github.com/dengyie/tetherly/releases/tag/v0.1.0",
                        "draft": false,
                        "prerelease": false,
                        "assets": []
                    })
                    .to_string();
                    ("200 OK", "application/json", json.into_bytes())
                } else {
                    ("404 Not Found", "text/plain", b"not found".to_vec())
                };

                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            }
        });

        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("updater-tamper-downgrade");
        let _env = EnvOverrideGuard::set(&base);

        let started = node
            .start_update_apply(UpdateApplyRequest {
                tag: None,
                include_shell: Some(false),
                force: Some(false),
            })
            .unwrap();
        assert_eq!(started.phase, UpdatePhase::Checking);

        // Wait for apply task to reject tampered SHA-256.
        let mut final_err = None;
        for _ in 0..80 {
            let st = node.update_status_v1();
            if st.phase == UpdatePhase::Error {
                final_err = st.last_error;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let err_msg = final_err.expect("tampered asset must trigger Error phase");
        assert!(
            err_msg.contains("SHA-256 mismatch"),
            "unexpected error message: {err_msg}"
        );
        assert!(
            !dir.join("updates")
                .join("release-v99.0.0")
                .join(spec.daemon_asset)
                .exists(),
            "tampered binary must be deleted after verification failure"
        );

        // Wait until in_flight guard clears and verify downgrade refusal.
        for _ in 0..20 {
            if !node
                .shared
                .update_state
                .lock()
                .expect("update_state")
                .in_flight
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let _ = node
            .start_update_apply(UpdateApplyRequest {
                tag: Some("v0.1.0".into()),
                include_shell: Some(false),
                force: Some(false),
            })
            .unwrap();
        let mut downgrade_err = None;
        for _ in 0..80 {
            let st = node.update_status_v1();
            if st.phase == UpdatePhase::Error && st.last_error.as_deref() != Some(err_msg.as_str())
            {
                downgrade_err = st.last_error;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let d_msg = downgrade_err.expect("downgrade must trigger Error phase");
        assert!(
            d_msg.contains("refusing to downgrade"),
            "unexpected downgrade message: {d_msg}"
        );

        drop(_env);
        let _ = srv.await;
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn updater_v1_http_routes_work_with_client_write_token() {
        let _lock = UPDATE_TEST_ENV_LOCK.lock().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{mock_port}");
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = serde_json::json!({
                    "tag_name": "v88.1.2",
                    "html_url": "https://github.com/dengyie/tetherly/releases/tag/v88.1.2",
                    "draft": false,
                    "prerelease": false,
                    "assets": []
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("updater-v1-http-client-token");
        let ui_port = node.spawn_ui().await.expect("spawn_ui");
        let client_tok = std::fs::read_to_string(crate::apitoken::client_token_path(&dir))
            .expect("client token");

        let (code, body) = crate::uihttp::loopback_request(
            ui_port,
            "GET",
            "/api/v1/system/update",
            None,
            Some(client_tok.trim()),
        )
        .await
        .unwrap();
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        let st: UpdateStatus = serde_json::from_slice(&body).unwrap();
        assert_eq!(st.repo, UPDATE_REPO);

        let patch_bytes = br#"{"auto_check":true,"auto_install":false,"check_interval_secs":3600}"#;
        let (code, body) = crate::uihttp::loopback_request(
            ui_port,
            "PATCH",
            "/api/v1/system/update",
            Some(patch_bytes),
            Some(client_tok.trim()),
        )
        .await
        .unwrap();
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        let st: UpdateStatus = serde_json::from_slice(&body).unwrap();
        assert!(st.auto_check);
        assert!(!st.auto_install);
        assert_eq!(st.check_interval_secs, 3600);

        let _env = EnvOverrideGuard::set(&base);
        let (code, body) = crate::uihttp::loopback_request(
            ui_port,
            "POST",
            "/api/v1/system/update/check",
            Some(b"{}"),
            Some(client_tok.trim()),
        )
        .await
        .unwrap();
        assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
        let st: UpdateStatus = serde_json::from_slice(&body).unwrap();
        assert!(st.update_available);
        assert_eq!(st.latest_tag.as_deref(), Some("v88.1.2"));

        drop(_env);
        let _ = srv.await;
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn update_config_persists_and_clamps_interval() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("updater-config-persist");
        let st = node
            .set_update_config(UpdateConfigPatch {
                auto_check: Some(true),
                auto_install: Some(false),
                check_interval_secs: Some(12),
            })
            .unwrap();
        assert!(st.auto_check);
        assert!(!st.auto_install);
        assert_eq!(
            st.check_interval_secs,
            crate::store::MIN_UPDATE_CHECK_INTERVAL_SECS
        );
        let loaded = crate::store::load_update_config(&dir);
        assert!(loaded.auto_check);
        assert!(!loaded.auto_install);
        assert_eq!(
            loaded.check_interval_secs,
            crate::store::MIN_UPDATE_CHECK_INTERVAL_SECS
        );
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn strip_win_verbatim_prefix_normalizes_local_and_unc_paths() {
        assert_eq!(
            strip_win_verbatim_prefix(
                r"\\?\C:\Users\mango\AppData\Local\tetherly\updates\tetherly-shell-v0.6.7.msi"
            ),
            r"C:\Users\mango\AppData\Local\tetherly\updates\tetherly-shell-v0.6.7.msi"
        );
        assert_eq!(
            strip_win_verbatim_prefix(r"\\?\UNC\fileserver\share\tetherly-shell.msi"),
            r"\\fileserver\share\tetherly-shell.msi"
        );
        assert_eq!(
            strip_win_verbatim_prefix(r"C:\Program Files\Tetherly\tetherly-shell.exe"),
            r"C:\Program Files\Tetherly\tetherly-shell.exe"
        );
    }

    #[test]
    fn deploy_companion_stages_before_swap_rolls_back_on_rename_fail_and_prunes_old() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-companion-deploy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let exe_name = "tetherly-cli.exe";
        let live = dir.join(exe_name);
        let prior_old = dir.join(format!("{exe_name}.old.1000"));
        let unrelated = dir.join("keep.txt");
        let missing_src = dir.join("does-not-exist.exe");
        let new_src = dir.join("new-cli.exe");

        std::fs::write(&live, b"v1-live").unwrap();
        std::fs::write(&prior_old, b"v0-old").unwrap();
        std::fs::write(&unrelated, b"keep").unwrap();
        std::fs::write(&new_src, b"v2-new").unwrap();

        // 1. Copy failure must leave live binary untouched (no premature .old move).
        assert!(deploy_companion_to_dir(&missing_src, &dir, exe_name).is_err());
        assert_eq!(std::fs::read(&live).unwrap(), b"v1-live");
        assert!(!dir.join(format!("{exe_name}.new.tmp")).exists());

        // 2. Final rename failure rolls `.old.<ts>` back to `live` and cleans `.new.tmp`.
        let mut rename_step = 0usize;
        let err = deploy_companion_to_dir_with_rename(&new_src, &dir, exe_name, |from, to| {
            rename_step += 1;
            if rename_step == 1 {
                std::fs::rename(from, to)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated final rename failure",
                ))
            }
        })
        .unwrap_err();
        assert!(err.contains("simulated final rename failure"), "{err}");
        assert_eq!(std::fs::read(&live).unwrap(), b"v1-live");
        assert!(!dir.join(format!("{exe_name}.new.tmp")).exists());

        // 3. Successful deploy updates `live` and prunes prior `.old.*` backups.
        deploy_companion_to_dir(&new_src, &dir, exe_name).unwrap();
        assert_eq!(std::fs::read(&live).unwrap(), b"v2-new");
        assert!(!prior_old.exists(), "prior .old.* backup must be pruned");
        assert!(unrelated.exists(), "unrelated files must survive");
        assert!(!dir.join(format!("{exe_name}.new.tmp")).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn sha256_file_async_computes_digest_off_worker_thread() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-sha-async-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("payload.bin");
        std::fs::write(&path, b"abc").unwrap();

        let digest = sha256_file_async(path).await.unwrap();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn macos_bundle_detection_and_plist_helpers_distinguish_daemon_from_shell() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-macos-plist-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let daemon_macos = dir.join("Tetherly.app").join("Contents").join("MacOS");
        std::fs::create_dir_all(&daemon_macos).unwrap();
        let daemon_exe = daemon_macos.join("Tetherly");
        std::fs::write(&daemon_exe, b"bin").unwrap();
        std::fs::write(
            dir.join("Tetherly.app").join("Contents").join("Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>dev.tetherly.tetherly</string>
    <key>CFBundleShortVersionString</key>
    <string>0.6.15</string>
</dict>
</plist>"#,
        )
        .unwrap();

        assert_eq!(
            read_macos_bundle_id(&dir.join("Tetherly.app")).as_deref(),
            Some(MACOS_DAEMON_BUNDLE_ID)
        );
        assert_eq!(
            detect_macos_daemon_bundle_root(&daemon_exe),
            Some(dir.join("Tetherly.app"))
        );
        assert_ne!(MACOS_SHELL_APP_PATH, "/Applications/Tetherly.app");

        let shell_macos = dir
            .join("Tetherly Client.app")
            .join("Contents")
            .join("MacOS");
        std::fs::create_dir_all(&shell_macos).unwrap();
        let shell_exe = shell_macos.join("Tetherly");
        std::fs::write(&shell_exe, b"bin").unwrap();
        std::fs::write(
            dir.join("Tetherly Client.app")
                .join("Contents")
                .join("Info.plist"),
            r#"<dict><key>CFBundleIdentifier</key><string>app.tetherly.shell</string></dict>"#,
        )
        .unwrap();
        assert_eq!(
            read_macos_bundle_id(&dir.join("Tetherly Client.app")).as_deref(),
            Some(MACOS_SHELL_BUNDLE_ID)
        );
        assert_eq!(detect_macos_daemon_bundle_root(&shell_exe), None);

        let updated = update_plist_short_version(
            &std::fs::read_to_string(dir.join("Tetherly.app").join("Contents").join("Info.plist"))
                .unwrap(),
            "0.6.16",
        )
        .unwrap();
        assert_eq!(
            extract_plist_string_value(&updated, "CFBundleShortVersionString").as_deref(),
            Some("0.6.16")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_relaunch_guard_restarts_only_when_previously_running_and_not_disarmed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        // 1. Installer error / early return relaunches once when shell was running.
        let count = Arc::new(AtomicUsize::new(0));
        {
            let c = Arc::clone(&count);
            let _guard = ShellRelaunchGuard::new(true, move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            // Simulates early `?` error return before reaching end of function.
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);

        // 2. Explicit trigger_now on success launches once and does not repeat on Drop.
        let count_ok = Arc::new(AtomicUsize::new(0));
        {
            let c = Arc::clone(&count_ok);
            let mut guard = ShellRelaunchGuard::new(true, move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            guard.trigger_now();
            assert_eq!(count_ok.load(Ordering::SeqCst), 1);
        }
        assert_eq!(count_ok.load(Ordering::SeqCst), 1);

        // 3. Disarm suppresses Drop relaunch when caller runs async launch itself.
        let count_disarm = Arc::new(AtomicUsize::new(0));
        {
            let c = Arc::clone(&count_disarm);
            let mut guard = ShellRelaunchGuard::new(true, move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
            guard.disarm();
        }
        assert_eq!(count_disarm.load(Ordering::SeqCst), 0);

        // 4. Not running beforehand never triggers relaunch on failure or drop.
        let count_idle = Arc::new(AtomicUsize::new(0));
        {
            let c = Arc::clone(&count_idle);
            let _guard = ShellRelaunchGuard::new(false, move || {
                c.fetch_add(1, Ordering::SeqCst);
            });
        }
        assert_eq!(count_idle.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn updater_shutdown_cancels_download_cleans_part_releases_in_flight_and_emits_sse() {
        let _lock = UPDATE_TEST_ENV_LOCK.lock().await;
        let spec = current_platform_spec().expect("supported test host");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let base_srv = base.clone();
        let daemon_asset = spec.daemon_asset.to_string();
        let (dl_started_tx, dl_started_rx) = tokio::sync::oneshot::channel::<()>();
        let dl_started_tx = std::sync::Arc::new(std::sync::Mutex::new(Some(dl_started_tx)));

        let srv = tokio::spawn(async move {
            let mut held_download_sock = None;
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("");

                if path == "/releases/latest" {
                    let json = serde_json::json!({
                        "tag_name": "v99.0.0",
                        "html_url": "https://github.com/dengyie/tetherly/releases/tag/v99.0.0",
                        "draft": false,
                        "prerelease": false,
                        "assets": [
                            {
                                "name": "SHA256SUMS",
                                "browser_download_url": format!("{base_srv}/download/v99.0.0/SHA256SUMS"),
                                "size": 120
                            },
                            {
                                "name": daemon_asset,
                                "browser_download_url": format!("{base_srv}/download/v99.0.0/{daemon_asset}"),
                                "size": 10_485_760
                            }
                        ]
                    })
                    .to_string();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        json.len(),
                        json
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                } else if path == "/download/v99.0.0/SHA256SUMS" {
                    let txt = format!("{}  ./{daemon_asset}\n", "a".repeat(64));
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        txt.len(),
                        txt
                    );
                    let _ = sock.write_all(head.as_bytes()).await;
                } else if path == format!("/download/v99.0.0/{daemon_asset}") {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 10485760\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(&[0x55u8; 4096]).await;
                    let _ = sock.flush().await;
                    if let Some(tx) = dl_started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    held_download_sock = Some(sock);
                    break;
                }
            }
            // Keep stalled socket open until test drops server or completes.
            if let Some(_sock) = held_download_sock {
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });

        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("updater-shutdown-abort");
        let mut events = node.subscribe();
        let _env = EnvOverrideGuard::set(&base);

        node.start_update_apply(UpdateApplyRequest {
            tag: None,
            include_shell: Some(false),
            force: Some(false),
        })
        .unwrap();

        tokio::time::timeout(Duration::from_secs(5), dl_started_rx)
            .await
            .expect("download must begin")
            .unwrap();

        let part_path = dir
            .join("updates")
            .join("release-v99.0.0")
            .join(format!("{}.part", spec.daemon_asset));
        // Give curl a brief moment to open/write the `.part` file.
        for _ in 0..40 {
            if part_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        node.shutdown();

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let done = {
                    let st = node.shared.update_state.lock().expect("update_state");
                    !st.in_flight && st.phase == UpdatePhase::Error
                };
                if done {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("shutdown must abort in-flight update and release in_flight promptly");

        assert!(
            !part_path.exists(),
            "aborted download must clean up .part file {}",
            part_path.display()
        );
        let st = node.update_status_v1();
        assert_eq!(st.phase, UpdatePhase::Error);
        assert!(
            st.last_error
                .as_deref()
                .is_some_and(|e| e.contains("shutting down")),
            "unexpected last_error: {:?}",
            st.last_error
        );

        // Verify `update_status_changed` SSE diagnostic payload shape.
        let mut saw_error_sse = false;
        while let Ok(ev) = events.try_recv() {
            if let Some(payload) = crate::apiv1::project::diagnostic_payload(&ev) {
                if payload.get("kind").and_then(|v| v.as_str()) == Some("update_status_changed")
                    && payload.get("phase").and_then(|v| v.as_str()) == Some("error")
                {
                    assert_eq!(
                        payload.get("latest_tag").and_then(|v| v.as_str()),
                        Some("v99.0.0")
                    );
                    assert!(payload.get("bytes_downloaded").is_some());
                    assert_eq!(
                        payload.get("bytes_total").and_then(|v| v.as_u64()),
                        Some(10_485_760)
                    );
                    assert!(payload
                        .get("last_error")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| s.contains("shutting down")));
                    saw_error_sse = true;
                }
            }
        }
        assert!(
            saw_error_sse,
            "expected update_status_changed SSE error diagnostic event"
        );

        drop(_env);
        srv.abort();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn append_part_extension_preserves_exe_suffix() {
        let exe = Path::new("tetherly-windows-x86_64.exe");
        assert_eq!(
            append_part_extension(exe),
            PathBuf::from("tetherly-windows-x86_64.exe.part")
        );
        let bare = Path::new("tetherly-linux-x86_64");
        assert_eq!(
            append_part_extension(bare),
            PathBuf::from("tetherly-linux-x86_64.part")
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_verification_rejects_short_name_collisions_and_unverified_exes() {
        assert!(is_tetherly_shell_candidate_name("tetherly-shell.exe"));
        assert!(is_tetherly_shell_candidate_name("TETHER~1.EXE"));
        assert!(is_tetherly_shell_candidate_name("tether~2.exe"));
        assert!(!is_tetherly_shell_candidate_name("TETHER~ABC.EXE"));
        assert!(!is_tetherly_shell_candidate_name("other.exe"));

        let dir = std::env::temp_dir().join(format!(
            "tetherly-shell-verify-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Wrong long filename (even if 8.3 short name were TETHER~1.EXE).
        let wrong_name = dir.join("tethereal.exe");
        std::fs::write(&wrong_name, b"MZfake").unwrap();
        assert!(!is_verified_tetherly_shell_binary(&wrong_name));

        // Right filename in untrusted temp directory without Tetherly metadata.
        let unverified_shell = dir.join("tetherly-shell.exe");
        std::fs::write(&unverified_shell, b"MZunrelated").unwrap();
        assert!(!is_verified_tetherly_shell_binary(&unverified_shell));

        // Valid PE version metadata markers in UTF-16LE must validate custom locations.
        let mut verified_bytes = Vec::from(&b"MZ"[..]);
        for s in [
            "ProductName",
            "Tetherly",
            "OriginalFilename",
            "tetherly-shell.exe",
        ] {
            for u in s.encode_utf16() {
                verified_bytes.extend_from_slice(&u.to_le_bytes());
            }
            verified_bytes.extend_from_slice(&[0, 0]);
        }
        std::fs::write(&unverified_shell, verified_bytes).unwrap();
        assert!(is_verified_tetherly_shell_binary(&unverified_shell));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
