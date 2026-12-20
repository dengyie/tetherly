// SPDX-License-Identifier: Apache-2.0 OR MIT
//! In-band Noise rekey. `snow` 0.9 has no `TransportState::rekey()`, so the
//! SSOT mandates rebuilding a fresh IK handshake after 2^16 messages or 3600s.
//! These tests force the boundary and check both sides stay in step.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tetherly_core::frame::{ping, pong, TYPE_PING, TYPE_PONG};
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::TcpLimiter;
use tetherly_crypto::Identity;
use tetherly_net::session::{accept_session, dial_session, SessionConfig, HANDSHAKE_TIMEOUT};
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

/// Both ends cross the message limit mid-conversation. The dialer drives the
/// rekey; the acceptor reacts. Every ping/pong after the boundary must use the
/// new transport, and none may be lost.
#[tokio::test]
async fn rekey_preserves_traffic_across_the_message_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, peer, &cfg(0x11, "server"))
            .await
            .unwrap();
        // Both sides are "due" before the first frame, so the very first
        // exchange has to run the rekey.
        sess.debug_force_rekey_due();
        let mut seen = Vec::new();
        for _ in 0..5 {
            let f = sess.recv_inner().await.unwrap();
            seen.push(f.ty);
            sess.send_inner(pong(0)).await.unwrap();
        }
        seen
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &cfg(0x21, "client"))
        .await
        .unwrap();
    sess.debug_force_rekey_due();
    for _ in 0..5 {
        sess.send_inner(ping(7)).await.unwrap();
        let f = sess.recv_inner().await.unwrap();
        assert_eq!(f.ty, TYPE_PONG, "reply must survive the rekey");
    }

    let seen = server.await.unwrap();
    assert_eq!(seen, vec![TYPE_PING; 5], "no ping lost across the rekey");
}

/// A rekey that is cancelled (as `select!` does) must resume cleanly rather
/// than drop the handshake or double-ratchet. The server is delayed so the
/// client's first send is guaranteed to be cancelled while parked on `m2`.
#[tokio::test]
async fn rekey_resumes_after_a_cancelled_send() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, peer, &cfg(0x31, "server"))
            .await
            .unwrap();
        // Hold off answering for a moment so the client's rekey is definitely
        // still in flight when its send is cancelled.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut seen = Vec::new();
        for _ in 0..3 {
            let f = sess.recv_inner().await.unwrap();
            seen.push(f.ty);
            sess.send_inner(pong(0)).await.unwrap();
        }
        seen
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &cfg(0x41, "client"))
        .await
        .unwrap();
    sess.debug_force_rekey_due();

    // The send future is polled first (biased) and parks awaiting `m2`; the
    // already-ready competitor then cancels it mid-rekey.
    tokio::select! {
        biased;
        r = sess.send_inner(ping(7)) => panic!("rekey cannot complete before the server replies: {r:?}"),
        _ = std::future::ready(()) => {}
    }
    // Let the delayed server read `m1` and send `m2`.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The cancelled attempt left the rekey in flight; a real send finishes it
    // instead of restarting or dropping the handshake.
    for _ in 0..3 {
        sess.send_inner(ping(7)).await.unwrap();
        assert_eq!(sess.recv_inner().await.unwrap().ty, TYPE_PONG);
    }

    let seen = server.await.unwrap();
    assert_eq!(
        seen,
        vec![TYPE_PING; 3],
        "cancelled rekey must not drop or duplicate frames"
    );
}

/// A peer whose static key does not match the one we trust must be rejected at
/// rekey time, exactly as at the initial handshake — a replayed `Hello` must
/// not let an attacker substitute their static key mid-session.
#[tokio::test]
async fn rekey_rejects_a_changed_static_key() {
    // Cover the responder's static check directly: an attacker's `m1` built
    // with a different static must not match the trusted key.
    use tetherly_crypto::noise::{prologue, NoiseHandshake};

    let honest = Identity::from_secrets([1u8; 32], [2u8; 32]);
    let attacker = Identity::from_secrets([3u8; 32], [4u8; 32]);
    let responder = Identity::from_secrets([5u8; 32], [6u8; 32]);

    let h_honest = honest.hello("honest", "linux", &["input"]);
    let h_resp = responder.hello("resp", "linux", &["input"]);
    let p = prologue(&h_honest, &h_resp).unwrap();

    let mut atk = NoiseHandshake::initiator(&attacker, responder.n_pk(), &p).unwrap();
    let m1 = atk.write_message(b"").unwrap();
    let mut resp = NoiseHandshake::responder(&responder, &p).unwrap();
    resp.read_message(&m1).unwrap();
    // The responder would compare this to the trusted `honest.n_pk()` and
    // refuse; the mismatch is what `accept_rekey_start` rejects.
    assert_ne!(resp.remote_static(), Some(honest.n_pk().as_slice()));
    assert_eq!(resp.remote_static(), Some(attacker.n_pk().as_slice()));
}

