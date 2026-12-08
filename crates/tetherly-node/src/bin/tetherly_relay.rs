// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Standalone self-hosted blind TCP relay (`tetherly-relay`).

use anyhow::Context;
use clap::Parser;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tetherly_net::relay::{run_relay_server, RelayServerConfig};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

fn install_ctrl_c_handler() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn SetConsoleCtrlHandler(
                handler: Option<unsafe extern "system" fn(u32) -> i32>,
                add: i32,
            ) -> i32;
        }
        unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
            SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
            1
        }
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(handler), 1);
        }
    }
    #[cfg(unix)]
    {
        extern "C" fn handler(_sig: libc::c_int) {
            SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        }
        unsafe {
            libc::signal(libc::SIGINT, handler as *const () as usize);
            libc::signal(libc::SIGTERM, handler as *const () as usize);
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "tetherly-relay",
    about = "Self-hosted Tetherly blind E2E relay server"
)]
struct Args {
    /// Address and port to listen on.
    #[arg(long, default_value = "0.0.0.0:45721")]
    listen: String,
    /// Optional shared access token (fallback env: TETHERLY_RELAY_TOKEN).
    #[arg(long)]
    token: Option<String>,
    /// Maximum pending rendezvous requests per registered host.
    #[arg(long, default_value_t = 32)]
    max_pending: usize,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let args = Args::parse();
    let token = args
        .token
        .or_else(|| std::env::var("TETHERLY_RELAY_TOKEN").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("bind relay listener on {}", args.listen))?;
    let bound = listener.local_addr()?;
    info!(%bound, token_required = token.is_some(), max_pending = args.max_pending, "tetherly-relay listening");

    let cfg = RelayServerConfig {
        token,
        max_pending_per_host: args.max_pending.max(1),
        ..RelayServerConfig::default()
    };

    install_ctrl_c_handler();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(100));
        loop {
            interval.tick().await;
            if SHUTDOWN_REQUESTED.load(Ordering::SeqCst) {
                info!("shutdown requested; draining relay listener");
                let _ = shutdown_tx.send(true);
                break;
            }
        }
    });

    run_relay_server(listener, cfg, shutdown_rx)
        .await
        .context("relay server failed")?;
    Ok(())
}
