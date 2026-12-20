// SPDX-License-Identifier: Apache-2.0 OR MIT
//! A session whose peer stops reading must fail the write loudly, not wedge.
//!
//! This pins the v1.21 "silent black hole": the control session used to `await`
//! a write inside its `select!` body, and `write_tagged`'s trailing `flush()`
//! parks forever once the kernel send buffer fills — so the task went deaf
//! while the **unbounded** queue kept accepting, and every later `notify`
//! reported success while the peer received nothing. `send_bounded` bounds the
//! write, so the same condition now surfaces as `NetError::WriteStalled` and
//! the caller can tear the session down.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tetherly_core::frame::{InnerFrame, INNER_PAYLOAD_MAX, TYPE_PING};
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::TcpLimiter;
use tetherly_crypto::Identity;
use tetherly_net::session::{
    accept_session, dial_session, SessionConfig, HANDSHAKE_TIMEOUT, SESSION_WRITE_TIMEOUT,
};
use tetherly_net::NetError;
use tokio::net::{TcpListener, TcpStream};

fn cfg(seed: u8, name: &str) -> SessionConfig {
    SessionConfig {
        identity: Identity::from_secrets([seed; 32], [seed.wrapping_add(1); 32]),
        name: name.into(),
        platform: "linux".into(),
        trust: Arc::new(Mutex::new(MemoryTrustStore::default())),
        lockout: Arc::new(Mutex::new(LockoutTable::default())),
        tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
        pin: Some(tetherly_core::pin::parse_pin("25170394").unwrap()),
        pin_created_ms: SystemClock.unix_ms(),
        clock: Arc::new(SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        caps: None,
        is_relayed: false,
    }
}

/// A large frame, so a handful of them exhaust the loopback buffers. Kept just
/// under `INNER_PAYLOAD_MAX`: the Noise transport caps a message at 65535 bytes,
/// and the 12-byte inner header plus the 16-byte tag must fit inside it.
fn filler() -> InnerFrame {
    InnerFrame::new(TYPE_PING, vec![0u8; INNER_PAYLOAD_MAX - 64]).unwrap()
}

/// The peer finishes the handshake then never reads again. The writer must get
/// `WriteStalled` **from the write timeout** — not block forever, and not be
/// rescued by some other error.
#[tokio::test]
async fn a_peer_that_stops_reading_yields_write_stalled_not_a_hang() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        // Complete the handshake, then hold the socket open and read nothing:
        // the client's send window closes and its buffer fills.
        let _sess = accept_session(stream, peer, &cfg(0x31, "server"))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(120)).await;
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &cfg(0x41, "client"))
        .await
        .unwrap();

    let mut stalled_after = None;
    // 4096 * 64 KiB = 256 MiB, far beyond any loopback buffer; if the buffer
    // somehow absorbed it all we would loop out and fail honestly below.
    for _ in 0..4096 {
        let t0 = Instant::now();
        match sess.send_bounded(filler()).await {
            Ok(()) => continue,
            Err(NetError::WriteStalled) => {
                stalled_after = Some(t0.elapsed());
                break;
            }
            Err(other) => panic!("expected WriteStalled, got {other:?}"),
        }
    }
    server.abort();

    let stalled_after =
        stalled_after.expect("a peer that never reads must eventually stall the writer");
    assert!(
        stalled_after >= SESSION_WRITE_TIMEOUT,
        "the stall must come from the write timeout ({SESSION_WRITE_TIMEOUT:?}), \
         but the call returned after {stalled_after:?}"
    );
}

/// The other half of the contract: a peer that keeps reading must never be
/// turned into a false failure by the new bound.
#[tokio::test]
async fn a_reading_peer_never_reports_write_stalled() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, peer, &cfg(0x51, "server"))
            .await
            .unwrap();
        for _ in 0..64 {
            sess.recv_inner().await.unwrap();
        }
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &cfg(0x61, "client"))
        .await
        .unwrap();
    for _ in 0..64 {
        sess.send_bounded(filler())
            .await
            .expect("a draining peer must not stall the writer");
    }
    server.await.unwrap();
}

/// A cancelled send can leave committed bytes in the outbox. A later receive
/// must apply the same write budget while finishing those bytes instead of
/// hanging forever before it reads the peer's next frame.
/// Pin a connected socket's send/receive windows below one filler frame
/// (≈64 KiB) before handing it to tokio: the std buffer setters are gone in
/// the current toolchain, so the pin goes through socket2.
fn pinned(stream: std::net::TcpStream) -> TcpStream {
    let socket = socket2::Socket::from(stream);
    socket.set_send_buffer_size(16 * 1024).unwrap();
    socket.set_recv_buffer_size(16 * 1024).unwrap();
    let stream: std::net::TcpStream = socket.into();
    stream.set_nonblocking(true).unwrap();
    TcpStream::from_std(stream).unwrap()
}

#[tokio::test]
async fn recv_path_flush_stall_yields_write_stalled() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        // Pin the receive window below one filler frame (≈64 KiB): the stall
        // boundary is then a property of the socket, not of OS autotuning or
        // runner load.
        let stream = pinned(stream.into_std().unwrap());
        let _sess = accept_session(stream, peer, &cfg(0x71, "server"))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(120)).await;
    });

    let stream = pinned(std::net::TcpStream::connect(addr).unwrap());
    let mut sess = dial_session(stream, addr, &cfg(0x81, "client"))
        .await
        .unwrap();

    // Fill the socket and cancel while send_inner is parked in its write. The
    // frame is already encrypted and committed, so recv_inner must drain it.
    // A genuinely full buffer parks the write indefinitely; the 5 s budget
    // only turns that park into a cancel and never misfires on a slow loopback
    // write the way a 100 ms budget would under CI load.
    let mut cancelled = false;
    for _ in 0..4096 {
        match tokio::time::timeout(Duration::from_secs(5), sess.send_inner(filler())).await {
            Ok(Ok(())) => continue,
            Ok(Err(error)) => panic!("unexpected send error before cancellation: {error:?}"),
            Err(_) => {
                cancelled = true;
                break;
            }
        }
    }
    assert!(
        cancelled,
        "socket buffer never filled; test cannot cancel a write"
    );

    let started = Instant::now();
    let result = tokio::time::timeout(
        SESSION_WRITE_TIMEOUT + Duration::from_secs(1),
        sess.recv_inner(),
    )
    .await
    .expect("recv-path flush must be bounded");
    assert!(
        matches!(result, Err(NetError::WriteStalled)),
        "expected recv-path WriteStalled, got {result:?}"
    );
    assert!(
        started.elapsed() >= SESSION_WRITE_TIMEOUT,
        "the stall must come from the write timeout ({SESSION_WRITE_TIMEOUT:?}), but returned after {:?}",
        started.elapsed()
    );

    server.abort();
}
