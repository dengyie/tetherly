// SPDX-License-Identifier: Apache-2.0 OR MIT
//! App-private persistence for the Android client: `identity.bin` (64 raw
//! secret bytes) and `trusted.json` in the same `TrustFile` JSON shape the
//! desktop node writes, so a phone-paired trust file is interchangeable.

use std::fs;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;

use crate::qr::{validate_relay_addr, validate_relay_token};

use tetherly_core::{MemoryTrustStore, TrustFile};
use tetherly_crypto::Identity;

pub const IDENTITY_FILE: &str = "identity.bin";
pub const TRUST_FILE: &str = "trusted.json";
pub const HOSTS_FILE: &str = "hosts.json";

static HOSTS_IO_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedHost {
    pub id: String,
    pub name: String,
    pub addrs: Vec<String>,
    pub port: u16,
    pub last_addr: Option<String>,
    pub device_id: Option<String>,
    pub auto_connect: bool,
    pub relay_addr: Option<String>,
    pub relay_token: Option<String>,
}

impl SavedHost {
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "addrs": self.addrs,
            "port": self.port,
            "last_addr": self.last_addr,
            "device_id": self.device_id,
            "auto_connect": self.auto_connect,
            "relay_server": self.relay_addr,
            "relay_token": self.relay_token,
        })
    }

    pub fn from_json_value(v: &serde_json::Value) -> Result<Self, String> {
        let obj = v
            .as_object()
            .ok_or_else(|| "host JSON must be an object".to_string())?;
        let id = obj
            .get("id")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "host 'id' must be a non-empty string".to_string())?
            .to_string();
        let name = obj
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let addrs_val = obj
            .get("addrs")
            .and_then(|x| x.as_array())
            .ok_or_else(|| "host 'addrs' must be an array".to_string())?;
        let mut addrs = Vec::with_capacity(addrs_val.len());
        for item in addrs_val {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                addrs.push(s.to_string());
            }
        }
        let port = match obj.get("port").and_then(|x| x.as_u64()) {
            Some(p) => {
                let p = u16::try_from(p).map_err(|_| "invalid port".to_string())?;
                if p == 0 {
                    return Err("port must be in 1..=65535".to_string());
                }
                p
            }
            None => 45717,
        };
        let last_addr = obj
            .get("last_addr")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let device_id = obj
            .get("device_id")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let auto_connect = obj
            .get("auto_connect")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let relay_addr = match obj
            .get("relay_server")
            .or_else(|| obj.get("relay_addr"))
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(r) => Some(validate_relay_addr(r)?),
            None => None,
        };
        let relay_token = match obj
            .get("relay_token")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(t) => Some(validate_relay_token(t)?),
            None => None,
        };

        Ok(Self {
            id,
            name,
            addrs,
            port,
            last_addr,
            device_id,
            auto_connect,
            relay_addr,
            relay_token,
        })
    }

    pub fn from_json_str(raw: &str) -> Result<Self, String> {
        let v: serde_json::Value =
            serde_json::from_str(raw).map_err(|e| format!("invalid host JSON: {e}"))?;
        Self::from_json_value(&v)
    }

    pub fn hosts_to_json_string(hosts: &[SavedHost]) -> String {
        let arr: Vec<serde_json::Value> = hosts.iter().map(SavedHost::to_json_value).collect();
        serde_json::to_string(&arr).unwrap_or_else(|_| "[]".to_string())
    }

    /// Order addresses by link preference:
    /// 0. RFC1918 LAN private IPs excluding `10.144.144.*`
    /// 1. `10.144.144.*` EasyTier Mesh overlay
    /// 2. Public / relay / other addresses
    ///
    /// If `last_addr` matches a candidate, it is boosted to the front of its tier.
    pub fn ordered_addrs(&self) -> Vec<SocketAddr> {
        let parse_entry = |raw: &str| -> Option<SocketAddr> {
            let s = raw.trim();
            if s.is_empty() {
                return None;
            }
            if let Ok(sa) = s.parse::<SocketAddr>() {
                return Some(sa);
            }
            if let Ok(ip) = s.parse::<IpAddr>() {
                return Some(SocketAddr::new(ip, self.port));
            }
            None
        };

        let last_sa = self.last_addr.as_deref().and_then(parse_entry);

        let mut deduped: Vec<SocketAddr> = Vec::new();
        for raw in &self.addrs {
            if let Some(sa) = parse_entry(raw) {
                if !deduped.contains(&sa) {
                    deduped.push(sa);
                }
            }
        }

        let mut keyed: Vec<(u8, bool, usize, SocketAddr)> = deduped
            .into_iter()
            .enumerate()
            .map(|(idx, sa)| {
                let tier = addr_tier(sa.ip());
                let is_last = last_sa == Some(sa);
                (tier, !is_last, idx, sa)
            })
            .collect();

        keyed.sort_by_key(|&(tier, not_last, idx, _)| (tier, not_last, idx));
        keyed.into_iter().map(|(_, _, _, sa)| sa).collect()
    }
}