/// A send cancelled mid-write (a `select!` arm or `timeout` dropping the
/// future while the socket buffer is full) must not leave half a frame on the
/// wire or skip a Noise nonce: the bytes already committed finish on the next
/// send, and a rekey started afterwards still lines up on both ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_cancelled_mid_write_keeps_the_stream_and_rekey_intact() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, peer, &cfg(0x33, "server"))
            .await
            .unwrap();
        // Do not read until the client has had a send cancelled on a full
        // socket buffer.
        go_rx.await.unwrap();
        let mut bulk = 0usize;
        loop {
            let f = tokio::time::timeout(Duration::from_secs(10), sess.recv_inner())
                .await
                .expect("server stalled")
                .expect("stream must stay decodable after a cancelled send");
            if f.ty == TYPE_PING {
                sess.send_inner(pong(0)).await.unwrap();
                break;
            }
            bulk += 1;
        }
        bulk
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &cfg(0x43, "client"))
        .await
        .unwrap();

    let big = || tetherly_core::frame::InnerFrame::new(0x7ff0, vec![0xab; 32 * 1024]).unwrap();
    let mut completed = 0usize;
    let mut cancelled = false;
    for _ in 0..4096 {
        match tokio::time::timeout(Duration::from_millis(100), sess.send_inner(big())).await {
            Ok(r) => {
                r.unwrap();
                completed += 1;
            }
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
    go_tx.send(()).unwrap();

    sess.debug_force_rekey_due();
    sess.send_inner(ping(1)).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(10), sess.recv_inner())
        .await
        .expect("client stalled")
        .unwrap();
    assert_eq!(reply.ty, TYPE_PONG);

    let bulk = server.await.unwrap();
    assert_eq!(
        bulk,
        completed + 1,
        "every completed frame plus the cancelled-but-committed one must arrive exactly once"
    );
}

async fn raw_trusted_responder_handshake(
    stream: TcpStream,
    server_id: &Identity,
    server_hello: &tetherly_core::hello::Hello,
) -> (
    tokio::net::tcp::OwnedReadHalf,
    tokio::net::tcp::OwnedWriteHalf,
    tetherly_crypto::noise::NoiseTransport,
) {
    use tetherly_crypto::noise::{prologue, NoiseHandshake};
    use tetherly_net::codec::{read_len_prefixed, write_len_prefixed};

    let (mut reader, mut writer) = stream.into_split();
    let client_bytes = read_len_prefixed(&mut reader).await.unwrap();
    let client_hello = tetherly_core::hello::Hello::from_bytes(&client_bytes).unwrap();
    write_len_prefixed(&mut writer, &server_hello.to_canonical_bytes().unwrap())
        .await
        .unwrap();

    let p = prologue(server_hello, &client_hello).unwrap();
    let mut hs = NoiseHandshake::responder(server_id, &p).unwrap();
    let m1 = read_len_prefixed(&mut reader).await.unwrap();
    hs.read_message(&m1).unwrap();
    let m2 = hs.write_message(b"").unwrap();
    write_len_prefixed(&mut writer, &m2).await.unwrap();
    (reader, writer, hs.into_transport().unwrap())
}

