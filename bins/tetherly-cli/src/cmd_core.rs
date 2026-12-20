// SPDX-License-Identifier: Apache-2.0 OR MIT
//! `identity`/`listen` + re-exports of shared loopback command handlers.

use super::*;
pub(crate) use tetherly_node::cli_common::cmd_core_shared::*;

/// `tetherly-cli identity` -- Identity arm of the top-level dispatch.
pub(crate) async fn identity(cfg: NodeConfig) -> Result<()> {
    if cfg.data_dir.join(tetherly_node::cred::REF_FILE).exists()
        || cfg.data_dir.join("identity.bin").exists()
    {
        if let Ok(id) = tetherly_node::cred::load_or_create_identity(&cfg.data_dir) {
            println!("{}", id.device_id());
            return Ok(());
        }
    }
    let id = Identity::generate().context("identity")?;
    println!("{}", id.device_id());
    Ok(())
}

/// `tetherly-cli listen` -- Listen arm of the top-level dispatch.
pub(crate) async fn listen(port: u16, pin: String, name: String) -> Result<()> {
    let pin = parse_pin(&pin)?;
    let identity = Identity::generate()?;
    info!(device_id = %identity.device_id(), port, "listen");
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let (stream, addr) = listener.accept().await?;
    let cfg = phase0_session_cfg(identity, &name, pin);
    let mut sess = accept_session(stream, addr, &cfg).await?;
    info!(peer = %sess.peer_id, "paired; waiting for ping");
    serve_pong_once(&mut sess).await?;
    Ok(())
}

fn phase0_session_cfg(identity: Identity, name: &str, pin: [u8; 8]) -> SessionConfig {
    SessionConfig {
        identity,
        name: name.to_string(),
        platform: std::env::consts::OS.to_string(),
        trust: Arc::new(Mutex::new(Default::default())),
        lockout: Arc::new(Mutex::new(LockoutTable::default())),
        tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
        pin: Some(pin),
        pin_created_ms: now_ms(),
        clock: Arc::new(SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        is_relayed: false,
        caps: None,
    }
}