fn is_easytier_mesh_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 && o[1] == 144 && o[2] == 144
}

fn addr_tier(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(v4) => {
            if is_easytier_mesh_v4(v4) {
                1
            } else if v4.is_private() {
                0
            } else {
                2
            }
        }
        IpAddr::V6(v6) => {
            // Avoid Rust 1.84+ `is_unique_local` / `is_unicast_link_local` for MSRV 1.82 compatibility.
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            if is_ula || is_link_local {
                0
            } else {
                2
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt identity")]
    Corrupt,
    #[error("rng unavailable")]
    Rng,
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    restrict(dir, 0o700);
    Ok(())
}

#[cfg(unix)]
fn restrict(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata(path) {
        let mut p = meta.permissions();
        p.set_mode(mode);
        let _ = fs::set_permissions(path, p);
    }
}

#[cfg(not(unix))]
fn restrict(_path: &Path, _mode: u32) {}

/// Temp file + rename, then narrow permissions. Never logs secret bytes.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tetherly");
    let tmp_name = format!("{name}.tmp.{}.{seq}", std::process::id());
    let tmp = path
        .parent()
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| std::path::PathBuf::from(&tmp_name));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    restrict(path, 0o600);
    Ok(())
}

pub fn load_or_create_identity(dir: &Path) -> Result<Identity, StoreError> {
    ensure_dir(dir)?;
    let path = dir.join(IDENTITY_FILE);
    if path.exists() {
        let bytes = fs::read(&path)?;
        return Identity::from_bytes(&bytes).map_err(|_| StoreError::Corrupt);
    }
    let id = Identity::generate().map_err(|_| StoreError::Rng)?;
    atomic_write(&path, &*id.to_bytes())?;
    Ok(id)
}

/// Missing or unreadable trust is an empty store, not an error: the phone then
/// re-pairs, which is the honest behaviour for a first run or a wiped file.
pub fn load_trust(dir: &Path) -> MemoryTrustStore {
    let mut store = MemoryTrustStore::default();
    if let Ok(bytes) = fs::read(dir.join(TRUST_FILE)) {
        if let Ok(file) = serde_json::from_slice::<TrustFile>(&bytes) {
            if let Ok(peers) = file.into_peers() {
                store.load(peers);
            }
        }
    }
    store
}

pub fn save_trust(dir: &Path, store: &MemoryTrustStore) -> Result<(), StoreError> {
    let file = TrustFile::from_peers(&store.all());
    let bytes = serde_json::to_vec_pretty(&file)?;
    atomic_write(&dir.join(TRUST_FILE), &bytes)?;
    Ok(())
}

pub fn load_hosts(dir: &Path) -> Vec<SavedHost> {
    let Ok(bytes) = fs::read(dir.join(HOSTS_FILE)) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_slice::<serde_json::Value>(&bytes)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| SavedHost::from_json_value(v).ok())
        .collect()
}

pub fn save_hosts(dir: &Path, hosts: &[SavedHost]) -> Result<(), StoreError> {
    ensure_dir(dir)?;
    let arr: Vec<serde_json::Value> = hosts.iter().map(SavedHost::to_json_value).collect();
    let bytes = serde_json::to_vec_pretty(&arr)?;
    atomic_write(&dir.join(HOSTS_FILE), &bytes)?;
    Ok(())
}

pub fn upsert_host(dir: &Path, host: SavedHost) -> Result<Vec<SavedHost>, StoreError> {
    let _io_guard = HOSTS_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut hosts = load_hosts(dir);
    if let Some(pos) = hosts.iter().position(|h| h.id == host.id) {
        hosts[pos] = host;
    } else {
        hosts.push(host);
    }
    save_hosts(dir, &hosts)?;
    Ok(hosts)
}

pub fn delete_host(dir: &Path, id: &str) -> Result<Vec<SavedHost>, StoreError> {
    let _io_guard = HOSTS_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut hosts = load_hosts(dir);
    hosts.retain(|h| h.id != id);
    save_hosts(dir, &hosts)?;
    Ok(hosts)
}

