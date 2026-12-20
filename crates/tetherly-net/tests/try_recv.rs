// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Non-blocking inbound frame drain (`try_recv_inner`) & TCP low-latency tuning tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tetherly_core::frame::{ping, pong, TYPE_PING, TYPE_PONG};
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::TcpLimiter;
use tetherly_crypto::Identity;
use tetherly_net::session::{
    accept_session, configure_low_latency_tcp, dial_session, SessionConfig, HANDSHAKE_TIMEOUT,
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

#[tokio::test]
async fn try_recv_inner_drains_burst_non_blockingly() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let client_task = tokio::spawn(async move {
        let stream = TcpStream::connect(addr).await.unwrap();
        configure_low_latency_tcp(&stream);
        let mut sess = dial_session(stream, addr, &cfg(0x11, "client"))
            .await
            .unwrap();
        for i in 1..=50u64 {
            sess.send_inner(ping(i)).await.unwrap();
        }
        let _ = ready_tx.send(());
        tokio::time::sleep(Duration::from_millis(200)).await;
    });

    let (stream, peer) = listener.accept().await.unwrap();
    configure_low_latency_tcp(&stream);
    let mut sess = accept_session(stream, peer, &cfg(0x12, "server"))
        .await
        .unwrap();
    ready_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    let first = sess.recv_inner().await.unwrap();
    assert_eq!(first.ty, TYPE_PING);
    let mut drained = vec![first];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while drained.len() < 50 && tokio::time::Instant::now() < deadline {
        while let Some(f) = sess.try_recv_inner().unwrap() {
            drained.push(f);
        }
        if drained.len() < 50 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    assert_eq!(drained.len(), 50, "must drain all 50 queued frames");
    assert!(sess.try_recv_inner().unwrap().is_none());

    client_task.await.unwrap();
}

#[tokio::test]
async fn try_recv_inner_handles_partial_frame_without_losing_bytes() {
    use tetherly_core::session::commit_trust;
    use tetherly_net::codec::{write_len_prefixed, write_tagged, TaggedReader, TAG_DATA};
    use tokio::io::AsyncWriteExt;

    let server_cfg = cfg(0x21, "server");
    let server_hello = server_cfg.identity.hello(
        "server",
        "linux",
        &["notify", "clip", "file", "input", "screen"],
    );
    let mut client_cfg = cfg(0x22, "client");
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

    let (part1_tx, part1_rx) = tokio::sync::oneshot::channel();
    let (allow_part2_tx, allow_part2_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        configure_low_latency_tcp(&stream);
        let (mut reader, mut writer) = stream.into_split();
        let client_bytes = tetherly_net::codec::read_len_prefixed(&mut reader)
            .await
            .unwrap();
        let client_hello = tetherly_core::hello::Hello::from_bytes(&client_bytes).unwrap();
        write_len_prefixed(&mut writer, &sh.to_canonical_bytes().unwrap())
            .await
            .unwrap();
        let p = tetherly_crypto::noise::prologue(&sh, &client_hello).unwrap();
        let mut hs = tetherly_crypto::noise::NoiseHandshake::responder(&server_id, &p).unwrap();
        let m1 = tetherly_net::codec::read_len_prefixed(&mut reader)
            .await
            .unwrap();
        hs.read_message(&m1).unwrap();
        let m2 = hs.write_message(b"").unwrap();
        write_len_prefixed(&mut writer, &m2).await.unwrap();
        let mut tr = hs.into_transport().unwrap();

        // Send frame 1 complete, then half of frame 2, sleep, then rest of frame 2.
        let mut f1 = ping(101);
        f1.msg_id = 1;
        let ct1 = tr.encrypt(&f1.encode().unwrap()).unwrap();
        write_tagged(&mut writer, TAG_DATA, &ct1).await.unwrap();

        let mut f2 = ping(202);
        f2.msg_id = 2;
        let ct2 = tr.encrypt(&f2.encode().unwrap()).unwrap();
        let mut wire2 = Vec::with_capacity(5 + ct2.len());
        wire2.push(TAG_DATA);
        wire2.extend_from_slice(&(ct2.len() as u32).to_be_bytes());
        wire2.extend_from_slice(&ct2);
        let split = wire2.len() / 2;
        writer.write_all(&wire2[..split]).await.unwrap();
        writer.flush().await.unwrap();
        let _ = part1_tx.send(());
        let _ = allow_part2_rx.await;
        writer.write_all(&wire2[split..]).await.unwrap();
        writer.flush().await.unwrap();
        // Keep socket alive briefly so EOF doesn't race.
        let _ = TaggedReader::new().read_tagged(&mut reader).await;
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    configure_low_latency_tcp(&stream);
    let mut sess = dial_session(stream, addr, &client_cfg).await.unwrap();
    part1_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;

    let f1 = sess.recv_inner().await.unwrap();
    assert_eq!(tetherly_core::frame::decode_unix_ms(&f1.payload), Some(101));
    // Frame 2 is partial: must return Ok(None) cleanly without corrupting reader state.
    assert!(sess.try_recv_inner().unwrap().is_none());
    let _ = allow_part2_tx.send(());

    // Async recv_inner completes frame 2 seamlessly once rest arrives.
    let f2 = tokio::time::timeout(Duration::from_secs(2), sess.recv_inner())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(tetherly_core::frame::decode_unix_ms(&f2.payload), Some(202));
    drop(sess);
    let _ = server.await;
}

#[tokio::test]
async fn try_recv_inner_yields_at_rekey_tag_and_resumes_cleanly() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let (step_tx, step_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        configure_low_latency_tcp(&stream);
        let mut sess = accept_session(stream, peer, &cfg(0x31, "server"))
            .await
            .unwrap();
        let f1 = sess.recv_inner().await.unwrap();
        assert_eq!(f1.ty, TYPE_PING);
        sess.send_inner(pong(1)).await.unwrap();
        sess.send_inner(pong(2)).await.unwrap();
        let _ = step_tx.send(());

        // Client now forces rekey; handle rekey and echo.
        let f2 = sess.recv_inner().await.unwrap();
        assert_eq!(f2.ty, TYPE_PING);
        sess.send_inner(pong(3)).await.unwrap();
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    configure_low_latency_tcp(&stream);
    let mut sess = dial_session(stream, addr, &cfg(0x32, "client"))
        .await
        .unwrap();
    sess.send_inner(ping(1)).await.unwrap();
    step_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(15)).await;

    let first_pong = sess.recv_inner().await.unwrap();
    assert_eq!(first_pong.ty, TYPE_PONG);
    let mut count = 1usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while count < 2 && tokio::time::Instant::now() < deadline {
        while let Some(f) = sess.try_recv_inner().unwrap() {
            assert_eq!(f.ty, TYPE_PONG);
            count += 1;
        }
        if count < 2 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    assert_eq!(count, 2);

    // Force rekey on client: try_recv_inner must return Ok(None) while rekey is due
    // and recv_inner/send_inner must complete the rekey intact.
    sess.debug_force_rekey_due();
    assert!(sess.try_recv_inner().unwrap().is_none());
    sess.send_inner(ping(2)).await.unwrap();
    let f3 = sess.recv_inner().await.unwrap();
    assert_eq!(tetherly_core::frame::decode_unix_ms(&f3.payload), Some(3));
    server.await.unwrap();
}

#[tokio::test]
async fn try_recv_inner_leaves_eof_for_async_recv_inner() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.unwrap();
        configure_low_latency_tcp(&stream);
        let mut sess = accept_session(stream, peer, &cfg(0x41, "server"))
            .await
            .unwrap();
        sess.send_inner(pong(9)).await.unwrap();
        // Close immediately.
        drop(sess);
    });

    let stream = TcpStream::connect(addr).await.unwrap();
    configure_low_latency_tcp(&stream);
    let mut sess = dial_session(stream, addr, &cfg(0x42, "client"))
        .await
        .unwrap();
    server.await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    let f = sess.recv_inner().await.unwrap();
    assert_eq!(tetherly_core::frame::decode_unix_ms(&f.payload), Some(9));
    // At EOF: try_recv_inner returns Ok(None), leaving EOF for async recv_inner.
    assert!(sess.try_recv_inner().unwrap().is_none());
    let err = sess.recv_inner().await.unwrap_err();
    assert!(
        matches!(err, NetError::Io(_)) && err.to_string().contains("stream closed during header"),
        "expected stream closed during header error, got: {err:?}"
    );
}
