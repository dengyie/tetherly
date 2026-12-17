// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Standalone self-hosted blind TCP relay (`tetherly-relay`).

use anyhow::Context;
use clap::Parser;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tetherly_net::relay::{
    load_tls_server_config, run_relay_server_with_tls, RelayServerConfig, RelayServerStats,
    DEFAULT_RELAY_TLS_PORT,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::{info, warn};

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
    /// Optional address and port for the explicit TLS relay listener. When
    /// certificates are configured without this flag, defaults to port 45722.
    #[arg(long)]
    tls_listen: Option<String>,
    /// PEM certificate chain for the TLS listener.
    #[arg(long)]
    tls_cert: Option<std::path::PathBuf>,
    /// PEM private key for the TLS listener.
    #[arg(long)]
    tls_key: Option<std::path::PathBuf>,
    /// Optional shared access token (fallback env: TETHERLY_RELAY_TOKEN).
    #[arg(long)]
    token: Option<String>,
    /// Maximum pending rendezvous requests per registered host.
    #[arg(long, default_value_t = 32)]
    max_pending: usize,
    /// Optional HTTP address for GET /health and GET /metrics (disabled unless set).
    #[arg(long)]
    metrics_listen: Option<String>,
    /// Maximum concurrent TCP connections accepted by the relay.
    #[arg(long)]
    max_connections: Option<usize>,
    /// Maximum concurrently registered host devices.
    #[arg(long)]
    max_hosts: Option<usize>,
    /// Idle tunnel timeout in seconds (0 disables idle closing).
    #[arg(long)]
    idle_tunnel_secs: Option<u64>,
}

fn format_prometheus_metrics(stats: &RelayServerStats) -> String {
    let active_hosts = stats.active_hosts.load(Ordering::Relaxed);
    let active_hosts_plain = stats.active_hosts_plain.load(Ordering::Relaxed);
    let active_hosts_tls = stats.active_hosts_tls.load(Ordering::Relaxed);
    let active_tunnels = stats.active_tunnels.load(Ordering::Relaxed);
    let active_tunnels_plain = stats.active_tunnels_plain.load(Ordering::Relaxed);
    let active_tunnels_tls = stats.active_tunnels_tls.load(Ordering::Relaxed);
    let total_tunnels = stats.total_tunnels.load(Ordering::Relaxed);
    let bytes_relayed = stats.bytes_relayed.load(Ordering::Relaxed);
    let auth_rejections = stats.auth_rejections.load(Ordering::Relaxed);
    let tls_handshake_failures = stats.tls_handshake_failures.load(Ordering::Relaxed);
    let tls_handshake_timeouts = stats.tls_handshake_timeouts.load(Ordering::Relaxed);
    let conn_limit_drops = stats.conn_limit_drops.load(Ordering::Relaxed);
    format!(
        "# HELP tetherly_relay_active_hosts Currently registered host devices\n\
         # TYPE tetherly_relay_active_hosts gauge\n\
         tetherly_relay_active_hosts {active_hosts}\n\
         # HELP tetherly_relay_active_hosts_plain Currently registered plain TCP host devices\n\
         # TYPE tetherly_relay_active_hosts_plain gauge\n\
         tetherly_relay_active_hosts_plain {active_hosts_plain}\n\
         # HELP tetherly_relay_active_hosts_tls Currently registered TLS host devices\n\
         # TYPE tetherly_relay_active_hosts_tls gauge\n\
         tetherly_relay_active_hosts_tls {active_hosts_tls}\n\
         # HELP tetherly_relay_active_tunnels Currently active bridged tunnels\n\
         # TYPE tetherly_relay_active_tunnels gauge\n\
         tetherly_relay_active_tunnels {active_tunnels}\n\
         # HELP tetherly_relay_active_tunnels_plain Currently active plain TCP bridged tunnels\n\
         # TYPE tetherly_relay_active_tunnels_plain gauge\n\
         tetherly_relay_active_tunnels_plain {active_tunnels_plain}\n\
         # HELP tetherly_relay_active_tunnels_tls Currently active TLS bridged tunnels\n\
         # TYPE tetherly_relay_active_tunnels_tls gauge\n\
         tetherly_relay_active_tunnels_tls {active_tunnels_tls}\n\
         # HELP tetherly_relay_total_tunnels Total bridged tunnels established\n\
         # TYPE tetherly_relay_total_tunnels counter\n\
         tetherly_relay_total_tunnels {total_tunnels}\n\
         # HELP tetherly_relay_bytes_relayed Total bytes relayed across tunnels\n\
         # TYPE tetherly_relay_bytes_relayed counter\n\
         tetherly_relay_bytes_relayed {bytes_relayed}\n\
         # HELP tetherly_relay_auth_rejections Total authentication rejections\n\
         # TYPE tetherly_relay_auth_rejections counter\n\
         tetherly_relay_auth_rejections {auth_rejections}\n\
         # HELP tetherly_relay_tls_handshake_failures Total TLS handshake failures\n\
         # TYPE tetherly_relay_tls_handshake_failures counter\n\
         tetherly_relay_tls_handshake_failures {tls_handshake_failures}\n\
         # HELP tetherly_relay_tls_handshake_timeouts Total TLS handshake timeouts\n\
         # TYPE tetherly_relay_tls_handshake_timeouts counter\n\
         tetherly_relay_tls_handshake_timeouts {tls_handshake_timeouts}\n\
         # HELP tetherly_relay_conn_limit_drops Total relay connections dropped at concurrency limit\n\
         # TYPE tetherly_relay_conn_limit_drops counter\n\
         tetherly_relay_conn_limit_drops {conn_limit_drops}\n"
    )
}