/// Persist `last_addr` (for direct routes) and backfill `device_id` (when absent)
/// for the matching saved host upon a successful control connection.
/// Returns `Ok(true)` if `hosts.json` was updated on disk.
pub fn update_host_connection(
    dir: &Path,
    host_id: Option<&str>,
    peer_device_id: Option<&str>,
    direct_addr: Option<SocketAddr>,
) -> Result<bool, StoreError> {
    let _io_guard = HOSTS_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut hosts = load_hosts(dir);
    if hosts.is_empty() {
        return Ok(false);
    }

    let clean_host_id = host_id.map(str::trim).filter(|s| !s.is_empty());
    let clean_peer_id = peer_device_id.map(str::trim).filter(|s| !s.is_empty());

    let matched_idx = if let Some(hid) = clean_host_id {
        hosts.iter().position(|h| h.id == hid)
    } else if let Some(pid) = clean_peer_id {
        hosts
            .iter()
            .position(|h| h.device_id.as_deref().map(str::trim) == Some(pid))
            .or_else(|| {
                let sa = direct_addr?;
                hosts.iter().position(|h| {
                    let existing_id = h
                        .device_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    existing_id.is_none() && h.ordered_addrs().contains(&sa)
                })
            })
    } else if let Some(sa) = direct_addr {
        hosts.iter().position(|h| h.ordered_addrs().contains(&sa))
    } else {
        None
    };

    let Some(idx) = matched_idx else {
        return Ok(false);
    };

    let mut changed = false;
    if let Some(sa) = direct_addr {
        let addr_str = sa.to_string();
        if hosts[idx].last_addr.as_deref() != Some(addr_str.as_str()) {
            hosts[idx].last_addr = Some(addr_str);
            changed = true;
        }
    }
    if let Some(pid) = clean_peer_id {
        let missing_dev_id = hosts[idx]
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none();
        if missing_dev_id {
            hosts[idx].device_id = Some(pid.to_string());
            changed = true;
        }
    }
    if changed {
        save_hosts(dir, &hosts)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tetherly_core::TrustStore;

    #[test]
    fn identity_roundtrip_and_trust_file() {
        let dir =
            std::env::temp_dir().join(format!("tetherly-android-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let a = load_or_create_identity(&dir).unwrap();
        let b = load_or_create_identity(&dir).unwrap();
        assert_eq!(a.device_id(), b.device_id(), "identity persists");

        let mut store = MemoryTrustStore::default();
        store
            .put(tetherly_core::TrustedPeer {
                device_id: a.device_id().clone(),
                id_pk: *a.id_pk(),
                n_pk: *a.n_pk(),
                alias: "phone".into(),
                paired_at: 7,
                revoked: false,
            })
            .unwrap();
        save_trust(&dir, &store).unwrap();
        let back = load_trust(&dir);
        assert_eq!(back.all().len(), 1);
        assert_eq!(back.all()[0].n_pk, *a.n_pk());

        // Concurrent atomic_write calls on the same target must never collide on temp file.
        let target = dir.join("concurrent.json");
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let p = target.clone();
                std::thread::spawn(move || {
                    for j in 0..8 {
                        atomic_write(&p, format!(r#"{{"i":{i},"j":{j}}}"#).as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let final_bytes = fs::read(&target).unwrap();
        let _: serde_json::Value = serde_json::from_slice(&final_bytes).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosts_crud_and_ordered_addrs_priority() {
        let dir =
            std::env::temp_dir().join(format!("tetherly-android-hosts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(load_hosts(&dir).is_empty());

        let host = SavedHost {
            id: "home-win".into(),
            name: "Home Windows".into(),
            addrs: vec![
                "203.0.113.10".into(),
                "10.144.144.22".into(),
                "192.168.1.50".into(),
                "192.168.1.51".into(),
                "10.144.144.23".into(),
            ],
            port: 45717,
            last_addr: Some("192.168.1.51".into()),
            device_id: Some("dev-win".into()),
            auto_connect: true,
            relay_addr: Some("relay.example.com:45721".into()),
            relay_token: Some("tok-123".into()),
        };
        let ordered = host.ordered_addrs();
        assert_eq!(
            ordered,
            vec![
                "192.168.1.51:45717".parse::<SocketAddr>().unwrap(),
                "192.168.1.50:45717".parse::<SocketAddr>().unwrap(),
                "10.144.144.22:45717".parse::<SocketAddr>().unwrap(),
                "10.144.144.23:45717".parse::<SocketAddr>().unwrap(),
                "203.0.113.10:45717".parse::<SocketAddr>().unwrap(),
            ]
        );

        let list = upsert_host(&dir, host.clone()).unwrap();
        assert_eq!(list.len(), 1);
        let reloaded = load_hosts(&dir);
        assert_eq!(reloaded, vec![host.clone()]);

        let mut updated = host;
        updated.name = "Renamed".into();
        let list = upsert_host(&dir, updated.clone()).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Renamed");

        let list = delete_host(&dir, "home-win").unwrap();
        assert!(list.is_empty());
        assert!(load_hosts(&dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_host_parses_legacy_json_without_relay_fields() {
        let legacy = r#"{
            "id": "legacy-1",
            "name": "Legacy PC",
            "addrs": ["192.168.1.10"],
            "port": 45717,
            "auto_connect": true
        }"#;
        let host = SavedHost::from_json_str(legacy).unwrap();
        assert_eq!(host.id, "legacy-1");
        assert_eq!(host.relay_addr, None);
        assert_eq!(host.relay_token, None);

        let with_relay = r#"{
            "id": "relay-1",
            "name": "Relay PC",
            "addrs": [],
            "port": 45717,
            "device_id": "tdev_1",
            "relay_server": "relay+tls://relay.example.com:45722",
            "relay_token": "sec"
        }"#;
        let host2 = SavedHost::from_json_str(with_relay).unwrap();
        assert_eq!(
            host2.relay_addr.as_deref(),
            Some("relay+tls://relay.example.com:45722")
        );
        assert_eq!(host2.relay_token.as_deref(), Some("sec"));
        assert_eq!(host2.device_id.as_deref(), Some("tdev_1"));

        let encoded = SavedHost::hosts_to_json_string(std::slice::from_ref(&host2));
        let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        let roundtrip = SavedHost::from_json_value(&value[0]).unwrap();
        assert_eq!(roundtrip.relay_addr, host2.relay_addr);
    }

    #[test]
    fn update_host_connection_persists_last_addr_and_backfills_device_id() {
        let dir =
            std::env::temp_dir().join(format!("tetherly-android-host-conn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // No hosts.json yet -> no-op, does not create file.
        let updated = update_host_connection(
            &dir,
            Some("h1"),
            Some("tdev_desktop"),
            Some("192.168.1.51:45717".parse().unwrap()),
        )
        .unwrap();
        assert!(!updated);
        assert!(!dir.join(HOSTS_FILE).exists());

        let host = SavedHost {
            id: "h1".into(),
            name: "Desktop".into(),
            addrs: vec!["192.168.1.50".into(), "192.168.1.51".into()],
            port: 45717,
            last_addr: None,
            device_id: None,
            auto_connect: true,
            relay_addr: Some("relay.example.com:45721".into()),
            relay_token: None,
        };
        upsert_host(&dir, host).unwrap();

        // Direct connection updates last_addr and backfills device_id.
        let sa_51: SocketAddr = "192.168.1.51:45717".parse().unwrap();
        assert!(update_host_connection(&dir, None, Some("tdev_desktop"), Some(sa_51)).unwrap());

        let hosts = load_hosts(&dir);
        assert_eq!(hosts[0].last_addr.as_deref(), Some("192.168.1.51:45717"));
        assert_eq!(hosts[0].device_id.as_deref(), Some("tdev_desktop"));
        // Subsequent launch prioritizes working IP first.
        assert_eq!(
            hosts[0].ordered_addrs(),
            vec![
                "192.168.1.51:45717".parse::<SocketAddr>().unwrap(),
                "192.168.1.50:45717".parse::<SocketAddr>().unwrap(),
            ]
        );

        // Relay connection (direct_addr = None) preserves existing last_addr and reports unchanged.
        assert!(!update_host_connection(&dir, Some("h1"), Some("tdev_desktop"), None).unwrap());
        let hosts_after_relay = load_hosts(&dir);
        assert_eq!(
            hosts_after_relay[0].last_addr.as_deref(),
            Some("192.168.1.51:45717")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_host_rejects_invalid_relay_fields() {
        let bad_url = r#"{
            "id": "bad-1",
            "name": "Bad",
            "addrs": [],
            "relay_server": "https://relay.example.com:45722"
        }"#;
        assert!(SavedHost::from_json_str(bad_url).is_err());

        let bad_tok = r#"{
            "id": "bad-2",
            "name": "Bad",
            "addrs": ["192.168.1.50"],
            "relay_token": "-"
        }"#;
        assert!(SavedHost::from_json_str(bad_tok).is_err());

        let bad_ws_tok = r#"{
            "id": "bad-3",
            "name": "Bad",
            "addrs": ["192.168.1.50"],
            "relay_token": "abc def"
        }"#;
        assert!(SavedHost::from_json_str(bad_ws_tok).is_err());
    }
}
