// SPDX-License-Identifier: Apache-2.0 OR MIT
//! §6.3 tray takeover: the shell claims the tray surface from the daemon.
//!
//! Once the SSE link goes live, the shell PATCHes
//! `{"tray_owner":"client"}` — the daemon hides its built-in tray. The
//! daemon's 10s keepalive watchdog is the fallback for crashes and lost
//! links; the shell additionally best-effort releases the claim on clean
//! exit so the built-in tray returns immediately instead of after the timeout.

use std::time::Duration;

use crate::Daemon;

/// Link-up edge tracker. The claim must be re-sent on EVERY down->up edge,
/// not once per process: a daemon restart (deploy) resets `tray_owner` to
/// `daemon`, and the reclaim watchdog flips it back after a keepalive gap.
pub struct Claimed(pub std::sync::atomic::AtomicBool);

impl Claimed {
    /// Record the link state; `true` exactly on a down->up edge (claim now).
    pub fn on_link(&self, up: bool) -> bool {
        let was = self.0.swap(up, std::sync::atomic::Ordering::SeqCst);
        up && !was
    }

    pub fn set(&self, up: bool) {
        self.0.store(up, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn is_claimed(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Claim the tray surface with short backoff retries and automatic 401 token
/// refresh via `Daemon::request`. Returns `true` iff the daemon acknowledged.
pub async fn claim(daemon: &Daemon) -> bool {
    const DELAYS_MS: [u64; 3] = [0, 400, 1200];
    for delay in DELAYS_MS {
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if release_or_claim(daemon, true).await {
            return true;
        }
    }
    false
}

/// Release the tray surface (clean exit). Best-effort: failures fall back
/// to the daemon's reclaim timeout.
pub async fn release(daemon: &Daemon) {
    let _ = release_or_claim(daemon, false).await;
}

/// `GET /api/v1/settings` body -> the daemon took the tray back (watchdog
/// reclaim after a sleep/wake keepalive gap with the SSE socket surviving,
/// so no link edge fires). Unknown shapes never trigger a claim.
pub fn needs_reclaim(settings: &serde_json::Value) -> bool {
    settings
        .pointer("/general/tray_owner")
        .and_then(|v| v.as_str())
        == Some("daemon")
}

/// While the link is up, fallback safety-net check if the daemon reclaimed the
/// tray during a sleep/wake gap (steady-state reclaim is driven by SSE `settings.changed`).
/// Matches `tetherly_api::TRAY_TAKEOVER_RECLAIM_MS` (10_000 ms).
pub const RECHECK: Duration = Duration::from_secs(10);

pub async fn recheck(daemon: &Daemon) -> bool {
    if let Ok(r) = daemon.request("GET", "/api/v1/settings", None).await {
        if r.status == 200 {
            if needs_reclaim(&r.body) {
                tracing::info!("tray_owner was reclaimed by the daemon; re-claiming");
                return claim(daemon).await;
            }
            return true;
        }
    }
    false
}

async fn release_or_claim(daemon: &Daemon, claim: bool) -> bool {
    let body = serde_json::json!({"tray_owner": if claim { "client" } else { "daemon" }});
    match daemon
        .request("PATCH", "/api/v1/settings", Some(&body))
        .await
    {
        Ok(r) if r.status == 200 => {
            tracing::info!("tray_owner -> {}", if claim { "client" } else { "daemon" });
            true
        }
        Ok(r) => {
            tracing::warn!("tray_owner patch answered {}", r.status);
            false
        }
        Err(e) => {
            tracing::warn!("tray_owner patch failed: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{needs_reclaim, Claimed};

    #[test]
    fn reclaim_only_when_daemon_owns_tray() {
        let s = |o: &str| serde_json::json!({"general": {"tray_owner": o}});
        assert!(needs_reclaim(&s("daemon")));
        assert!(!needs_reclaim(&s("client")));
        assert!(!needs_reclaim(&serde_json::json!({"general": {}})));
    }

    #[test]
    fn claims_on_every_down_to_up_edge() {
        let c = Claimed(std::sync::atomic::AtomicBool::new(false));
        assert!(c.on_link(true), "first live link claims");
        assert!(!c.on_link(true), "still up: no re-claim");
        assert!(!c.on_link(false), "down never claims");
        assert!(c.on_link(true), "reconnect after daemon restart re-claims");
    }

    #[test]
    fn claim_and_release_bodies_match_contract() {
        let claim = serde_json::json!({"tray_owner": "client"});
        let release = serde_json::json!({"tray_owner": "daemon"});
        let parsed: tetherly_api::SettingsPatch =
            serde_json::from_value(claim).expect("claim parses");
        assert_eq!(parsed.tray_owner, Some(tetherly_api::TrayOwner::Client));
        let parsed: tetherly_api::SettingsPatch =
            serde_json::from_value(release).expect("release parses");
        assert_eq!(parsed.tray_owner, Some(tetherly_api::TrayOwner::Daemon));
    }
}