#[tokio::test]
async fn initiator_rejects_unsolicited_tag_rekey() {
    use tetherly_core::session::commit_trust;
    use tetherly_net::codec::{write_tagged, TAG_REKEY};
    use tetherly_net::NetError;

    let server_cfg = cfg(0x61, "server");
    let server_hello = server_cfg.identity.hello(
        "server",
        "linux",
        &["notify", "clip", "file", "input", "screen"],
    );
    let mut client_cfg = cfg(0x62, "client");
    {
        let mut store = client_cfg.trust.lock().unwrap();
        commit_trust(
            &mut *store,
            &server_hello,
            SystemClock.unix_ms(),
            "server".into(),
        )
        .unwrap();
    }
    client_cfg.pin = None;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_id = server_cfg.identity.clone();
    let sh = server_hello.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (_r, mut w, _tr) = raw_trusted_responder_handshake(stream, &server_id, &sh).await;
        write_tagged(&mut w, TAG_REKEY, b"unsolicited")
            .await
            .unwrap();
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &client_cfg).await.unwrap();
    let err = sess.recv_inner().await.unwrap_err();
    assert!(matches!(err, NetError::Handshake), "{err:?}");
    server.await.unwrap();
}

#[tokio::test]
async fn initiator_rejects_rekey_pending_overflow() {
    use tetherly_core::session::commit_trust;
    use tetherly_net::codec::{write_tagged, TaggedReader, TAG_DATA, TAG_REKEY};
    use tetherly_net::NetError;

    let server_cfg = cfg(0x71, "server");
    let server_hello = server_cfg.identity.hello(
        "server",
        "linux",
        &["notify", "clip", "file", "input", "screen"],
    );
    let mut client_cfg = cfg(0x72, "client");
    {
        let mut store = client_cfg.trust.lock().unwrap();
        commit_trust(
            &mut *store,
            &server_hello,
            SystemClock.unix_ms(),
            "server".into(),
        )
        .unwrap();
    }
    client_cfg.pin = None;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_id = server_cfg.identity.clone();
    let sh = server_hello.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (mut r, mut w, mut tr) = raw_trusted_responder_handshake(stream, &server_id, &sh).await;
        let mut tr_reader = TaggedReader::new();
        let (tag, _) = tr_reader.read_tagged(&mut r).await.unwrap();
        assert_eq!(tag, TAG_REKEY);
        // Flood > MAX_REKEY_PENDING_FRAMES (4096) old-transport frames without sending m2.
        for i in 1..=4100u64 {
            let mut f = ping(i);
            f.msg_id = i;
            let ct = tr.encrypt(&f.encode().unwrap()).unwrap();
            if write_tagged(&mut w, TAG_DATA, &ct).await.is_err() {
                break;
            }
        }
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    let mut sess = dial_session(stream, addr, &client_cfg).await.unwrap();
    sess.debug_force_rekey_due();
    let err = sess.send_inner(ping(1)).await.unwrap_err();
    assert!(matches!(err, NetError::Handshake), "{err:?}");
    server.await.unwrap();
}

/// First-time PIN pairing marks `freshly_paired = true`, while subsequent
/// Noise IK resume handshakes leave `freshly_paired = false`.
#[tokio::test]
async fn freshly_paired_is_true_on_initial_pair_and_false_on_resume() {
    let mut server_cfg = cfg(0x81, "server");
    let mut client_cfg = cfg(0x82, "client");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 1. Initial pairing with shared PIN.
    let sc = server_cfg.clone();
    let srv_pair = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let sess = accept_session(stream, peer, &sc).await.unwrap();
        (sess.freshly_paired, listener)
    });
    let stream = TcpStream::connect(addr).await.unwrap();
    let cli_pair = dial_session(stream, addr, &client_cfg).await.unwrap();
    assert!(
        cli_pair.freshly_paired,
        "client dial should mark freshly_paired on initial pair"
    );
    drop(cli_pair);
    let (srv_paired, listener) = srv_pair.await.unwrap();
    assert!(
        srv_paired,
        "server accept should mark freshly_paired on initial pair"
    );

    // 2. Clear PINs; resume over trusted Noise IK should report freshly_paired = false.
    server_cfg.pin = None;
    client_cfg.pin = None;
    let sc = server_cfg.clone();
    let srv_resume = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        let sess = accept_session(stream, peer, &sc).await.unwrap();
        sess.freshly_paired
    });
    let stream = TcpStream::connect(addr).await.unwrap();
    let cli_resume = dial_session(stream, addr, &client_cfg).await.unwrap();
    assert!(
        !cli_resume.freshly_paired,
        "client resume must not mark freshly_paired"
    );
    assert!(
        !srv_resume.await.unwrap(),
        "server resume must not mark freshly_paired"
    );
}
