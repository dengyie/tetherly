// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Console-subsystem CLI for Tetherly (`/api/v1` loopback client + Phase 0 `listen`).

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tetherly_core::pin::parse_pin;
use tetherly_core::session::LockoutTable;
use tetherly_core::{now_ms, SystemClock, TcpLimiter};
use tetherly_crypto::Identity;
use tetherly_net::session::{
    accept_session, serve_pong_once, SessionConfig, CONTROL_PORT, HANDSHAKE_TIMEOUT,
};
use tetherly_node::NodeConfig;
use tokio::net::TcpListener;
use tracing::{info, warn};

// ---- CLI surface & shared handlers (`cli_common`) ----
mod cli;
pub(crate) use cli::*;
pub(crate) use tetherly_node::cli_common::*;

// ---- bin-specific dispatch + listen handler ----
mod cmd_core;
mod dispatch;
use dispatch::dispatch;

// §218: the CLI's long-running watchers (watch/audit SSE consumers) ride
// the same multi-thread runtime shape as the daemon, so their workers get
// the same per-thread QoS lift under high CPU load. Built by hand instead of
// `#[tokio::main]` because the attribute macro cannot carry `on_thread_start`.
// No-op off macOS.
fn build_cli_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .on_thread_start(tetherly_node::platform::lift_current_thread_user_initiated)
        .build()
        .expect("cli tokio runtime")
}

fn main() -> Result<()> {
    build_cli_runtime().block_on(async_main())
}

async fn async_main() -> Result<()> {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("tetherly=info".parse().unwrap())
                .add_directive("mdns_sd=off".parse().unwrap()),
        )
        .init();
    if std::env::var("TETHERLY_INSECURE_LOG").ok().as_deref() == Some("1") {
        warn!("TETHERLY_INSECURE_LOG=1 is set; debug profile only");
    }

    let cli = Cli::parse();
    let data_dir = cli
        .data_dir
        .clone()
        .unwrap_or_else(tetherly_node::store::default_data_dir);
    let token = std::env::var("TETHERLY_API_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .or_else(|| tetherly_node::apitoken::read(&data_dir))
        .or_else(|| tetherly_node::apitoken::read_client(&data_dir));
    tetherly_node::set_api_token(token.clone());
    tetherly_loopback::set_api_token(token);

    dispatch(cli).await
}