async fn handle_metrics_conn(mut stream: TcpStream, stats: Arc<RelayServerStats>) {
    let mut buf = [0u8; 2048];
    let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf)).await {
        Ok(Ok(n)) if n > 0 => n,
        _ => return,
    };
    let req = String::from_utf8_lossy(&buf[..n]);
    let first_line = req.lines().next().unwrap_or_default();
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();

    let (status, content_type, body) = match (method, path) {
        ("GET", "/health") => ("200 OK", "text/plain; charset=utf-8", "ok\n".to_string()),
        ("GET", "/metrics") => (
            "200 OK",
            "text/plain; version=0.0.4; charset=utf-8",
            format_prometheus_metrics(&stats),
        ),
        _ => (
            "404 Not Found",
            "text/plain; charset=utf-8",
            "not found\n".to_string(),
        ),
    };

    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.write_all(resp.as_bytes())).await;
    let _ = stream.shutdown().await;
}

const METRICS_MAX_CONNECTIONS: usize = 32;

async fn run_metrics_server(
    listener: TcpListener,
    stats: Arc<RelayServerStats>,
    shutdown: watch::Receiver<bool>,
) {
    run_metrics_server_with_limit(listener, stats, shutdown, METRICS_MAX_CONNECTIONS).await;
}

async fn run_metrics_server_with_limit(
    listener: TcpListener,
    stats: Arc<RelayServerStats>,
    mut shutdown: watch::Receiver<bool>,
    max_conns: usize,
) {
    let conn_semaphore = Arc::new(tokio::sync::Semaphore::new(max_conns.max(1)));
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let Ok(permit) = conn_semaphore.clone().try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let st = Arc::clone(&stats);
                        tokio::spawn(async move {
                            let _permit = permit;
                            handle_metrics_conn(stream, st).await;
                        });
                    }
                    Err(e) => {
                        warn!(%e, "metrics accept failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }
}

fn resolve_tls_options(
    tls_listen: Option<String>,
    tls_cert: Option<std::path::PathBuf>,
    tls_key: Option<std::path::PathBuf>,
) -> anyhow::Result<Option<(String, std::path::PathBuf, std::path::PathBuf)>> {
    match (tls_cert, tls_key) {
        (None, None) if tls_listen.is_none() => Ok(None),
        (Some(cert), Some(key)) => Ok(Some((
            tls_listen.unwrap_or_else(|| format!("0.0.0.0:{DEFAULT_RELAY_TLS_PORT}")),
            cert,
            key,
        ))),
        (None, None) => Err(anyhow::anyhow!(
            "--tls-listen requires both --tls-cert and --tls-key"
        )),
        _ => Err(anyhow::anyhow!(
            "--tls-cert and --tls-key must be provided together"
        )),
    }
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

    let tls_options = resolve_tls_options(args.tls_listen, args.tls_cert, args.tls_key)?;
    let tls_config = tls_options
        .as_ref()
        .map(|(_, cert, key)| {
            load_tls_server_config(cert, key).with_context(|| {
                format!(
                    "load relay TLS certificate/key ({}, {})",
                    cert.display(),
                    key.display()
                )
            })
        })
        .transpose()?;

    let listener = TcpListener::bind(&args.listen)
        .await
        .with_context(|| format!("bind relay listener on {}", args.listen))?;
    let bound = listener.local_addr()?;
    info!(%bound, token_required = token.is_some(), max_pending = args.max_pending, "tetherly-relay listening");

    let tls_listener = match (tls_options, tls_config) {
        (Some((listen, _, _)), Some(config)) => {
            let listener = TcpListener::bind(&listen)
                .await
                .with_context(|| format!("bind relay TLS listener on {listen}"))?;
            let bound = listener.local_addr()?;
            info!(%bound, "tetherly-relay TLS listener enabled");
            Some((listener, config))
        }
        (None, None) => None,
        _ => unreachable!("TLS options and TLS config are resolved together"),
    };

    let defaults = RelayServerConfig::default();
    let cfg = RelayServerConfig {
        token,
        max_pending_per_host: args.max_pending.max(1),
        max_connections: args
            .max_connections
            .map(|v| v.max(1))
            .unwrap_or(defaults.max_connections),
        max_hosts: args
            .max_hosts
            .map(|v| v.max(1))
            .unwrap_or(defaults.max_hosts),
        idle_tunnel_timeout: args
            .idle_tunnel_secs
            .map(Duration::from_secs)
            .unwrap_or(defaults.idle_tunnel_timeout),
        ..defaults
    };

    let stats = Arc::new(RelayServerStats::default());
    install_ctrl_c_handler();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    if let Some(ref metrics_addr) = args.metrics_listen {
        let trimmed = metrics_addr.trim();
        if !trimmed.is_empty() {
            let m_listener = TcpListener::bind(trimmed)
                .await
                .with_context(|| format!("bind metrics listener on {trimmed}"))?;
            let m_bound = m_listener.local_addr()?;
            info!(%m_bound, "tetherly-relay metrics HTTP endpoint listening");
            tokio::spawn(run_metrics_server(
                m_listener,
                Arc::clone(&stats),
                shutdown_rx.clone(),
            ));
        }
    }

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

    run_relay_server_with_tls(listener, tls_listener, cfg, shutdown_rx, stats)
        .await
        .context("relay server failed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_cli_requires_a_complete_certificate_configuration() {
        assert!(resolve_tls_options(None, None, None).unwrap().is_none());
        assert!(resolve_tls_options(Some("127.0.0.1:45722".into()), None, None,).is_err());
        assert!(resolve_tls_options(None, Some("server.crt".into()), None,).is_err());
        assert!(resolve_tls_options(None, None, Some("server.key".into()),).is_err());
    }

    #[test]
    fn tls_cli_defaults_to_the_documented_port() {
        let (listen, cert, key) =
            resolve_tls_options(None, Some("server.crt".into()), Some("server.key".into()))
                .unwrap()
                .expect("TLS options");
        assert_eq!(listen, format!("0.0.0.0:{DEFAULT_RELAY_TLS_PORT}"));
        assert_eq!(cert, std::path::PathBuf::from("server.crt"));
        assert_eq!(key, std::path::PathBuf::from("server.key"));
    }

    #[tokio::test]
    async fn metrics_http_serves_health_metrics_and_404() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stats = Arc::new(RelayServerStats::default());
        stats.active_hosts.store(2, Ordering::Relaxed);
        stats.active_hosts_plain.store(1, Ordering::Relaxed);
        stats.active_hosts_tls.store(1, Ordering::Relaxed);
        stats.active_tunnels.store(3, Ordering::Relaxed);
        stats.active_tunnels_plain.store(2, Ordering::Relaxed);
        stats.active_tunnels_tls.store(1, Ordering::Relaxed);
        stats.total_tunnels.store(11, Ordering::Relaxed);
        stats.bytes_relayed.store(4096, Ordering::Relaxed);
        stats.auth_rejections.store(1, Ordering::Relaxed);
        stats.tls_handshake_failures.store(4, Ordering::Relaxed);
        stats.tls_handshake_timeouts.store(2, Ordering::Relaxed);
        stats.conn_limit_drops.store(5, Ordering::Relaxed);

        let (tx, rx) = watch::channel(false);
        let srv = tokio::spawn(run_metrics_server(listener, Arc::clone(&stats), rx));

        let mut s1 = TcpStream::connect(addr).await.unwrap();
        s1.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut out1 = String::new();
        s1.read_to_string(&mut out1).await.unwrap();
        assert!(out1.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(out1.ends_with("\r\n\r\nok\n"));

        let mut s2 = TcpStream::connect(addr).await.unwrap();
        s2.write_all(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut out2 = String::new();
        s2.read_to_string(&mut out2).await.unwrap();
        assert!(out2.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(out2.contains("tetherly_relay_active_hosts 2\n"));
        assert!(out2.contains("tetherly_relay_active_hosts_plain 1\n"));
        assert!(out2.contains("tetherly_relay_active_hosts_tls 1\n"));
        assert!(out2.contains("tetherly_relay_active_tunnels 3\n"));
        assert!(out2.contains("tetherly_relay_active_tunnels_plain 2\n"));
        assert!(out2.contains("tetherly_relay_active_tunnels_tls 1\n"));
        assert!(out2.contains("tetherly_relay_total_tunnels 11\n"));
        assert!(out2.contains("tetherly_relay_bytes_relayed 4096\n"));
        assert!(out2.contains("tetherly_relay_auth_rejections 1\n"));
        assert!(out2.contains("tetherly_relay_tls_handshake_failures 4\n"));
        assert!(out2.contains("tetherly_relay_tls_handshake_timeouts 2\n"));
        assert!(out2.contains("tetherly_relay_conn_limit_drops 5\n"));

        let mut s3 = TcpStream::connect(addr).await.unwrap();
        s3.write_all(b"GET /unknown HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut out3 = String::new();
        s3.read_to_string(&mut out3).await.unwrap();
        assert!(out3.starts_with("HTTP/1.1 404 Not Found\r\n"));

        let _ = tx.send(true);
        let _ = srv.await;
    }

    #[tokio::test]
    async fn metrics_server_drops_excess_connections_past_permit_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stats = Arc::new(RelayServerStats::default());
        let (tx, rx) = watch::channel(false);
        let srv = tokio::spawn(run_metrics_server_with_limit(listener, stats, rx, 2));

        // Hold both permits open by not writing an HTTP request yet.
        let _held1 = TcpStream::connect(addr).await.unwrap();
        let _held2 = TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(40)).await;

        let mut third = TcpStream::connect(addr).await.unwrap();
        let _ = third
            .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await;
        let mut buf = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(1), third.read(&mut buf))
            .await
            .expect("excess metrics connection must close promptly")
            .unwrap_or(0);
        assert_eq!(
            n, 0,
            "expected immediate EOF for connection past permit cap"
        );

        let _ = tx.send(true);
        let _ = srv.await;
    }
}
