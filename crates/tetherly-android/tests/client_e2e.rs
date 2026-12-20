// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Host-side end-to-end: the Android client dials a real `accept_session`
//! server (the desktop's control path), pairs with the PIN, and delivers a
//! `notify.push`. Runs on every CI platform — no Android toolchain needed.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tetherly_android::{
    AndroidClient, MirrorHostHandle, RemoteViewerHandle, SessionHandle, MIRROR_ERROR, RD_ERROR,
};
use tetherly_core::ports::{Clock, MemoryTrustStore, SystemClock};
use tetherly_core::session::LockoutTable;
use tetherly_core::{NotifyPush, TcpLimiter};
use tetherly_crypto::Identity;
use tetherly_net::session::{accept_session, SessionConfig, HANDSHAKE_TIMEOUT};
use tetherly_net::SessionEvent;
use tokio::net::TcpListener;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Bounds peak concurrent Argon2id (64 MiB, t=3) pairing derivations across
/// parallel test tasks while keeping every test's pairing 100% real.
static PAIR_CONCURRENCY: OnceLock<Arc<Semaphore>> = OnceLock::new();
static RD_AUDIO_TEST_LOCK: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();

async fn acquire_rd_audio_lock() -> tokio::sync::OwnedMutexGuard<()> {
    RD_AUDIO_TEST_LOCK
        .get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
        .lock_owned()
        .await
}

const CONNECT_WAIT: Duration = Duration::from_secs(30);
const SUBCHANNEL_WAIT: Duration = Duration::from_secs(15);

async fn acquire_pair_permit() -> OwnedSemaphorePermit {
    PAIR_CONCURRENCY
        .get_or_init(|| Arc::new(Semaphore::new(2)))
        .clone()
        .acquire_owned()
        .await
        .expect("pair concurrency semaphore")
}

async fn wait_connected(handle: &SessionHandle, context: &str) {
    let deadline = Instant::now() + CONNECT_WAIT;
    while handle.connected_peer().is_none() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        handle.connected_peer().is_some(),
        "{context}: client should connect within {CONNECT_WAIT:?} (state={}, err={:?})",
        handle.state_code(),
        handle.last_error()
    );
}

async fn wait_connected_with_ports(
    handle: &SessionHandle,
    scr_port: u16,
    inp_port: u16,
    context: &str,
) {
    let deadline = Instant::now() + CONNECT_WAIT;
    while (handle.connected_peer().is_none()
        || handle.peer_ports().screen_port != scr_port
        || handle.peer_ports().input_port != inp_port)
        && Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        handle.connected_peer().is_some(),
        "{context}: client should connect within {CONNECT_WAIT:?} (state={}, err={:?})",
        handle.state_code(),
        handle.last_error()
    );
    let ports = handle.peer_ports();
    assert_eq!(
        ports.screen_port,
        scr_port,
        "{context}: screen_port mismatch (state={}, err={:?})",
        handle.state_code(),
        handle.last_error()
    );
    assert_eq!(
        ports.input_port,
        inp_port,
        "{context}: input_port mismatch (state={}, err={:?})",
        handle.state_code(),
        handle.last_error()
    );
}

async fn wait_viewer_state(viewer: &RemoteViewerHandle, target: i32, context: &str) {
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let code = viewer.state_code();
        if code == target || (target != RD_ERROR && code == RD_ERROR) || Instant::now() >= deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        viewer.state_code(),
        target,
        "{context}: viewer state={} expected {target}, err={:?}",
        viewer.state_code(),
        viewer.last_error()
    );
}

async fn wait_mirror_state(mirror: &MirrorHostHandle, target: i32, context: &str) {
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let code = mirror.state_code();
        if code == target
            || (target != MIRROR_ERROR && code == MIRROR_ERROR)
            || Instant::now() >= deadline
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        mirror.state_code(),
        target,
        "{context}: mirror state={} expected {target}, err={:?}",
        mirror.state_code(),
        mirror.last_error()
    );
}

fn pin() -> [u8; 8] {
    tetherly_core::pin::parse_pin("25170394").unwrap()
}

fn server_cfg() -> SessionConfig {
    SessionConfig {
        identity: Identity::from_secrets([0x11; 32], [0x12; 32]),
        name: "desktop".into(),
        platform: "windows".into(),
        trust: Arc::new(Mutex::new(MemoryTrustStore::default())),
        lockout: Arc::new(Mutex::new(LockoutTable::default())),
        tcp_limiter: Arc::new(Mutex::new(TcpLimiter::default())),
        pin: Some(pin()),
        pin_created_ms: SystemClock.unix_ms(),
        clock: Arc::new(SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        is_relayed: false,
        caps: None,
    }
}

#[tokio::test]
async fn android_client_pairs_and_delivers_notify() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &server_cfg()).await.unwrap();
        match sess.recv_event().await.unwrap() {
            SessionEvent::Notify(n) => (n.app_id, n.body, n.app_name),
            other => panic!("expected notify, got {other:?}"),
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-e2e-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected(&handle, "notify").await;
    drop(pair_permit);

    let push = NotifyPush {
        uid: "e2e-1".into(),
        app_id: "com.example.sms".into(),
        app_name: "Messages".into(),
        title: "网易".into(),
        body: "【网易】验证码：868740".into(),
        ts: 42,
        actions: vec!["copy".into()],
    };
    assert!(handle.notify(push), "queued while connected");

    let (app_id, body, app_name) = tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .expect("notify server timed out")
        .unwrap();
    assert_eq!(app_id, "com.example.sms");
    assert_eq!(app_name, "Messages");
    assert_eq!(body, "【网易】验证码：868740");

    // Pairing committed trust, so a relaunch resumes without the PIN.
    assert!(
        dir.join("trusted.json").exists(),
        "trust must be persisted after pairing"
    );

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// M1.1 harness must work against a real session: a server that answers pings
/// with pongs, so `rtt_bench` collects the requested samples and `percentile`
/// orders them. Verifies the harness itself (the number is transport-dependent).
#[tokio::test]
async fn rtt_bench_collects_samples_against_pong_server() {
    use tetherly_android::percentile;
    use tetherly_core::frame::pong;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &server_cfg()).await.unwrap();
        // Answer a bounded number of pings; the client sends `count`.
        for _ in 0..16 {
            match sess.recv_event().await.unwrap() {
                SessionEvent::Ping(ts) => {
                    sess.send_inner(pong(ts)).await.unwrap();
                }
                other => panic!("expected ping, got {other:?}"),
            }
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-bench-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let samples = tetherly_android::rtt_bench(
        format!("127.0.0.1:{port}").parse().unwrap(),
        dir.clone(),
        "android-test",
        Some(pin()),
        16,
        Duration::from_millis(1),
    )
    .await
    .expect("bench runs against a live pong server");
    drop(pair_permit);

    assert_eq!(samples.len(), 16, "one sample per answered ping");
    let p50 = percentile(&samples, 0.50).unwrap();
    let p95 = percentile(&samples, 0.95).unwrap();
    assert!(p50 <= p95, "p50 must not exceed p95");
    assert!(p95 < 1_000_000, "localhost RTT stays well under 1s");

    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .expect("pong server timed out")
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The desktop can answer a phone notification in place: it sends `notify.reply`
/// and the client's inbox surfaces it exactly once, addressed to the notification.
#[tokio::test]
async fn android_client_receives_a_quick_reply_once() {
    use tetherly_core::frame::NotifyReply;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &server_cfg()).await.unwrap();
        let reply = NotifyReply {
            uid: "e2e-reply".into(),
            app_id: "com.example.sms".into(),
            text: "收到,马上回电".into(),
        };
        sess.send_inner(reply.to_frame().unwrap()).await.unwrap();
        // Keep the session alive until the client drains and stops, or timeout.
        let _ = tokio::time::timeout(Duration::from_secs(30), done_rx).await;
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-reply-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected(&handle, "quick_reply").await;
    drop(pair_permit);

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let replies = loop {
        let r = handle.take_replies();
        if !r.is_empty() {
            break r;
        }
        if Instant::now() >= deadline {
            panic!(
                "reply did not arrive within {SUBCHANNEL_WAIT:?}: state={}, err={:?}",
                handle.state_code(),
                handle.last_error()
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].uid, "e2e-reply");
    assert_eq!(replies[0].app_id, "com.example.sms");
    assert_eq!(replies[0].text, "收到,马上回电");
    // Drained exactly once: the Kotlin layer fires the action a single time.
    assert!(handle.take_replies().is_empty());

    let _ = done_tx.send(());
    handle.stop();
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, server).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_remote_viewer_receives_h264_and_sends_input() {
    use tetherly_android::{RemoteViewerHandle, RD_CONTROLLING, RD_IDLE};
    use tetherly_core::frame::{
        CapsUpdate, TYPE_REMOTE_SESSION_CLOSE, TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::{
        ControlMsg, InputEvent, InputKind, PixelFormat, RemoteSessionCloseFrame,
        RemoteSessionDirection, RemoteSessionRequestFrame, RemoteSessionRespFrame,
        ScreenDisplayInfo, ScreenDisplaysFrame, ScreenFrame, ScreenRect, BTN_LEFT,
        SCREEN_COMPRESS_H264, TYPE_SCREEN_CONTROL,
    };

    let shared_cfg = server_cfg();

    let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_listener.local_addr().unwrap().port();
    let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_listener.local_addr().unwrap().port();
    let inp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inp_port = inp_listener.local_addr().unwrap().port();

    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;

    let mut inp_cfg = shared_cfg.clone();
    inp_cfg.pin = None;
    inp_cfg.resume_only = true;
    inp_cfg.screen_only = false;

    let ctl_task = tokio::spawn(async move {
        let (stream, addr) = ctl_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps_frame = CapsUpdate {
            caps: vec![
                format!("screenport={scr_port}"),
                format!("inputport={inp_port}"),
                "screencodecs=h264".into(),
            ],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps_frame).await.unwrap();

        let req = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                break RemoteSessionRequestFrame::from_frame(&f).unwrap();
            }
        };
        assert_eq!(req.effective_direction(), RemoteSessionDirection::Standard);

        let resp = RemoteSessionRespFrame {
            session_id: req.session_id.clone(),
            accepted: true,
            reject_reason: None,
            screen_width: 1280,
            screen_height: 720,
            keymap_profile: Some("identity".into()),
            timestamp_ms: 100,
        };
        sess.send_inner(resp.to_frame().unwrap()).await.unwrap();

        let close = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_CLOSE {
                break RemoteSessionCloseFrame::from_frame(&f).unwrap();
            }
        };
        assert_eq!(close.session_id, req.session_id);
    });

    let sample_idr = vec![
        0u8, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0, 0, 0, 1, 0x65, 0x88, 0x84,
    ];
    let sample_idr_clone = sample_idr.clone();
    let scr_task = tokio::spawn(async move {
        let (stream, addr) = scr_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &scr_cfg).await.unwrap();

        let mut saw_preset = false;
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_SCREEN_CONTROL {
                match ControlMsg::from_frame(&f).unwrap() {
                    ControlMsg::SetStreamEncoder { codec: 2, .. } => saw_preset = true,
                    ControlMsg::Start => break,
                    _ => {}
                }
            }
        }
        assert!(saw_preset, "viewer must send SetStreamEncoder before Start");

        let displays = ScreenDisplaysFrame {
            active_display_id: 0,
            displays: vec![ScreenDisplayInfo::new(
                0,
                "Primary 1",
                1280,
                720,
                100,
                true,
                false,
            )],
        };
        sess.send_inner(displays.to_frame().unwrap()).await.unwrap();

        let sf = ScreenFrame {
            seq: 1,
            rect: ScreenRect::new(0, 0, 1280, 720).unwrap(),
            format: PixelFormat::Rgba8,
            codec_tag: SCREEN_COMPRESS_H264,
            stride: 0,
            bytes: sample_idr_clone,
        };
        for frame in sf.to_frames().unwrap() {
            sess.send_inner(frame).await.unwrap();
        }

        loop {
            match sess.recv_inner().await {
                Ok(f) if f.ty == TYPE_SCREEN_CONTROL => {
                    if matches!(ControlMsg::from_frame(&f), Ok(ControlMsg::Stop)) {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });

    let inp_task = tokio::spawn(async move {
        let (stream, addr) = inp_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
        let mut kinds = Vec::new();
        while let Ok(f) = sess.recv_inner().await {
            if let Ok(ev) = InputEvent::from_frame(&f) {
                let is_leave = matches!(ev.kind, InputKind::Leave);
                kinds.push(ev.kind);
                if is_leave {
                    break;
                }
            }
        }
        kinds
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-rd-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-rd-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected_with_ports(&handle, scr_port, inp_port, "rd_viewer").await;
    drop(pair_permit);

    let viewer = RemoteViewerHandle::start(&handle, "smooth".into()).unwrap();
    wait_viewer_state(&viewer, RD_CONTROLLING, "rd_viewer start").await;
    assert_eq!(viewer.screen_size(), (1280, 720));

    let pkt = tokio::task::spawn_blocking({
        let v = viewer.clone();
        move || v.poll_h264_packed(0, SUBCHANNEL_WAIT)
    })
    .await
    .unwrap();
    assert!(
        pkt.len() > 28,
        "expected H.264 packet, got {} bytes (state={}, err={:?})",
        pkt.len(),
        viewer.state_code(),
        viewer.last_error()
    );
    let gen = u64::from_le_bytes(pkt[0..8].try_into().unwrap());
    let seq = u64::from_le_bytes(pkt[8..16].try_into().unwrap());
    let w = u32::from_le_bytes(pkt[16..20].try_into().unwrap());
    let h = u32::from_le_bytes(pkt[20..24].try_into().unwrap());
    let flags = u32::from_le_bytes(pkt[24..28].try_into().unwrap());
    assert!(gen >= 1);
    assert_eq!(seq, 1);
    assert_eq!((w, h), (1280, 720));
    assert_eq!(flags, 0b11, "expected is_idr + is_h264");
    assert_eq!(&pkt[28..], sample_idr.as_slice());

    let displays_json = viewer.displays_json();
    assert!(displays_json.contains("Primary 1"), "{displays_json}");

    viewer.send_move(2500, 3500);
    viewer.send_button(BTN_LEFT, true);
    viewer.send_key(0x41, true, 0);
    viewer.send_text("中");
    tokio::time::sleep(Duration::from_millis(80)).await;

    viewer.stop();
    wait_viewer_state(&viewer, RD_IDLE, "rd_viewer stop").await;

    tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task)
        .await
        .expect("rd_viewer ctl_task timed out")
        .unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, scr_task)
        .await
        .expect("rd_viewer scr_task timed out")
        .unwrap();
    let rx_kinds = tokio::time::timeout(SUBCHANNEL_WAIT, inp_task)
        .await
        .expect("rd_viewer inp_task timed out")
        .unwrap();
    assert!(rx_kinds.iter().any(|k| matches!(k, InputKind::Enter)));
    assert!(rx_kinds
        .iter()
        .any(|k| matches!(k, InputKind::Move { x: 2500, y: 3500 })));
    assert!(rx_kinds.iter().any(|k| matches!(
        k,
        InputKind::Button {
            mask: BTN_LEFT,
            down: true
        }
    )));
    assert!(rx_kinds.iter().any(|k| matches!(
        k,
        InputKind::Key {
            code: 0x41,
            down: true,
            mods: 0
        }
    )));
    assert!(rx_kinds
        .iter()
        .any(|k| matches!(k, InputKind::Unicode { codepoint } if *codepoint == '中' as u32)));
    assert!(rx_kinds.iter().any(|k| matches!(k, InputKind::Leave)));

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_mirror_host_pushes_h264_and_receives_reverse_control() {
    use tetherly_android::{MirrorHostConfig, MirrorHostHandle, MIRROR_IDLE, MIRROR_STREAMING};
    use tetherly_core::frame::{
        CapsUpdate, TYPE_REMOTE_SESSION_CLOSE, TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::{
        parse_session_cap, ControlMsg, InputEvent, RemoteSessionCloseFrame, RemoteSessionDirection,
        RemoteSessionRequestFrame, RemoteSessionRespFrame, ScreenAssembler, DEVICE_ACTION_BACK,
        INPUT_ROLE_TARGET_CAP, INPUT_TOUCH_CAP, MOBILE_ACTIONS_CAP, SCREEN_COMPRESS_H264,
        SCREEN_ROLE_SOURCE_CAP, TOUCH_ACTION_DOWN, TYPE_SCREEN_FRAME,
    };

    let shared_cfg = server_cfg();

    let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_listener.local_addr().unwrap().port();
    let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_listener.local_addr().unwrap().port();
    let inp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inp_port = inp_listener.local_addr().unwrap().port();

    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;

    let mut inp_cfg = shared_cfg.clone();
    inp_cfg.pin = None;
    inp_cfg.resume_only = true;
    inp_cfg.screen_only = false;

    let ctl_task = tokio::spawn(async move {
        let (stream, addr) = ctl_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps_frame = CapsUpdate {
            caps: vec![
                format!("screenport={scr_port}"),
                format!("inputport={inp_port}"),
            ],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps_frame).await.unwrap();

        let req = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                break RemoteSessionRequestFrame::from_frame(&f).unwrap();
            }
        };
        assert_eq!(
            req.effective_direction(),
            RemoteSessionDirection::PushMirror
        );
        assert_eq!(req.allow_control, Some(true));

        let resp = RemoteSessionRespFrame {
            session_id: req.session_id.clone(),
            accepted: true,
            reject_reason: None,
            screen_width: 1080,
            screen_height: 2400,
            keymap_profile: Some("identity".into()),
            timestamp_ms: 200,
        };
        sess.send_inner(resp.to_frame().unwrap()).await.unwrap();

        let close = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_CLOSE {
                break RemoteSessionCloseFrame::from_frame(&f).unwrap();
            }
        };
        assert_eq!(close.session_id, req.session_id);
        req.session_id
    });

    let push_au = vec![0u8, 0, 0, 1, 0x65, 0x11, 0x22, 0x33, 0x44];
    let push_au_clone = push_au.clone();
    let scr_task = tokio::spawn(async move {
        let (stream, addr) = scr_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
        assert!(sess
            .peer_hello
            .caps
            .iter()
            .any(|c| c == SCREEN_ROLE_SOURCE_CAP));
        let sid = parse_session_cap(&sess.peer_hello.caps).expect("session cap on screen");

        sess.send_inner(ControlMsg::KeyframeRequest.to_frame().unwrap())
            .await
            .unwrap();
        sess.send_inner(
            ControlMsg::SetStreamEncoder {
                codec: 2,
                scale_pct: 75,
                fps: 30,
                profile: 2,
                bitrate_kbps: 2000,
                qp_max: 38,
            }
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        let mut asm = ScreenAssembler::new();
        let assembled = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_SCREEN_FRAME {
                if let Some(sf) = asm.push(&f).unwrap() {
                    break sf;
                }
            }
        };
        assert_eq!(assembled.codec_tag, SCREEN_COMPRESS_H264);
        assert_eq!(assembled.rect.w, 1080);
        assert_eq!(assembled.rect.h, 2400);
        assert_eq!(assembled.bytes, push_au_clone);
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while sess.recv_inner().await.is_ok() {}
        })
        .await;
        sid
    });

    let (inp_done_tx, inp_done_rx) = tokio::sync::oneshot::channel();
    let inp_task = tokio::spawn(async move {
        let (stream, addr) = inp_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
        assert!(sess
            .peer_hello
            .caps
            .iter()
            .any(|c| c == INPUT_ROLE_TARGET_CAP));
        assert!(sess.peer_hello.caps.iter().any(|c| c == INPUT_TOUCH_CAP));
        assert!(sess.peer_hello.caps.iter().any(|c| c == MOBILE_ACTIONS_CAP));
        let sid = parse_session_cap(&sess.peer_hello.caps).expect("session cap on input");

        sess.send_inner(
            InputEvent::touch(1, 0, TOUCH_ACTION_DOWN, 5000, 6000, 1000)
                .to_frame()
                .unwrap(),
        )
        .await
        .unwrap();
        sess.send_inner(
            InputEvent::device_action(2, DEVICE_ACTION_BACK)
                .to_frame()
                .unwrap(),
        )
        .await
        .unwrap();
        sess.send_inner(InputEvent::unicode(3, 'A' as u32).to_frame().unwrap())
            .await
            .unwrap();

        let _ = tokio::time::timeout(Duration::from_secs(10), inp_done_rx).await;
        sid
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-mirror-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-mirror-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected_with_ports(&handle, scr_port, inp_port, "mirror_host").await;
    drop(pair_permit);

    let mirror = MirrorHostHandle::start(
        &handle,
        MirrorHostConfig {
            width: 1080,
            height: 2400,
            allow_control: true,
            pull_session_id: None,
        },
    )
    .unwrap();

    wait_mirror_state(&mirror, MIRROR_STREAMING, "mirror_host start").await;

    assert!(mirror.push_h264_frame(1080, 2400, true, push_au));

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let dir_json = loop {
        let s = mirror.take_directive_json();
        if !s.is_empty() && s.contains("2000") {
            break s;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for encoder directive (state={}, err={:?}); last={s}",
                mirror.state_code(),
                mirror.last_error()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(dir_json.contains("\"request_idr\":true"), "{dir_json}");
    assert!(dir_json.contains("\"bitrate_kbps\":2000"), "{dir_json}");

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let mut all_inputs = Vec::new();
    while all_inputs.len() < 3 && Instant::now() < deadline {
        let s = mirror.take_inputs_json();
        if !s.is_empty() {
            let arr: Vec<serde_json::Value> = serde_json::from_str(&s).unwrap();
            all_inputs.extend(arr);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        all_inputs.len(),
        3,
        "expected 3 inputs (state={}, err={:?}): {all_inputs:?}",
        mirror.state_code(),
        mirror.last_error()
    );
    assert_eq!(all_inputs[0]["kind"], "touch");
    assert_eq!(all_inputs[1]["kind"], "device_action");
    assert_eq!(all_inputs[1]["action"], DEVICE_ACTION_BACK);
    assert_eq!(all_inputs[2]["kind"], "unicode");

    mirror.stop();
    let _ = inp_done_tx.send(());
    wait_mirror_state(&mirror, MIRROR_IDLE, "mirror_host stop").await;

    let ctl_sid = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task)
        .await
        .expect("mirror_host ctl_task timed out")
        .unwrap();
    let scr_sid = tokio::time::timeout(SUBCHANNEL_WAIT, scr_task)
        .await
        .expect("mirror_host scr_task timed out")
        .unwrap();
    let inp_sid = tokio::time::timeout(SUBCHANNEL_WAIT, inp_task)
        .await
        .expect("mirror_host inp_task timed out")
        .unwrap();
    assert_eq!(ctl_sid, scr_sid);
    assert_eq!(ctl_sid, inp_sid);

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_client_and_mirror_work_over_blind_relay() {
    use tetherly_android::{
        MirrorHostConfig, MirrorHostHandle, RelayTarget, RemoteViewerHandle, MIRROR_IDLE,
        MIRROR_STREAMING, RD_CONTROLLING, RD_IDLE,
    };
    use tetherly_core::frame::{
        CapsUpdate, TYPE_REMOTE_SESSION_CLOSE, TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::{
        ControlMsg, InputEvent, InputKind, PixelFormat, RemoteSessionCloseFrame,
        RemoteSessionDirection, RemoteSessionRequestFrame, RemoteSessionRespFrame, ScreenAssembler,
        ScreenDisplayInfo, ScreenDisplaysFrame, ScreenFrame, ScreenRect, BTN_LEFT,
        DEVICE_ACTION_BACK, INPUT_ROLE_TARGET_CAP, SCREEN_COMPRESS_H264, SCREEN_ROLE_SOURCE_CAP,
        TOUCH_ACTION_DOWN, TYPE_SCREEN_CONTROL, TYPE_SCREEN_FRAME,
    };
    use tetherly_net::relay::{
        relay_accept, relay_register, run_relay_server, RelayChannel, RelayServerConfig,
    };

    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap().to_string();
    let relay_tok = "relay-tok-e2e".to_string();
    let (relay_stop_tx, relay_stop_rx) = tokio::sync::watch::channel(false);
    let relay_task = tokio::spawn(run_relay_server(
        relay_listener,
        RelayServerConfig {
            token: Some(relay_tok.clone()),
            ..Default::default()
        },
        relay_stop_rx,
    ));

    // Unreachable direct port to force direct -> relay failover.
    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unreachable_direct = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let shared_cfg = server_cfg();
    let desktop_id = shared_cfg.identity.device_id().as_str().to_string();
    let shared_trust = shared_cfg.trust.clone();

    let mut host_ctrl = relay_register(
        &relay_addr,
        &desktop_id,
        Some(&relay_tok),
        Duration::from_secs(5),
    )
    .await
    .unwrap();

    let sample_rd_idr = vec![
        0u8, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0, 0, 0, 1, 0x65, 0x88, 0x84,
    ];
    let sample_mirror_idr = vec![0u8, 0, 0, 1, 0x65, 0x11, 0x22, 0x33, 0x44];

    let (rd_inp_tx, rd_inp_rx) = tokio::sync::oneshot::channel::<Vec<InputKind>>();
    let (mirror_scr_tx, mirror_scr_rx) = tokio::sync::oneshot::channel::<Vec<u8>>();
    let (mirror_inp_done_tx, mirror_inp_done_rx) = tokio::sync::oneshot::channel::<()>();
    let (ctl_done_tx, ctl_done_rx) = tokio::sync::oneshot::channel::<()>();

    let rd_inp_tx = Arc::new(Mutex::new(Some(rd_inp_tx)));
    let mirror_scr_tx = Arc::new(Mutex::new(Some(mirror_scr_tx)));
    let mirror_inp_done_rx = Arc::new(tokio::sync::Mutex::new(Some(mirror_inp_done_rx)));
    let ctl_done_tx = Arc::new(Mutex::new(Some(ctl_done_tx)));

    let host_task = tokio::spawn({
        let relay_addr = relay_addr.clone();
        let relay_tok = relay_tok.clone();
        let sample_rd_idr = sample_rd_idr.clone();
        let rd_inp_tx = rd_inp_tx.clone();
        let mirror_scr_tx = mirror_scr_tx.clone();
        let mirror_inp_done_rx = mirror_inp_done_rx.clone();
        let ctl_done_tx = ctl_done_tx.clone();
        async move {
            let mut synth_seq = 1000u16;
            while let Ok((rdv_id, channel)) = host_ctrl.next_incoming().await {
                synth_seq = synth_seq.saturating_add(1);
                let synth_addr: std::net::SocketAddr =
                    format!("127.0.0.1:{synth_seq}").parse().unwrap();
                let relay_addr = relay_addr.clone();
                let relay_tok = relay_tok.clone();
                let shared_cfg = shared_cfg.clone();
                let shared_trust = shared_trust.clone();
                let sample_rd_idr = sample_rd_idr.clone();
                let rd_inp_tx = rd_inp_tx.clone();
                let mirror_scr_tx = mirror_scr_tx.clone();
                let mirror_inp_done_rx = mirror_inp_done_rx.clone();
                let ctl_done_tx = ctl_done_tx.clone();

                tokio::spawn(async move {
                    let stream = relay_accept(
                        &relay_addr,
                        &rdv_id,
                        Some(&relay_tok),
                        Duration::from_secs(5),
                    )
                    .await
                    .unwrap();

                    match channel {
                        RelayChannel::Control => {
                            let mut sess = accept_session(stream, synth_addr, &shared_cfg)
                                .await
                                .unwrap();
                            let caps_frame = CapsUpdate {
                                caps: vec!["screencodecs=h264".into()],
                                node_name: Some("desktop".into()),
                            }
                            .to_frame()
                            .unwrap();
                            sess.send_inner(caps_frame).await.unwrap();

                            let mut closed_count = 0usize;
                            while let Ok(f) = sess.recv_inner().await {
                                if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                                    let req = RemoteSessionRequestFrame::from_frame(&f).unwrap();
                                    let (w, h) = match req.effective_direction() {
                                        RemoteSessionDirection::Standard => (1280, 720),
                                        RemoteSessionDirection::PushMirror => (1080, 2400),
                                        _ => (1280, 720),
                                    };
                                    let resp = RemoteSessionRespFrame {
                                        session_id: req.session_id,
                                        accepted: true,
                                        reject_reason: None,
                                        screen_width: w,
                                        screen_height: h,
                                        keymap_profile: Some("identity".into()),
                                        timestamp_ms: 100,
                                    };
                                    sess.send_inner(resp.to_frame().unwrap()).await.unwrap();
                                } else if f.ty == TYPE_REMOTE_SESSION_CLOSE {
                                    let _ = RemoteSessionCloseFrame::from_frame(&f).unwrap();
                                    closed_count += 1;
                                    if closed_count >= 2 {
                                        if let Some(tx) = ctl_done_tx.lock().unwrap().take() {
                                            let _ = tx.send(());
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        RelayChannel::Screen => {
                            let mut scr_cfg = shared_cfg.clone();
                            scr_cfg.trust = shared_trust;
                            scr_cfg.pin = None;
                            scr_cfg.resume_only = true;
                            scr_cfg.screen_only = true;
                            let mut sess =
                                accept_session(stream, synth_addr, &scr_cfg).await.unwrap();

                            if sess
                                .peer_hello
                                .caps
                                .iter()
                                .any(|c| c == SCREEN_ROLE_SOURCE_CAP)
                            {
                                let mut asm = ScreenAssembler::new();
                                let assembled = loop {
                                    let f = sess.recv_inner().await.unwrap();
                                    if f.ty == TYPE_SCREEN_FRAME {
                                        if let Some(sf) = asm.push(&f).unwrap() {
                                            break sf;
                                        }
                                    }
                                };
                                if let Some(tx) = mirror_scr_tx.lock().unwrap().take() {
                                    let _ = tx.send(assembled.bytes);
                                }
                                let _ = tokio::time::timeout(Duration::from_secs(10), async {
                                    while sess.recv_inner().await.is_ok() {}
                                })
                                .await;
                            } else {
                                loop {
                                    let f = sess.recv_inner().await.unwrap();
                                    if f.ty == TYPE_SCREEN_CONTROL
                                        && matches!(
                                            ControlMsg::from_frame(&f),
                                            Ok(ControlMsg::Start)
                                        )
                                    {
                                        break;
                                    }
                                }
                                let displays = ScreenDisplaysFrame {
                                    active_display_id: 0,
                                    displays: vec![ScreenDisplayInfo::new(
                                        0,
                                        "Relay Primary",
                                        1280,
                                        720,
                                        100,
                                        true,
                                        false,
                                    )],
                                };
                                sess.send_inner(displays.to_frame().unwrap()).await.unwrap();
                                let sf = ScreenFrame {
                                    seq: 1,
                                    rect: ScreenRect::new(0, 0, 1280, 720).unwrap(),
                                    format: PixelFormat::Rgba8,
                                    codec_tag: SCREEN_COMPRESS_H264,
                                    stride: 0,
                                    bytes: sample_rd_idr,
                                };
                                for frame in sf.to_frames().unwrap() {
                                    sess.send_inner(frame).await.unwrap();
                                }
                                loop {
                                    match sess.recv_inner().await {
                                        Ok(f) if f.ty == TYPE_SCREEN_CONTROL => {
                                            if matches!(
                                                ControlMsg::from_frame(&f),
                                                Ok(ControlMsg::Stop)
                                            ) {
                                                break;
                                            }
                                        }
                                        Ok(_) => {}
                                        Err(_) => break,
                                    }
                                }
                            }
                        }
                        RelayChannel::Input => {
                            let mut inp_cfg = shared_cfg.clone();
                            inp_cfg.trust = shared_trust;
                            inp_cfg.pin = None;
                            inp_cfg.resume_only = true;
                            inp_cfg.screen_only = false;
                            let mut sess =
                                accept_session(stream, synth_addr, &inp_cfg).await.unwrap();

                            if sess
                                .peer_hello
                                .caps
                                .iter()
                                .any(|c| c == INPUT_ROLE_TARGET_CAP)
                            {
                                sess.send_inner(
                                    InputEvent::touch(1, 0, TOUCH_ACTION_DOWN, 4200, 7800, 900)
                                        .to_frame()
                                        .unwrap(),
                                )
                                .await
                                .unwrap();
                                sess.send_inner(
                                    InputEvent::device_action(2, DEVICE_ACTION_BACK)
                                        .to_frame()
                                        .unwrap(),
                                )
                                .await
                                .unwrap();
                                let rx = mirror_inp_done_rx.lock().await.take();
                                if let Some(rx) = rx {
                                    let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
                                }
                            } else {
                                let mut kinds = Vec::new();
                                while let Ok(f) = sess.recv_inner().await {
                                    if let Ok(ev) = InputEvent::from_frame(&f) {
                                        let is_leave = matches!(ev.kind, InputKind::Leave);
                                        kinds.push(ev.kind);
                                        if is_leave {
                                            break;
                                        }
                                    }
                                }
                                if let Some(tx) = rd_inp_tx.lock().unwrap().take() {
                                    let _ = tx.send(kinds);
                                }
                            }
                        }
                        RelayChannel::File => {}
                    }
                });
            }
        }
    });

    let dir =
        std::env::temp_dir().join(format!("tetherly-android-relay-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client =
        AndroidClient::load_or_create_with_platform(dir.clone(), "android-relay-e2e", "android")
            .unwrap();
    let handle = client
        .start_multi_with_relay(
            vec![unreachable_direct],
            Some(RelayTarget {
                relay_addr: relay_addr.clone(),
                target_device_id: Some(desktop_id.clone()),
                relay_token: Some(relay_tok.clone()),
            }),
            Some(pin()),
            false,
        )
        .unwrap();

    wait_connected(&handle, "blind_relay").await;
    drop(pair_permit);
    assert_eq!(handle.route_kind(), "Relay");
    assert_eq!(
        handle.active_addr(),
        None,
        "relay IP must never be exposed as direct addr"
    );
    assert_eq!(handle.active_endpoint(), relay_addr);

    // 1) Remote Desktop viewer over blind relay.
    let viewer = RemoteViewerHandle::start(&handle, "smooth".into()).unwrap();
    wait_viewer_state(&viewer, RD_CONTROLLING, "blind_relay rd_viewer start").await;
    let pkt = tokio::task::spawn_blocking({
        let v = viewer.clone();
        move || v.poll_h264_packed(0, SUBCHANNEL_WAIT)
    })
    .await
    .unwrap();
    assert!(
        pkt.len() > 28,
        "expected relay RD packet, got {} bytes (state={}, err={:?})",
        pkt.len(),
        viewer.state_code(),
        viewer.last_error()
    );
    assert_eq!(&pkt[28..], sample_rd_idr.as_slice());

    viewer.send_move(1234, 5678);
    viewer.send_button(BTN_LEFT, true);
    tokio::time::sleep(Duration::from_millis(50)).await;
    viewer.stop();
    wait_viewer_state(&viewer, RD_IDLE, "blind_relay rd_viewer stop").await;

    let rd_kinds = tokio::time::timeout(SUBCHANNEL_WAIT, rd_inp_rx)
        .await
        .expect("blind_relay rd_inp_rx timed out")
        .unwrap();
    assert!(rd_kinds
        .iter()
        .any(|k| matches!(k, InputKind::Move { x: 1234, y: 5678 })));
    assert!(rd_kinds.iter().any(|k| matches!(
        k,
        InputKind::Button {
            mask: BTN_LEFT,
            down: true
        }
    )));

    // 2) Reverse mirror H.264 + touch control over blind relay.
    let mirror = MirrorHostHandle::start(
        &handle,
        MirrorHostConfig {
            width: 1080,
            height: 2400,
            allow_control: true,
            pull_session_id: None,
        },
    )
    .unwrap();
    wait_mirror_state(&mirror, MIRROR_STREAMING, "blind_relay mirror start").await;
    assert!(mirror.push_h264_frame(1080, 2400, true, sample_mirror_idr.clone()));

    let received_mirror_au = tokio::time::timeout(SUBCHANNEL_WAIT, mirror_scr_rx)
        .await
        .expect("blind_relay mirror_scr_rx timed out")
        .unwrap();
    assert_eq!(received_mirror_au, sample_mirror_idr);

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let mut all_inputs = Vec::new();
    while all_inputs.len() < 2 && Instant::now() < deadline {
        let s = mirror.take_inputs_json();
        if !s.is_empty() {
            let arr: Vec<serde_json::Value> = serde_json::from_str(&s).unwrap();
            all_inputs.extend(arr);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        all_inputs.len(),
        2,
        "expected 2 mirror inputs (state={}, err={:?}): {all_inputs:?}",
        mirror.state_code(),
        mirror.last_error()
    );
    assert_eq!(all_inputs[0]["kind"], "touch");
    assert_eq!(all_inputs[0]["x"], 4200);
    assert_eq!(all_inputs[1]["kind"], "device_action");
    assert_eq!(all_inputs[1]["action"], DEVICE_ACTION_BACK);

    mirror.stop();
    let _ = mirror_inp_done_tx.send(());
    wait_mirror_state(&mirror, MIRROR_IDLE, "blind_relay mirror stop").await;

    tokio::time::timeout(SUBCHANNEL_WAIT, ctl_done_rx)
        .await
        .expect("blind_relay ctl_done_rx timed out")
        .unwrap();

    handle.stop();
    let _ = relay_stop_tx.send(true);
    host_task.abort();
    let _ = host_task.await;
    let _ = relay_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_receives_file_and_apk_from_desktop_over_45718() {
    use tetherly_core::frame::{
        FileDecision, FileDone, FileMeta, FileOffer, TYPE_FILE_ACCEPT, TYPE_FILE_DONE,
    };
    use tetherly_core::hex_sha256;
    use tetherly_crypto::file_token;
    use tetherly_net::filechan::send_chunks_from;
    use tokio::net::TcpStream;

    let mut shared_cfg = server_cfg();
    shared_cfg.caps = Some(vec!["fileport=0".into()]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let apk_bytes = b"PK\x03\x04fake-android-apk-payload-0123456789".to_vec();
    let txt_bytes = b"hello from desktop over 45718\n".to_vec();
    let apk_sha = hex_sha256(&apk_bytes);
    let txt_sha = hex_sha256(&txt_bytes);
    let apk_bytes_srv = apk_bytes.clone();
    let txt_bytes_srv = txt_bytes.clone();

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        assert!(
            sess.peer_hello.caps.iter().any(|c| c == "file"),
            "phone must advertise 'file' cap"
        );
        let file_port: u16 = sess
            .peer_hello
            .caps
            .iter()
            .find_map(|c| c.strip_prefix("fileport=").and_then(|s| s.parse().ok()))
            .expect("phone must advertise bound fileport=<port> in Hello.caps");
        assert_ne!(file_port, 0);

        let hh = *sess.handshake_hash();

        // 1) Send a regular file with path traversal in offer name -> sanitized to "notes.txt".
        let tid_txt = "tr_txt_1".to_string();
        let offer_txt = FileOffer {
            transfer_id: tid_txt.clone(),
            files: vec![FileMeta {
                name: "../../evil/notes.txt".into(),
                size: txt_bytes_srv.len() as u64,
                sha256: txt_sha.clone(),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer_txt.to_frame().unwrap())
            .await
            .unwrap();

        let accept_txt = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                break FileDecision::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(accept_txt.transfer_id, tid_txt);
        assert_eq!(accept_txt.resume_from, None);

        let mut data_conn = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_txt = file_token(&hh, tid_txt.as_bytes());
        send_chunks_from(
            &mut data_conn,
            &tok_txt,
            &tid_txt,
            txt_bytes_srv.len() as u64,
            0,
            &txt_bytes_srv,
        )
        .await
        .unwrap();
        drop(data_conn);

        let done_txt = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_DONE {
                break FileDone::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(done_txt.transfer_id, tid_txt);
        assert_eq!(done_txt.sha256, txt_sha);

        // 2) Send an APK file -> is_apk=true.
        let tid_apk = "tr_apk_2".to_string();
        let offer_apk = FileOffer {
            transfer_id: tid_apk.clone(),
            files: vec![FileMeta {
                name: "Tetherly-update.apk".into(),
                size: apk_bytes_srv.len() as u64,
                sha256: apk_sha.clone(),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer_apk.to_frame().unwrap())
            .await
            .unwrap();

        let accept_apk = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                break FileDecision::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(accept_apk.transfer_id, tid_apk);

        let mut data_conn2 = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_apk = file_token(&hh, tid_apk.as_bytes());
        send_chunks_from(
            &mut data_conn2,
            &tok_apk,
            &tid_apk,
            apk_bytes_srv.len() as u64,
            0,
            &apk_bytes_srv,
        )
        .await
        .unwrap();
        drop(data_conn2);

        let done_apk = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_DONE {
                break FileDone::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(done_apk.transfer_id, tid_apk);
        assert_eq!(done_apk.sha256, apk_sha);

        // Keep the control session and listener alive until the test observes
        // connection and drains `received_files`, preventing a premature EOF
        // from triggering a reconnect to a closed port.
        let _ = tokio::time::timeout(Duration::from_secs(30), done_rx).await;
        drop(sess);
        drop(listener);
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-file-rx-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-file-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected(&handle, "file_and_apk_rx").await;
    drop(pair_permit);

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let mut received: Vec<serde_json::Value> = Vec::new();
    while received.len() < 2 && Instant::now() < deadline {
        let json = handle.take_received_files_json();
        if !json.is_empty() {
            let arr: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
            received.extend(arr);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        received.len(),
        2,
        "expected 2 received files (state={}, err={:?}): {received:?}",
        handle.state_code(),
        handle.last_error()
    );

    assert_eq!(received[0]["id"], "tr_txt_1");
    assert_eq!(received[0]["name"], "notes.txt");
    assert_eq!(received[0]["size"], txt_bytes.len() as u64);
    assert_eq!(received[0]["is_apk"], false);
    let txt_path = std::path::PathBuf::from(received[0]["path"].as_str().unwrap());
    assert!(txt_path.starts_with(dir.join("inbox")));
    assert_eq!(std::fs::read(&txt_path).unwrap(), txt_bytes);

    assert_eq!(received[1]["id"], "tr_apk_2");
    assert_eq!(received[1]["name"], "Tetherly-update.apk");
    assert_eq!(received[1]["size"], apk_bytes.len() as u64);
    assert_eq!(received[1]["is_apk"], true);
    let apk_path = std::path::PathBuf::from(received[1]["path"].as_str().unwrap());
    assert!(apk_path.starts_with(dir.join("inbox")));
    assert_eq!(std::fs::read(&apk_path).unwrap(), apk_bytes);

    // Queue is drained once.
    assert_eq!(handle.take_received_files_json(), "");

    let _ = done_tx.send(());
    handle.stop();
    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .expect("file_and_apk_rx server timed out")
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_rd_viewer_reassembles_fec_shards_and_acks() {
    use tetherly_android::{RemoteViewerHandle, RD_CONTROLLING, RD_IDLE};
    use tetherly_core::frame::{
        CapsUpdate, TYPE_REMOTE_SESSION_CLOSE, TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::{
        ControlMsg, InputEvent, InputKind, PixelFormat, RemoteSessionCloseFrame,
        RemoteSessionRequestFrame, RemoteSessionRespFrame, ScreenDisplayInfo, ScreenDisplaysFrame,
        ScreenFecEncoder, ScreenFrame, ScreenRect, SCREEN_AUDIO_CAP, SCREEN_COMPRESS_H264,
        TYPE_SCREEN_CONTROL,
    };

    let shared_cfg = server_cfg();

    let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_listener.local_addr().unwrap().port();
    let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_listener.local_addr().unwrap().port();
    let inp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inp_port = inp_listener.local_addr().unwrap().port();

    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;

    let mut inp_cfg = shared_cfg.clone();
    inp_cfg.pin = None;
    inp_cfg.resume_only = true;
    inp_cfg.screen_only = false;

    let ctl_task = tokio::spawn(async move {
        let (stream, addr) = ctl_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps_frame = CapsUpdate {
            caps: vec![
                format!("screenport={scr_port}"),
                format!("inputport={inp_port}"),
                "screencodecs=h264".into(),
            ],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps_frame).await.unwrap();

        let req = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                break RemoteSessionRequestFrame::from_frame(&f).unwrap();
            }
        };
        let resp = RemoteSessionRespFrame {
            session_id: req.session_id.clone(),
            accepted: true,
            reject_reason: None,
            screen_width: 1280,
            screen_height: 720,
            keymap_profile: Some("identity".into()),
            timestamp_ms: 100,
        };
        sess.send_inner(resp.to_frame().unwrap()).await.unwrap();

        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_CLOSE {
                let close = RemoteSessionCloseFrame::from_frame(&f).unwrap();
                assert_eq!(close.session_id, req.session_id);
                break;
            }
        }
    });

    let sample_idr = vec![
        0u8, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21,
    ];
    let sample_p = vec![0u8, 0, 0, 1, 0x41, 0x9a, 0x11, 0x22, 0x33, 0x44];
    let sample_idr_srv = sample_idr.clone();
    let sample_p_srv = sample_p.clone();

    let scr_task = tokio::spawn(async move {
        let (stream, addr) = scr_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
        assert!(
            sess.peer_hello.caps.iter().any(|c| c == SCREEN_AUDIO_CAP),
            "viewer must advertise SCREEN_AUDIO_CAP"
        );

        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_SCREEN_CONTROL
                && matches!(ControlMsg::from_frame(&f), Ok(ControlMsg::Start))
            {
                break;
            }
        }

        let displays = ScreenDisplaysFrame {
            active_display_id: 0,
            displays: vec![ScreenDisplayInfo::new(
                0, "Primary", 1280, 720, 100, true, false,
            )],
        };
        sess.send_inner(displays.to_frame().unwrap()).await.unwrap();

        // Send seq=1 via FEC with data shard 0 dropped (recovered via parity shard 0).
        let sf1 = ScreenFrame {
            seq: 1,
            rect: ScreenRect::new(0, 0, 1280, 720).unwrap(),
            format: PixelFormat::Rgba8,
            codec_tag: SCREEN_COMPRESS_H264,
            stride: 0,
            bytes: sample_idr_srv,
        };
        let payload1 = sf1.encode_payload().unwrap();
        let mid1 = payload1.len() / 2;
        let parts1 = vec![payload1[..mid1].to_vec(), payload1[mid1..].to_vec()];
        let shards1 = ScreenFecEncoder::encode_block(1, 0, &parts1, 1).unwrap();
        // Drop shard 0; send data shard 1 + parity shard 0.
        sess.send_inner(shards1[1].to_inner_frame()).await.unwrap();
        sess.send_inner(shards1[2].to_inner_frame()).await.unwrap();

        let ack1 = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_SCREEN_CONTROL {
                if let Ok(ControlMsg::Ack { seq }) = ControlMsg::from_frame(&f) {
                    break seq;
                }
            }
        };
        assert_eq!(ack1, 1);

        // Send seq=3 (gap after seq=1) -> viewer must request keyframe and ack 3.
        let sf3 = ScreenFrame {
            seq: 3,
            rect: ScreenRect::new(0, 0, 1280, 720).unwrap(),
            format: PixelFormat::Rgba8,
            codec_tag: SCREEN_COMPRESS_H264,
            stride: 0,
            bytes: sample_p_srv,
        };
        let payload3 = sf3.encode_payload().unwrap();
        let mid3 = payload3.len() / 2;
        let parts3 = vec![payload3[..mid3].to_vec(), payload3[mid3..].to_vec()];
        let shards3 = ScreenFecEncoder::encode_block(3, 0, &parts3, 1).unwrap();
        sess.send_inner(shards3[0].to_inner_frame()).await.unwrap();
        sess.send_inner(shards3[1].to_inner_frame()).await.unwrap();

        let mut saw_kf = false;
        let mut saw_ack3 = false;
        while !(saw_kf && saw_ack3) {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_SCREEN_CONTROL {
                match ControlMsg::from_frame(&f).unwrap() {
                    ControlMsg::KeyframeRequest => saw_kf = true,
                    ControlMsg::Ack { seq: 3 } => saw_ack3 = true,
                    _ => {}
                }
            }
        }

        loop {
            match sess.recv_inner().await {
                Ok(f) if f.ty == TYPE_SCREEN_CONTROL => {
                    if matches!(ControlMsg::from_frame(&f), Ok(ControlMsg::Stop)) {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });

    let inp_task = tokio::spawn(async move {
        let (stream, addr) = inp_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
        while let Ok(f) = sess.recv_inner().await {
            if let Ok(ev) = InputEvent::from_frame(&f) {
                if matches!(ev.kind, InputKind::Leave) {
                    break;
                }
            }
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-fec-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-fec-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected_with_ports(&handle, scr_port, inp_port, "rd_fec").await;
    drop(pair_permit);

    let viewer = RemoteViewerHandle::start(&handle, "smooth".into()).unwrap();
    wait_viewer_state(&viewer, RD_CONTROLLING, "rd_fec start").await;

    let pkt1 = tokio::task::spawn_blocking({
        let v = viewer.clone();
        move || v.poll_h264_packed(0, SUBCHANNEL_WAIT)
    })
    .await
    .unwrap();
    assert!(
        pkt1.len() > 28,
        "expected FEC pkt1, got {} bytes (state={}, err={:?})",
        pkt1.len(),
        viewer.state_code(),
        viewer.last_error()
    );
    let gen1 = u64::from_le_bytes(pkt1[0..8].try_into().unwrap());
    let seq1 = u64::from_le_bytes(pkt1[8..16].try_into().unwrap());
    assert_eq!(seq1, 1);
    assert_eq!(&pkt1[28..], sample_idr.as_slice());

    let pkt3 = tokio::task::spawn_blocking({
        let v = viewer.clone();
        move || v.poll_h264_packed(gen1, SUBCHANNEL_WAIT)
    })
    .await
    .unwrap();
    assert!(
        pkt3.len() > 28,
        "expected FEC pkt3, got {} bytes (state={}, err={:?})",
        pkt3.len(),
        viewer.state_code(),
        viewer.last_error()
    );
    let seq3 = u64::from_le_bytes(pkt3[8..16].try_into().unwrap());
    let flags3 = u32::from_le_bytes(pkt3[24..28].try_into().unwrap());
    assert_eq!(seq3, 3);
    assert_ne!(flags3 & 4, 0, "gap non-IDR should carry discontinuity flag");
    assert_eq!(&pkt3[28..], sample_p.as_slice());

    viewer.stop();
    wait_viewer_state(&viewer, RD_IDLE, "rd_fec stop").await;

    tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task)
        .await
        .expect("rd_fec ctl_task timed out")
        .unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, scr_task)
        .await
        .expect("rd_fec scr_task timed out")
        .unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, inp_task)
        .await
        .expect("rd_fec inp_task timed out")
        .unwrap();
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_bidirectional_screen_audio_rd_viewer_and_mirror_host() {
    let _audio_guard = acquire_rd_audio_lock().await;
    use tetherly_android::{
        MirrorHostConfig, MirrorHostHandle, RemoteViewerHandle, MIRROR_IDLE, MIRROR_STREAMING,
        RD_CONTROLLING, RD_IDLE,
    };
    use tetherly_core::frame::{
        CapsUpdate, TYPE_REMOTE_SESSION_CLOSE, TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::{
        ControlMsg, InputEvent, InputKind, RemoteSessionRequestFrame, RemoteSessionRespFrame,
        ScreenAudioFrame, AUDIO_CODEC_PCM_S16LE, SCREEN_AUDIO_CAP, SCREEN_ROLE_SOURCE_CAP,
        TYPE_SCREEN_AUDIO, TYPE_SCREEN_CONTROL,
    };

    let shared_cfg = server_cfg();

    let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_listener.local_addr().unwrap().port();
    let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_listener.local_addr().unwrap().port();
    let inp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inp_port = inp_listener.local_addr().unwrap().port();

    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;

    let mut inp_cfg = shared_cfg.clone();
    inp_cfg.pin = None;
    inp_cfg.resume_only = true;
    inp_cfg.screen_only = false;

    let ctl_task = tokio::spawn(async move {
        let (stream, addr) = ctl_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps_frame = CapsUpdate {
            caps: vec![
                format!("screenport={scr_port}"),
                format!("inputport={inp_port}"),
                "screencodecs=h264".into(),
                SCREEN_AUDIO_CAP.into(),
            ],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps_frame).await.unwrap();

        let mut closed = 0usize;
        while let Ok(f) = sess.recv_inner().await {
            if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                let req = RemoteSessionRequestFrame::from_frame(&f).unwrap();
                let resp = RemoteSessionRespFrame {
                    session_id: req.session_id,
                    accepted: true,
                    reject_reason: None,
                    screen_width: 1280,
                    screen_height: 720,
                    keymap_profile: Some("identity".into()),
                    timestamp_ms: 100,
                };
                sess.send_inner(resp.to_frame().unwrap()).await.unwrap();
            } else if f.ty == TYPE_REMOTE_SESSION_CLOSE {
                closed += 1;
                if closed >= 2 {
                    break;
                }
            }
        }
    });

    let rd_audio_pcm = vec![0x10u8, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80];
    let mirror_audio_pcm = vec![0x01u8, 0x02, 0x03, 0x04];
    let rd_audio_pcm_srv = rd_audio_pcm.clone();
    let (mirror_audio_tx, mirror_audio_rx) = tokio::sync::oneshot::channel::<ScreenAudioFrame>();
    let mirror_audio_tx = Arc::new(Mutex::new(Some(mirror_audio_tx)));

    let scr_task = tokio::spawn({
        let scr_cfg = scr_cfg.clone();
        let mirror_audio_tx = mirror_audio_tx.clone();
        async move {
            // Two connections: first RD viewer, second Mirror host.
            for _ in 0..2 {
                let (stream, addr) = scr_listener.accept().await.unwrap();
                let mut sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
                assert!(sess.peer_hello.caps.iter().any(|c| c == SCREEN_AUDIO_CAP));
                if sess
                    .peer_hello
                    .caps
                    .iter()
                    .any(|c| c == SCREEN_ROLE_SOURCE_CAP)
                {
                    let audio = loop {
                        let f = sess.recv_inner().await.unwrap();
                        if f.ty == TYPE_SCREEN_AUDIO {
                            break ScreenAudioFrame::from_frame(&f).unwrap();
                        }
                    };
                    if let Some(tx) = mirror_audio_tx.lock().unwrap().take() {
                        let _ = tx.send(audio);
                    }
                    let _ = tokio::time::timeout(Duration::from_secs(5), async {
                        while sess.recv_inner().await.is_ok() {}
                    })
                    .await;
                } else {
                    loop {
                        let f = sess.recv_inner().await.unwrap();
                        if f.ty == TYPE_SCREEN_CONTROL
                            && matches!(ControlMsg::from_frame(&f), Ok(ControlMsg::Start))
                        {
                            break;
                        }
                    }
                    let frame = ScreenAudioFrame {
                        seq: 1,
                        pts_us: 1000,
                        sample_rate: 48_000,
                        channels: 2,
                        codec: AUDIO_CODEC_PCM_S16LE,
                        pcm: rd_audio_pcm_srv.clone(),
                    };
                    sess.send_inner(frame.to_frame().unwrap()).await.unwrap();
                    loop {
                        match sess.recv_inner().await {
                            Ok(f) if f.ty == TYPE_SCREEN_CONTROL => {
                                if matches!(ControlMsg::from_frame(&f), Ok(ControlMsg::Stop)) {
                                    break;
                                }
                            }
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                }
            }
        }
    });

    let inp_task = tokio::spawn(async move {
        let (stream, addr) = inp_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
        while let Ok(f) = sess.recv_inner().await {
            if let Ok(ev) = InputEvent::from_frame(&f) {
                if matches!(ev.kind, InputKind::Leave) {
                    break;
                }
            }
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-audio-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-audio-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected_with_ports(&handle, scr_port, inp_port, "bidir_audio").await;
    drop(pair_permit);

    // 1) RD viewer receives ScreenAudioFrame via poll_audio.
    let viewer = RemoteViewerHandle::start(&handle, "smooth".into()).unwrap();
    wait_viewer_state(&viewer, RD_CONTROLLING, "bidir_audio rd_viewer start").await;

    let packed_audio = tokio::task::spawn_blocking({
        let v = viewer.clone();
        move || v.poll_audio(0, SUBCHANNEL_WAIT.as_millis() as u64)
    })
    .await
    .unwrap()
    .expect("expected audio packet");
    assert_eq!(packed_audio.len(), 13 + rd_audio_pcm.len());
    let audio_gen = u64::from_le_bytes(packed_audio[0..8].try_into().unwrap());
    let sample_rate = u32::from_le_bytes(packed_audio[8..12].try_into().unwrap());
    let channels = packed_audio[12];
    assert!(audio_gen >= 1);
    assert_eq!(sample_rate, 48_000);
    assert_eq!(channels, 2);
    assert_eq!(&packed_audio[13..], rd_audio_pcm.as_slice());

    viewer.stop();
    wait_viewer_state(&viewer, RD_IDLE, "bidir_audio rd_viewer stop").await;

    // 2) Reverse mirror pushes ScreenAudioFrame via push_audio.
    let mirror = MirrorHostHandle::start(
        &handle,
        MirrorHostConfig {
            width: 1080,
            height: 2400,
            allow_control: false,
            pull_session_id: None,
        },
    )
    .unwrap();
    wait_mirror_state(&mirror, MIRROR_STREAMING, "bidir_audio mirror start").await;
    assert!(mirror.push_audio(2000, 44_100, 1, &mirror_audio_pcm));

    let rx_mirror_audio = tokio::time::timeout(SUBCHANNEL_WAIT, mirror_audio_rx)
        .await
        .expect("bidir_audio mirror_audio_rx timed out")
        .unwrap();
    assert_eq!(rx_mirror_audio.pts_us, 2000);
    assert_eq!(rx_mirror_audio.sample_rate, 44_100);
    assert_eq!(rx_mirror_audio.channels, 1);
    assert_eq!(rx_mirror_audio.pcm, mirror_audio_pcm);

    mirror.stop();
    wait_mirror_state(&mirror, MIRROR_IDLE, "bidir_audio mirror stop").await;

    tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task)
        .await
        .expect("bidir_audio ctl_task timed out")
        .unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, scr_task)
        .await
        .expect("bidir_audio scr_task timed out")
        .unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, inp_task)
        .await
        .expect("bidir_audio inp_task timed out")
        .unwrap();
    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_relay_tflr_reverse_pull_receives_file_into_inbox() {
    use tetherly_android::RelayTarget;
    use tetherly_core::frame::{
        FileDecision, FileDone, FileMeta, FileOffer, FILE_REVERSE_PULL_MAGIC, TYPE_FILE_ACCEPT,
        TYPE_FILE_DONE,
    };
    use tetherly_core::hex_sha256;
    use tetherly_crypto::file_token;
    use tetherly_net::filechan::send_chunks_from;
    use tetherly_net::relay::{
        relay_accept, relay_register, run_relay_server, RelayChannel, RelayServerConfig,
    };
    use tokio::io::AsyncReadExt;

    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap().to_string();
    let relay_tok = "relay-tflr-tok".to_string();
    let (relay_stop_tx, relay_stop_rx) = tokio::sync::watch::channel(false);
    let relay_task = tokio::spawn(run_relay_server(
        relay_listener,
        RelayServerConfig {
            token: Some(relay_tok.clone()),
            ..Default::default()
        },
        relay_stop_rx,
    ));

    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unreachable_direct = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let shared_cfg = server_cfg();
    let desktop_id = shared_cfg.identity.device_id().as_str().to_string();
    let mut host_ctrl = relay_register(
        &relay_addr,
        &desktop_id,
        Some(&relay_tok),
        Duration::from_secs(5),
    )
    .await
    .unwrap();

    let payload = b"hello relay TFLR reverse pull payload!".to_vec();
    let payload_sha = hex_sha256(&payload);
    let tid_expected = "tr_relay_pull_1".to_string();
    let hh_slot: Arc<Mutex<Option<[u8; 32]>>> = Arc::new(Mutex::new(None));
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<FileDone>();
    let done_tx = Arc::new(Mutex::new(Some(done_tx)));
    let (ctl_done_tx, ctl_done_rx) = tokio::sync::watch::channel(false);
    let ctl_offered = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let host_task = tokio::spawn({
        let relay_addr = relay_addr.clone();
        let relay_tok = relay_tok.clone();
        let shared_cfg = shared_cfg.clone();
        let payload = payload.clone();
        let payload_sha = payload_sha.clone();
        let tid_expected = tid_expected.clone();
        let hh_slot = hh_slot.clone();
        let done_tx = done_tx.clone();
        let ctl_done_rx = ctl_done_rx.clone();
        let ctl_offered = ctl_offered.clone();
        async move {
            let mut synth_seq = 2000u16;
            while let Ok((rdv_id, channel)) = host_ctrl.next_incoming().await {
                synth_seq = synth_seq.saturating_add(1);
                let synth_addr: std::net::SocketAddr =
                    format!("127.0.0.1:{synth_seq}").parse().unwrap();
                let relay_addr = relay_addr.clone();
                let relay_tok = relay_tok.clone();
                let shared_cfg = shared_cfg.clone();
                let payload = payload.clone();
                let payload_sha = payload_sha.clone();
                let tid_expected = tid_expected.clone();
                let hh_slot = hh_slot.clone();
                let done_tx = done_tx.clone();
                let mut ctl_done_rx = ctl_done_rx.clone();
                let ctl_offered = ctl_offered.clone();

                tokio::spawn(async move {
                    let mut stream = relay_accept(
                        &relay_addr,
                        &rdv_id,
                        Some(&relay_tok),
                        Duration::from_secs(5),
                    )
                    .await
                    .unwrap();

                    match channel {
                        RelayChannel::Control => {
                            let mut sess = accept_session(stream, synth_addr, &shared_cfg)
                                .await
                                .unwrap();
                            *hh_slot.lock().unwrap() = Some(*sess.handshake_hash());
                            if !ctl_offered.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                let offer = FileOffer {
                                    transfer_id: tid_expected.clone(),
                                    files: vec![FileMeta {
                                        name: "relay-doc.txt".into(),
                                        size: payload.len() as u64,
                                        sha256: payload_sha,
                                        bundle: None,
                                        sha256_trailer: false,
                                    }],
                                    file_key: None,
                                };
                                sess.send_inner(offer.to_frame().unwrap()).await.unwrap();

                                let dec = loop {
                                    let f = sess.recv_inner().await.unwrap();
                                    if f.ty == TYPE_FILE_ACCEPT {
                                        break FileDecision::from_payload(&f.payload).unwrap();
                                    }
                                };
                                assert_eq!(dec.transfer_id, tid_expected);
                                assert!(
                                    dec.reverse_pull,
                                    "relayed phone must request reverse_pull=true"
                                );

                                let done = loop {
                                    let f = sess.recv_inner().await.unwrap();
                                    if f.ty == TYPE_FILE_DONE {
                                        break FileDone::from_payload(&f.payload).unwrap();
                                    }
                                };
                                if let Some(tx) = done_tx.lock().unwrap().take() {
                                    let _ = tx.send(done);
                                }
                            }

                            // Keep the control session open until the test drains
                            // `received_files` and shuts down, avoiding EOF -> reconnect.
                            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                                while !*ctl_done_rx.borrow() {
                                    if ctl_done_rx.changed().await.is_err() {
                                        break;
                                    }
                                }
                            })
                            .await;
                        }
                        RelayChannel::File => {
                            let mut magic = [0u8; 4];
                            stream.read_exact(&mut magic).await.unwrap();
                            assert_eq!(magic, FILE_REVERSE_PULL_MAGIC);
                            let mut tok = [0u8; 32];
                            stream.read_exact(&mut tok).await.unwrap();
                            let mut len_buf = [0u8; 2];
                            stream.read_exact(&mut len_buf).await.unwrap();
                            let tid_len = u16::from_be_bytes(len_buf) as usize;
                            let mut tid_bytes = vec![0u8; tid_len];
                            stream.read_exact(&mut tid_bytes).await.unwrap();
                            let tid = String::from_utf8(tid_bytes).unwrap();
                            assert_eq!(tid, tid_expected);
                            let mut start_buf = [0u8; 8];
                            stream.read_exact(&mut start_buf).await.unwrap();
                            assert_eq!(u64::from_be_bytes(start_buf), 0);

                            let hh = hh_slot.lock().unwrap().unwrap();
                            let expected_tok = file_token(&hh, tid.as_bytes());
                            assert_eq!(tok, expected_tok);

                            send_chunks_from(
                                &mut stream,
                                &expected_tok,
                                &tid,
                                payload.len() as u64,
                                0,
                                &payload,
                            )
                            .await
                            .unwrap();
                        }
                        _ => {}
                    }
                });
            }
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-relay-tflr-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-tflr-test").unwrap();
    let handle = client
        .start_multi_with_relay(
            vec![unreachable_direct],
            Some(RelayTarget {
                relay_addr: relay_addr.clone(),
                target_device_id: Some(desktop_id),
                relay_token: Some(relay_tok),
            }),
            Some(pin()),
            false,
        )
        .unwrap();

    wait_connected(&handle, "relay_tflr_pull").await;
    drop(pair_permit);

    let done = tokio::time::timeout(SUBCHANNEL_WAIT, done_rx)
        .await
        .expect("relay_tflr_pull done_rx timed out")
        .unwrap();
    assert_eq!(done.transfer_id, tid_expected);
    assert_eq!(done.sha256, payload_sha);

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let mut received: Vec<serde_json::Value> = Vec::new();
    while received.is_empty() && Instant::now() < deadline {
        let json = handle.take_received_files_json();
        if !json.is_empty() {
            received = serde_json::from_str(&json).unwrap();
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        received.len(),
        1,
        "expected 1 received file (state={}, err={:?}): {received:?}",
        handle.state_code(),
        handle.last_error()
    );
    assert_eq!(received[0]["id"], tid_expected);
    assert_eq!(received[0]["name"], "relay-doc.txt");
    let rx_path = std::path::PathBuf::from(received[0]["path"].as_str().unwrap());
    assert!(rx_path.starts_with(dir.join("inbox")));
    assert_eq!(std::fs::read(&rx_path).unwrap(), payload);

    let _ = ctl_done_tx.send(true);
    handle.stop();
    let _ = relay_stop_tx.send(true);
    host_task.abort();
    let _ = host_task.await;
    let _ = relay_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_rejects_streamed_trailer_sha256_mismatch_and_unsupported_bundles() {
    use tetherly_core::frame::{
        FileDecision, FileDone, FileMeta, FileOffer, BUNDLE_DIR_TAR, SHA256_TRAILER_PLACEHOLDER,
        TYPE_FILE_ACCEPT, TYPE_FILE_DONE, TYPE_FILE_REJECT,
    };
    use tetherly_core::{hex_sha256, IncrementalSha256};
    use tetherly_crypto::file_token;
    use tetherly_net::filechan::{send_chunks_from, send_digest_trailer};
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;

    let mut shared_cfg = server_cfg();
    shared_cfg.caps = Some(vec!["fileport=0".into()]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let bad_bytes = b"corrupted streamed payload bytes".to_vec();
    let good_bytes = b"verified streamed payload bytes".to_vec();
    let good_sha = hex_sha256(&good_bytes);
    let mut hasher = IncrementalSha256::new();
    hasher.update(&good_bytes);
    let good_digest_bytes = hasher.finalize_bytes();

    let bad_bytes_srv = bad_bytes.clone();
    let good_bytes_srv = good_bytes.clone();
    let good_sha_srv = good_sha.clone();

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let (server_done_tx, server_done_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let file_port: u16 = sess
            .peer_hello
            .caps
            .iter()
            .find_map(|c| c.strip_prefix("fileport=").and_then(|s| s.parse().ok()))
            .expect("phone must advertise bound fileport=<port> in Hello.caps");
        let hh = *sess.handshake_hash();

        // 1) Bundled tar folder offer must be rejected cleanly on mobile.
        let bundle_offer = FileOffer {
            transfer_id: "tr_bundle_rej".into(),
            files: vec![FileMeta {
                name: "folder.tar".into(),
                size: 128,
                sha256: SHA256_TRAILER_PLACEHOLDER.into(),
                bundle: Some(BUNDLE_DIR_TAR.into()),
                sha256_trailer: true,
            }],
            file_key: None,
        };
        sess.send_inner(bundle_offer.to_frame().unwrap())
            .await
            .unwrap();
        let (bundle_ty, bundle_dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(bundle_ty, TYPE_FILE_REJECT);
        assert_eq!(bundle_dec.transfer_id, "tr_bundle_rej");

        // 2) Multi-file offer must be rejected cleanly on mobile.
        let multi_offer = FileOffer {
            transfer_id: "tr_multi_rej".into(),
            files: vec![
                FileMeta {
                    name: "a.txt".into(),
                    size: 4,
                    sha256: hex_sha256(b"abcd"),
                    bundle: None,
                    sha256_trailer: false,
                },
                FileMeta {
                    name: "b.txt".into(),
                    size: 4,
                    sha256: hex_sha256(b"efgh"),
                    bundle: None,
                    sha256_trailer: false,
                },
            ],
            file_key: None,
        };
        sess.send_inner(multi_offer.to_frame().unwrap())
            .await
            .unwrap();
        let (multi_ty, multi_dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(multi_ty, TYPE_FILE_REJECT);
        assert_eq!(multi_dec.transfer_id, "tr_multi_rej");

        // 3) Streamed offer (sha256_trailer=true) with mismatched trailer digest
        //    must be rejected and cleaned up from inbox_dir.
        let tid_bad = "tr_trailer_bad".to_string();
        let offer_bad = FileOffer {
            transfer_id: tid_bad.clone(),
            files: vec![FileMeta {
                name: "evil-stream.bin".into(),
                size: bad_bytes_srv.len() as u64,
                sha256: SHA256_TRAILER_PLACEHOLDER.into(),
                bundle: None,
                sha256_trailer: true,
            }],
            file_key: None,
        };
        sess.send_inner(offer_bad.to_frame().unwrap())
            .await
            .unwrap();
        let (bad_ty, bad_dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(bad_ty, TYPE_FILE_ACCEPT);
        assert_eq!(bad_dec.transfer_id, tid_bad);

        let mut data_conn = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_bad = file_token(&hh, tid_bad.as_bytes());
        send_chunks_from(
            &mut data_conn,
            &tok_bad,
            &tid_bad,
            bad_bytes_srv.len() as u64,
            0,
            &bad_bytes_srv,
        )
        .await
        .unwrap();
        send_digest_trailer(&mut data_conn, &tok_bad, &tid_bad, &[0xAAu8; 32])
            .await
            .unwrap();
        let mut eof = [0u8; 1];
        match tokio::time::timeout(SUBCHANNEL_WAIT, data_conn.read(&mut eof))
            .await
            .expect("mismatched trailer data_conn close timed out")
        {
            Ok(0) | Err(_) => {}
            Ok(n) => panic!("unexpected {n} bytes on rejected file stream"),
        }
        drop(data_conn);

        // 4) Follow with a valid streamed transfer (sha256_trailer=true) to confirm
        //    matching trailers succeed and no FileDone arrived for `tr_trailer_bad`.
        let tid_ok = "tr_trailer_ok".to_string();
        let offer_ok = FileOffer {
            transfer_id: tid_ok.clone(),
            files: vec![FileMeta {
                name: "good-stream.bin".into(),
                size: good_bytes_srv.len() as u64,
                sha256: SHA256_TRAILER_PLACEHOLDER.into(),
                bundle: None,
                sha256_trailer: true,
            }],
            file_key: None,
        };
        sess.send_inner(offer_ok.to_frame().unwrap()).await.unwrap();
        let (ok_ty, ok_dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(ok_ty, TYPE_FILE_ACCEPT);
        assert_eq!(ok_dec.transfer_id, tid_ok);

        let mut data_conn2 = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_ok = file_token(&hh, tid_ok.as_bytes());
        send_chunks_from(
            &mut data_conn2,
            &tok_ok,
            &tid_ok,
            good_bytes_srv.len() as u64,
            0,
            &good_bytes_srv,
        )
        .await
        .unwrap();
        send_digest_trailer(&mut data_conn2, &tok_ok, &tid_ok, &good_digest_bytes)
            .await
            .unwrap();
        drop(data_conn2);

        let done = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_DONE {
                break FileDone::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(done.transfer_id, tid_ok);
        assert_eq!(done.sha256, good_sha_srv);
        let _ = server_done_tx.send(());

        let _ = tokio::time::timeout(Duration::from_secs(30), done_rx).await;
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-trailer-e2e-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-trailer-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected(&handle, "trailer_verify").await;
    drop(pair_permit);

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let mut received: Vec<serde_json::Value> = Vec::new();
    while received.is_empty() && Instant::now() < deadline {
        let json = handle.take_received_files_json();
        if !json.is_empty() {
            received = serde_json::from_str(&json).unwrap();
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        received.len(),
        1,
        "only matching trailer transfer should complete (state={}, err={:?}): {received:?}",
        handle.state_code(),
        handle.last_error()
    );
    assert_eq!(received[0]["id"], "tr_trailer_ok");
    assert_eq!(received[0]["name"], "good-stream.bin");

    let inbox_entries: Vec<String> = std::fs::read_dir(dir.join("inbox"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(inbox_entries, vec!["good-stream.bin".to_string()]);
    assert_eq!(
        std::fs::read(dir.join("inbox").join("good-stream.bin")).unwrap(),
        good_bytes
    );

    tokio::time::timeout(SUBCHANNEL_WAIT, server_done_rx)
        .await
        .expect("trailer_verify server did not observe TYPE_FILE_DONE before stop")
        .expect("trailer_verify server dropped before TYPE_FILE_DONE");
    let _ = done_tx.send(());
    handle.stop();
    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .expect("trailer_verify server timed out")
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_mirror_host_emits_stop_directive_on_fatal_channel_drop() {
    use tetherly_android::{MirrorHostConfig, MirrorHostHandle, MIRROR_ERROR, MIRROR_STREAMING};
    use tetherly_core::frame::{CapsUpdate, TYPE_REMOTE_SESSION_REQUEST};
    use tetherly_core::{RemoteSessionRequestFrame, RemoteSessionRespFrame};

    let shared_cfg = server_cfg();

    let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_listener.local_addr().unwrap().port();
    let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_listener.local_addr().unwrap().port();

    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;

    let (drop_scr_tx, drop_scr_rx) = tokio::sync::oneshot::channel::<()>();
    let (ctl_done_tx, ctl_done_rx) = tokio::sync::oneshot::channel::<()>();

    let ctl_task = tokio::spawn(async move {
        let (stream, addr) = ctl_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps_frame = CapsUpdate {
            caps: vec![format!("screenport={scr_port}")],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps_frame).await.unwrap();

        let req = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                break RemoteSessionRequestFrame::from_frame(&f).unwrap();
            }
        };
        let resp = RemoteSessionRespFrame {
            session_id: req.session_id,
            accepted: true,
            reject_reason: None,
            screen_width: 1080,
            screen_height: 2400,
            keymap_profile: Some("identity".into()),
            timestamp_ms: 100,
        };
        sess.send_inner(resp.to_frame().unwrap()).await.unwrap();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_done_rx).await;
    });

    let scr_task = tokio::spawn(async move {
        let (stream, addr) = scr_listener.accept().await.unwrap();
        let sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, drop_scr_rx).await;
        drop(sess);
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-mirror-drop-e2e-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-mirror-drop").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected_with_ports(&handle, scr_port, 45719, "mirror_drop").await;
    drop(pair_permit);

    let mirror = MirrorHostHandle::start(
        &handle,
        MirrorHostConfig {
            width: 1080,
            height: 2400,
            allow_control: false,
            pull_session_id: None,
        },
    )
    .unwrap();
    wait_mirror_state(&mirror, MIRROR_STREAMING, "mirror_drop streaming").await;

    // Drain initial IDR directive before triggering fatal channel drop.
    let init_dir = mirror.take_directive_json();
    assert!(init_dir.contains("\"request_idr\":true"), "{init_dir}");
    assert_eq!(mirror.take_directive_json(), "");

    let _ = drop_scr_tx.send(());
    wait_mirror_state(&mirror, MIRROR_ERROR, "mirror_drop error").await;

    let stop_dir_json = mirror.take_directive_json();
    assert!(
        !stop_dir_json.is_empty(),
        "fatal mirror error must emit stop directive"
    );
    let stop_dir: serde_json::Value = serde_json::from_str(&stop_dir_json).unwrap();
    assert_eq!(stop_dir["stop"], true, "{stop_dir_json}");
    assert_eq!(mirror.take_directive_json(), "");

    let _ = ctl_done_tx.send(());
    handle.stop();
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task).await;
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_task).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_network_changed_sends_ping_updates_rtt_and_persists_last_addr() {
    use tetherly_android::{load_hosts, upsert_host, SavedHost, STATE_CONNECTED};
    use tetherly_core::frame::pong;

    let closed_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let unreachable_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);

    let shared_cfg = server_cfg();
    let expected_desktop_id = shared_cfg.identity.device_id().as_str().to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let working_addr = listener.local_addr().unwrap();

    let (drop_srv_tx, mut drop_srv_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        loop {
            tokio::select! {
                _ = &mut drop_srv_rx => {
                    drop(sess);
                    break;
                }
                ev = sess.recv_event() => {
                    match ev {
                        Ok(SessionEvent::Ping(ts)) => {
                            sess.send_inner(pong(ts)).await.unwrap();
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-rtt-net-e2e-{}-{}",
        std::process::id(),
        working_addr.port()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let saved = SavedHost {
        id: "host-e2e".into(),
        name: "Desktop E2E".into(),
        addrs: vec![unreachable_addr.to_string(), working_addr.to_string()],
        port: working_addr.port(),
        last_addr: None,
        device_id: None,
        auto_connect: true,
        relay_addr: None,
        relay_token: None,
    };
    upsert_host(&dir, saved.clone()).unwrap();

    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-rtt-test")
        .unwrap()
        .with_host_id("host-e2e");
    let handle = client.start_multi(saved.ordered_addrs(), Some(pin()), false);
    wait_connected(&handle, "rtt_and_last_addr").await;
    drop(pair_permit);

    // last_addr + device_id persisted and prioritized by ordered_addrs().
    let persisted = load_hosts(&dir);
    assert_eq!(persisted.len(), 1);
    assert_eq!(
        persisted[0].last_addr.as_deref(),
        Some(working_addr.to_string().as_str())
    );
    assert_eq!(
        persisted[0].device_id.as_deref(),
        Some(expected_desktop_id.as_str())
    );
    assert_eq!(persisted[0].ordered_addrs()[0], working_addr);

    assert_eq!(handle.rtt_ms(), -1);
    handle.on_network_changed();

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    while handle.rtt_ms() < 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        handle.rtt_ms() >= 0,
        "on_network_changed ping+pong must populate rtt_ms"
    );

    // Dropping the control session must reset rtt_ms back to -1.
    let _ = drop_srv_tx.send(());
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    while handle.state_code() == STATE_CONNECTED && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(handle.state_code(), STATE_CONNECTED);
    assert_eq!(handle.rtt_ms(), -1);

    handle.stop();
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, server).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_file_transfer_progress_cancel_and_error_observability() {
    use tetherly_core::frame::{
        FileDecision, FileDone, FileMeta, FileOffer, TYPE_FILE_ACCEPT, TYPE_FILE_DONE,
    };
    use tetherly_core::hex_sha256;
    use tetherly_crypto::{counter_nonce, file_token, FileCipher};
    use tetherly_net::filechan::{send_chunks_from, FILE_MAGIC_V2};
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpStream;

    let mut shared_cfg = server_cfg();
    shared_cfg.caps = Some(vec!["fileport=0".into()]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let cancel_payload: Vec<u8> = (0..(2 * 64 * 1024 + 256))
        .map(|i| (i % 251) as u8)
        .collect();
    let cancel_sha = hex_sha256(&cancel_payload);
    let ok_payload: Vec<u8> = (0..(64 * 1024 + 512)).map(|i| (i % 199) as u8).collect();
    let ok_sha = hex_sha256(&ok_payload);
    let bad_payload = b"mismatched-sha-payload".to_vec();

    let (cancel_done_tx, cancel_done_rx) = tokio::sync::oneshot::channel::<()>();
    let (all_done_tx, all_done_rx) = tokio::sync::oneshot::channel::<()>();

    let cancel_payload_srv = cancel_payload.clone();
    let ok_payload_srv = ok_payload.clone();
    let ok_sha_srv = ok_sha.clone();

    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let file_port: u16 = sess
            .peer_hello
            .caps
            .iter()
            .find_map(|c| c.strip_prefix("fileport=").and_then(|s| s.parse().ok()))
            .expect("phone must advertise bound fileport=<port>");
        let hh = *sess.handshake_hash();

        // 1) Multi-chunk transfer that the client cancels mid-stream after chunk 1.
        let tid_cancel = "tr_e2e_cancel".to_string();
        let offer_cancel = FileOffer {
            transfer_id: tid_cancel.clone(),
            files: vec![FileMeta {
                name: "slow-big.bin".into(),
                size: cancel_payload_srv.len() as u64,
                sha256: cancel_sha,
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer_cancel.to_frame().unwrap())
            .await
            .unwrap();
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                let dec = FileDecision::from_payload(&f.payload).unwrap();
                assert_eq!(dec.transfer_id, tid_cancel);
                break;
            }
        }
        let mut conn_cancel = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_cancel = file_token(&hh, tid_cancel.as_bytes());
        let lp = |b: &[u8]| {
            let mut v = Vec::with_capacity(4 + b.len());
            v.extend_from_slice(&(b.len() as u32).to_be_bytes());
            v.extend_from_slice(b);
            v
        };
        conn_cancel.write_all(&FILE_MAGIC_V2).await.unwrap();
        conn_cancel
            .write_all(&lp(tid_cancel.as_bytes()))
            .await
            .unwrap();
        conn_cancel
            .write_all(&lp(&(cancel_payload_srv.len() as u64).to_be_bytes()))
            .await
            .unwrap();
        conn_cancel
            .write_all(&lp(&0u64.to_be_bytes()))
            .await
            .unwrap();
        let cipher = FileCipher::new(&tok_cancel);
        let mut aad = Vec::with_capacity(tid_cancel.len() + 8);
        aad.extend_from_slice(tid_cancel.as_bytes());
        aad.extend_from_slice(&0u64.to_le_bytes());
        let mut ct = Vec::new();
        cipher
            .seal_append(
                &counter_nonce(1),
                &aad,
                &cancel_payload_srv[..64 * 1024],
                &mut ct,
            )
            .unwrap();
        conn_cancel.write_all(&lp(&ct)).await.unwrap();
        conn_cancel.flush().await.unwrap();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, cancel_done_rx).await;
        drop(conn_cancel);

        // 2) Transfer with wrong SHA-256 -> surfaces "failed" with error.
        let tid_err = "tr_e2e_bad_sha".to_string();
        let offer_err = FileOffer {
            transfer_id: tid_err.clone(),
            files: vec![FileMeta {
                name: "corrupt.bin".into(),
                size: bad_payload.len() as u64,
                sha256: "0".repeat(64),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer_err.to_frame().unwrap())
            .await
            .unwrap();
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                break;
            }
        }
        let mut conn_err = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_err = file_token(&hh, tid_err.as_bytes());
        send_chunks_from(
            &mut conn_err,
            &tok_err,
            &tid_err,
            bad_payload.len() as u64,
            0,
            &bad_payload,
        )
        .await
        .unwrap();
        drop(conn_err);

        // 3) Valid multi-chunk transfer -> surfaces "completed".
        let tid_ok = "tr_e2e_ok".to_string();
        let offer_ok = FileOffer {
            transfer_id: tid_ok.clone(),
            files: vec![FileMeta {
                name: "ok-multi.bin".into(),
                size: ok_payload_srv.len() as u64,
                sha256: ok_sha_srv.clone(),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer_ok.to_frame().unwrap()).await.unwrap();
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                break;
            }
        }
        let mut conn_ok = TcpStream::connect(format!("127.0.0.1:{file_port}"))
            .await
            .unwrap();
        let tok_ok = file_token(&hh, tid_ok.as_bytes());
        send_chunks_from(
            &mut conn_ok,
            &tok_ok,
            &tid_ok,
            ok_payload_srv.len() as u64,
            0,
            &ok_payload_srv,
        )
        .await
        .unwrap();
        drop(conn_ok);

        let done = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_DONE {
                break FileDone::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(done.transfer_id, tid_ok);
        assert_eq!(done.sha256, ok_sha_srv);

        let _ = tokio::time::timeout(Duration::from_secs(30), all_done_rx).await;
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-file-obs-e2e-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-file-obs").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected(&handle, "file_obs").await;
    drop(pair_permit);

    // Wait for chunk 1 progress on tr_e2e_cancel, then cancel it.
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let json = handle.file_transfers_json();
        let arr: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        if let Some(t) = arr.iter().find(|v| v["transfer_id"] == "tr_e2e_cancel") {
            if t["state"] == "receiving" && t["bytes_received"].as_u64().unwrap_or(0) >= 65_536 {
                assert_eq!(t["file_name"], "slow-big.bin");
                assert_eq!(t["total_bytes"], cancel_payload.len() as u64);
                assert!(t["error"].is_null());
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for receiving progress: {json}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    assert!(handle.cancel_file_transfer("tr_e2e_cancel"));
    assert!(!handle.cancel_file_transfer("tr_e2e_cancel"));
    let _ = cancel_done_tx.send(());

    // Wait for error + completion statuses.
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let json = handle.file_transfers_json();
        let arr: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap();
        let has_cancel = arr
            .iter()
            .any(|v| v["transfer_id"] == "tr_e2e_cancel" && v["state"] == "cancelled");
        let has_fail = arr
            .iter()
            .any(|v| v["transfer_id"] == "tr_e2e_bad_sha" && v["state"] == "failed");
        let has_ok = arr
            .iter()
            .any(|v| v["transfer_id"] == "tr_e2e_ok" && v["state"] == "completed");
        if has_cancel && has_fail && has_ok {
            let cancel_entry = arr
                .iter()
                .find(|v| v["transfer_id"] == "tr_e2e_cancel")
                .unwrap();
            assert!(cancel_entry["error"].is_null());

            let fail_entry = arr
                .iter()
                .find(|v| v["transfer_id"] == "tr_e2e_bad_sha")
                .unwrap();
            assert_eq!(fail_entry["error"], "sha256 mismatch");

            let ok_entry = arr
                .iter()
                .find(|v| v["transfer_id"] == "tr_e2e_ok")
                .unwrap();
            assert_eq!(ok_entry["bytes_received"], ok_payload.len() as u64);
            assert_eq!(ok_entry["total_bytes"], ok_payload.len() as u64);
            assert!(ok_entry["error"].is_null());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for transfer states: {json}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wait briefly for cancelled/failed .part cleanup and check inbox has only ok-multi.bin.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let inbox_entries: Vec<String> = std::fs::read_dir(dir.join("inbox"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(inbox_entries, vec!["ok-multi.bin".to_string()]);
    assert_eq!(
        std::fs::read(dir.join("inbox").join("ok-multi.bin")).unwrap(),
        ok_payload
    );

    let rx_json = handle.take_received_files_json();
    let rx: Vec<serde_json::Value> = serde_json::from_str(&rx_json).unwrap();
    assert_eq!(rx.len(), 1);
    assert_eq!(rx[0]["id"], "tr_e2e_ok");

    let _ = all_done_tx.send(());
    handle.stop();
    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .expect("file_obs server timed out")
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_control_drop_and_network_change_propagate_to_subchannels() {
    use tetherly_android::{MirrorHostConfig, MirrorHostHandle, MIRROR_STREAMING, RD_CONTROLLING};
    use tetherly_core::frame::{CapsUpdate, TYPE_REMOTE_SESSION_REQUEST};
    use tetherly_core::{RemoteSessionRequestFrame, RemoteSessionRespFrame};

    // Part A: control session drop propagates to idle-open RD screen & input subchannels -> RD_ERROR.
    {
        let shared_cfg = server_cfg();
        let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctl_port = ctl_listener.local_addr().unwrap().port();
        let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let scr_port = scr_listener.local_addr().unwrap().port();
        let inp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let inp_port = inp_listener.local_addr().unwrap().port();

        let mut scr_cfg = shared_cfg.clone();
        scr_cfg.pin = None;
        scr_cfg.resume_only = true;
        scr_cfg.screen_only = true;
        let mut inp_cfg = shared_cfg.clone();
        inp_cfg.pin = None;
        inp_cfg.resume_only = true;
        inp_cfg.screen_only = false;

        let (drop_ctl_tx, drop_ctl_rx) = tokio::sync::oneshot::channel::<()>();
        let (hold_sub_tx, hold_sub_rx) = tokio::sync::watch::channel(false);

        let ctl_task = tokio::spawn(async move {
            let (stream, addr) = ctl_listener.accept().await.unwrap();
            let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
            let caps = CapsUpdate {
                caps: vec![
                    format!("screenport={scr_port}"),
                    format!("inputport={inp_port}"),
                ],
                node_name: Some("desktop".into()),
            }
            .to_frame()
            .unwrap();
            sess.send_inner(caps).await.unwrap();
            let req = loop {
                let f = sess.recv_inner().await.unwrap();
                if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                    break RemoteSessionRequestFrame::from_frame(&f).unwrap();
                }
            };
            sess.send_inner(
                RemoteSessionRespFrame {
                    session_id: req.session_id,
                    accepted: true,
                    reject_reason: None,
                    screen_width: 1280,
                    screen_height: 720,
                    keymap_profile: None,
                    timestamp_ms: 100,
                }
                .to_frame()
                .unwrap(),
            )
            .await
            .unwrap();
            let _ = tokio::time::timeout(SUBCHANNEL_WAIT, drop_ctl_rx).await;
            drop(sess);
        });

        let mut sub_rx1 = hold_sub_rx.clone();
        let scr_task = tokio::spawn(async move {
            let (stream, addr) = scr_listener.accept().await.unwrap();
            let _sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
            let _ = sub_rx1.changed().await;
        });
        let mut sub_rx2 = hold_sub_rx;
        let inp_task = tokio::spawn(async move {
            let (stream, addr) = inp_listener.accept().await.unwrap();
            let _sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
            let _ = sub_rx2.changed().await;
        });

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-ctl-drop-rd-{}-{ctl_port}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let pair_permit = acquire_pair_permit().await;
        let client = AndroidClient::load_or_create(dir.clone(), "android-ctl-drop").unwrap();
        let handle = client.start(
            format!("127.0.0.1:{ctl_port}").parse().unwrap(),
            Some(pin()),
            false,
        );
        wait_connected_with_ports(&handle, scr_port, inp_port, "ctl_drop_rd").await;
        drop(pair_permit);

        let viewer = RemoteViewerHandle::start(&handle, "balanced".into()).unwrap();
        wait_viewer_state(&viewer, RD_CONTROLLING, "ctl_drop_rd controlling").await;

        let t0 = Instant::now();
        let _ = drop_ctl_tx.send(());
        wait_viewer_state(&viewer, RD_ERROR, "ctl_drop_rd error").await;
        assert!(
            t0.elapsed() < Duration::from_secs(4),
            "RD viewer must drop promptly when control exits, took {:?}",
            t0.elapsed()
        );

        let _ = hold_sub_tx.send(true);
        handle.stop();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_task).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, inp_task).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Part B: on_network_changed() bumps control_epoch and drives MirrorHost promptly to MIRROR_ERROR.
    {
        let shared_cfg = server_cfg();
        let ctl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctl_port = ctl_listener.local_addr().unwrap().port();
        let scr_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let scr_port = scr_listener.local_addr().unwrap().port();

        let mut scr_cfg = shared_cfg.clone();
        scr_cfg.pin = None;
        scr_cfg.resume_only = true;
        scr_cfg.screen_only = true;

        let (hold_tx, hold_rx) = tokio::sync::watch::channel(false);
        let mut hold1 = hold_rx.clone();
        let ctl_task = tokio::spawn(async move {
            let (stream, addr) = ctl_listener.accept().await.unwrap();
            let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
            let caps = CapsUpdate {
                caps: vec![format!("screenport={scr_port}")],
                node_name: Some("desktop".into()),
            }
            .to_frame()
            .unwrap();
            sess.send_inner(caps).await.unwrap();
            let req = loop {
                let f = sess.recv_inner().await.unwrap();
                if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                    break RemoteSessionRequestFrame::from_frame(&f).unwrap();
                }
            };
            sess.send_inner(
                RemoteSessionRespFrame {
                    session_id: req.session_id,
                    accepted: true,
                    reject_reason: None,
                    screen_width: 1080,
                    screen_height: 1920,
                    keymap_profile: None,
                    timestamp_ms: 100,
                }
                .to_frame()
                .unwrap(),
            )
            .await
            .unwrap();
            let _ = hold1.changed().await;
        });
        let mut hold2 = hold_rx;
        let scr_task = tokio::spawn(async move {
            let (stream, addr) = scr_listener.accept().await.unwrap();
            let _sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
            let _ = hold2.changed().await;
        });

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-netchg-mirror-{}-{ctl_port}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let pair_permit = acquire_pair_permit().await;
        let client = AndroidClient::load_or_create(dir.clone(), "android-netchg-mirror").unwrap();
        let handle = client.start(
            format!("127.0.0.1:{ctl_port}").parse().unwrap(),
            Some(pin()),
            false,
        );
        wait_connected_with_ports(&handle, scr_port, 45719, "netchg_mirror").await;
        drop(pair_permit);

        let mirror = MirrorHostHandle::start(
            &handle,
            MirrorHostConfig {
                width: 1080,
                height: 1920,
                allow_control: false,
                pull_session_id: None,
            },
        )
        .unwrap();
        wait_mirror_state(&mirror, MIRROR_STREAMING, "netchg_mirror streaming").await;
        let _ = mirror.take_directive_json();

        let t0 = Instant::now();
        handle.on_network_changed();
        wait_mirror_state(&mirror, MIRROR_ERROR, "netchg_mirror error").await;
        assert!(t0.elapsed() < Duration::from_secs(3));
        let stop_dir: serde_json::Value =
            serde_json::from_str(&mirror.take_directive_json()).unwrap();
        assert_eq!(stop_dir["stop"], true);

        let _ = hold_tx.send(true);
        handle.stop();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_task).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[tokio::test]
async fn android_subchannel_liveness_blackhole_transitions_to_error() {
    use tetherly_android::{MirrorHostConfig, MirrorHostHandle, MIRROR_STREAMING, RD_CONTROLLING};
    use tetherly_core::frame::{
        decode_unix_ms, pong, CapsUpdate, TYPE_PING, TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::{RemoteSessionRequestFrame, RemoteSessionRespFrame};

    async fn spawn_echo_ctl(
        shared_cfg: SessionConfig,
        ctl_listener: TcpListener,
        scr_port: u16,
        inp_port: u16,
        w: u32,
        h: u32,
        mut stop_rx: tokio::sync::watch::Receiver<bool>,
    ) {
        let (stream, addr) = ctl_listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps = CapsUpdate {
            caps: vec![
                format!("screenport={scr_port}"),
                format!("inputport={inp_port}"),
            ],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps).await.unwrap();
        loop {
            tokio::select! {
                _ = stop_rx.changed() => break,
                f = sess.recv_inner() => {
                    let Ok(f) = f else { break; };
                    if f.ty == TYPE_PING {
                        let ts = decode_unix_ms(&f.payload).unwrap_or(0);
                        let _ = sess.send_inner(pong(ts)).await;
                    } else if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                        let req = RemoteSessionRequestFrame::from_frame(&f).unwrap();
                        let _ = sess.send_inner(
                            RemoteSessionRespFrame {
                                session_id: req.session_id,
                                accepted: true,
                                reject_reason: None,
                                screen_width: w,
                                screen_height: h,
                                keymap_profile: None,
                                timestamp_ms: 100,
                            }
                            .to_frame()
                            .unwrap(),
                        )
                        .await;
                    }
                }
            }
        }
    }

    async fn run_subchannel(
        listener: TcpListener,
        cfg: SessionConfig,
        answer_pings: bool,
        mut stop_rx: tokio::sync::watch::Receiver<bool>,
    ) {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &cfg).await.unwrap();
        if !answer_pings {
            let _ = stop_rx.changed().await;
            return;
        }
        loop {
            tokio::select! {
                _ = stop_rx.changed() => break,
                f = sess.recv_inner() => {
                    let Ok(f) = f else { break; };
                    if f.ty == TYPE_PING {
                        let ts = decode_unix_ms(&f.payload).unwrap_or(0);
                        let _ = sess.send_inner(pong(ts)).await;
                    }
                }
            }
        }
    }

    async fn test_rd_blackhole(blackhole_screen: bool) {
        let shared_cfg = server_cfg();
        let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctl_port = ctl_l.local_addr().unwrap().port();
        let scr_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let scr_port = scr_l.local_addr().unwrap().port();
        let inp_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let inp_port = inp_l.local_addr().unwrap().port();

        let mut scr_cfg = shared_cfg.clone();
        scr_cfg.pin = None;
        scr_cfg.resume_only = true;
        scr_cfg.screen_only = true;
        let mut inp_cfg = shared_cfg.clone();
        inp_cfg.pin = None;
        inp_cfg.resume_only = true;
        inp_cfg.screen_only = false;

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let ctl_h = tokio::spawn(spawn_echo_ctl(
            shared_cfg,
            ctl_l,
            scr_port,
            inp_port,
            1280,
            720,
            stop_rx.clone(),
        ));
        let scr_h = tokio::spawn(run_subchannel(
            scr_l,
            scr_cfg,
            !blackhole_screen,
            stop_rx.clone(),
        ));
        let inp_h = tokio::spawn(run_subchannel(inp_l, inp_cfg, blackhole_screen, stop_rx));

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-bh-rd-{}-{}-{ctl_port}",
            blackhole_screen,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let pair_permit = acquire_pair_permit().await;
        let client = AndroidClient::load_or_create(dir.clone(), "bh-rd").unwrap();
        let handle = client.start(
            format!("127.0.0.1:{ctl_port}").parse().unwrap(),
            Some(pin()),
            false,
        );
        wait_connected_with_ports(&handle, scr_port, inp_port, "bh_rd").await;
        drop(pair_permit);

        let viewer = RemoteViewerHandle::start(&handle, "balanced".into()).unwrap();
        wait_viewer_state(&viewer, RD_CONTROLLING, "bh_rd controlling").await;

        let deadline = Instant::now() + Duration::from_secs(24);
        while viewer.state_code() != RD_ERROR && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            viewer.state_code(),
            RD_ERROR,
            "blackhole_screen={blackhole_screen} err={:?}",
            viewer.last_error()
        );
        let err = viewer.last_error().unwrap_or_default();
        assert!(err.contains("liveness timed out"), "unexpected err={err}");

        let _ = stop_tx.send(true);
        handle.stop();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_h).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_h).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, inp_h).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    async fn test_mirror_blackhole(blackhole_screen: bool) {
        let shared_cfg = server_cfg();
        let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctl_port = ctl_l.local_addr().unwrap().port();
        let scr_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let scr_port = scr_l.local_addr().unwrap().port();
        let inp_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let inp_port = inp_l.local_addr().unwrap().port();

        let mut scr_cfg = shared_cfg.clone();
        scr_cfg.pin = None;
        scr_cfg.resume_only = true;
        scr_cfg.screen_only = true;
        let mut inp_cfg = shared_cfg.clone();
        inp_cfg.pin = None;
        inp_cfg.resume_only = true;
        inp_cfg.screen_only = false;

        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let ctl_h = tokio::spawn(spawn_echo_ctl(
            shared_cfg,
            ctl_l,
            scr_port,
            inp_port,
            1080,
            1920,
            stop_rx.clone(),
        ));
        let scr_h = tokio::spawn(run_subchannel(
            scr_l,
            scr_cfg,
            !blackhole_screen,
            stop_rx.clone(),
        ));
        let inp_h = tokio::spawn(run_subchannel(inp_l, inp_cfg, blackhole_screen, stop_rx));

        let dir = std::env::temp_dir().join(format!(
            "tetherly-android-bh-mir-{}-{}-{ctl_port}",
            blackhole_screen,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let pair_permit = acquire_pair_permit().await;
        let client = AndroidClient::load_or_create(dir.clone(), "bh-mir").unwrap();
        let handle = client.start(
            format!("127.0.0.1:{ctl_port}").parse().unwrap(),
            Some(pin()),
            false,
        );
        wait_connected_with_ports(&handle, scr_port, inp_port, "bh_mir").await;
        drop(pair_permit);

        let mirror = MirrorHostHandle::start(
            &handle,
            MirrorHostConfig {
                width: 1080,
                height: 1920,
                allow_control: true,
                pull_session_id: None,
            },
        )
        .unwrap();
        wait_mirror_state(&mirror, MIRROR_STREAMING, "bh_mir streaming").await;

        let deadline = Instant::now() + Duration::from_secs(24);
        while mirror.state_code() != MIRROR_ERROR && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(
            mirror.state_code(),
            MIRROR_ERROR,
            "blackhole_screen={blackhole_screen} err={:?}",
            mirror.last_error()
        );
        let err = mirror.last_error().unwrap_or_default();
        assert!(err.contains("liveness timed out"), "unexpected err={err}");

        let _ = stop_tx.send(true);
        handle.stop();
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_h).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_h).await;
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, inp_h).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Run all 4 channel blackhole legs concurrently (~15-17s total wall time).
    tokio::join!(
        test_rd_blackhole(true),
        test_rd_blackhole(false),
        test_mirror_blackhole(true),
        test_mirror_blackhole(false),
    );
}

#[tokio::test]
async fn android_outbound_send_file_direct_resume_trailer_reject_cancel_and_relay() {
    use tetherly_android::RelayTarget;
    use tetherly_core::frame::{
        FileDecision, FileDone, FileOffer, InnerFrame, FILE_STREAM_CAP, TYPE_FILE_OFFER,
        TYPE_FILE_REJECT,
    };
    use tetherly_core::{hex_lower, hex_sha256, IncrementalSha256};
    use tetherly_crypto::file_token;
    use tetherly_net::filechan::{
        read_header_with_timeout, recv_chunks_to_sink, recv_digest_trailer,
    };
    use tetherly_net::relay::{
        relay_accept, relay_register, run_relay_server, RelayChannel, RelayServerConfig,
    };

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-outbound-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Part A: Direct TCP (resume_from=65536 + sha256_trailer=true), Reject, Cancel mid-upload.
    let payload_resume: Vec<u8> = (0..(2 * 64 * 1024 + 321))
        .map(|i| (i % 251) as u8)
        .collect();
    let p_resume = dir.join("orig-resume.bin");
    std::fs::write(&p_resume, &payload_resume).unwrap();

    let payload_rej = b"reject-me-please".to_vec();
    let p_rej = dir.join("reject.bin");
    std::fs::write(&p_rej, &payload_rej).unwrap();

    let payload_cancel: Vec<u8> = (0..(2 * 64 * 1024 + 128))
        .map(|i| (i % 193) as u8)
        .collect();
    let p_cancel = dir.join("cancel-out.bin");
    std::fs::write(&p_cancel, &payload_cancel).unwrap();

    let srv_file_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_file_port = srv_file_l.local_addr().unwrap().port();
    let mut shared_cfg = server_cfg();
    shared_cfg.caps = Some(vec![
        FILE_STREAM_CAP.into(),
        format!("fileport={srv_file_port}"),
    ]);

    let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_l.local_addr().unwrap().port();

    let (cancel_chunk1_tx, cancel_chunk1_rx) = tokio::sync::oneshot::channel::<()>();
    let (done_srv_tx, done_srv_rx) = tokio::sync::oneshot::channel::<()>();
    let payload_resume_srv = payload_resume.clone();
    let server = tokio::spawn(async move {
        let (stream, addr) = ctl_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let hh = *sess.handshake_hash();

        let offer1 = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_OFFER {
                break FileOffer::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(offer1.files[0].name, "custom-up.bin");
        assert!(offer1.files[0].sha256_trailer);
        assert_eq!(offer1.files[0].sha256, hex_sha256(&payload_resume_srv));
        sess.send_inner(
            FileDecision::accept_resuming(offer1.transfer_id.clone(), 65_536)
                .accept_frame()
                .unwrap(),
        )
        .await
        .unwrap();

        let (mut data_conn, _) = srv_file_l.accept().await.unwrap();
        let (rx_tid, total, start) =
            read_header_with_timeout(&mut data_conn, Duration::from_secs(5))
                .await
                .unwrap();
        assert_eq!(rx_tid, offer1.transfer_id);
        assert_eq!(total, payload_resume_srv.len() as u64);
        assert_eq!(start, 65_536);
        let tok1 = file_token(&hh, offer1.transfer_id.as_bytes());
        let mut hasher = IncrementalSha256::new();
        hasher.update(&payload_resume_srv[..65_536]);
        let mut sink = payload_resume_srv[..65_536].to_vec();
        let digest = recv_chunks_to_sink(
            &mut data_conn,
            &mut sink,
            &tok1,
            &offer1.transfer_id,
            total,
            start,
            tetherly_core::FILE_MAX,
            hasher,
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        let trailer = recv_digest_trailer(&mut data_conn, &tok1, &offer1.transfer_id)
            .await
            .unwrap();
        assert_eq!(digest, trailer);
        assert_eq!(sink, payload_resume_srv);
        sess.send_inner(
            (FileDone {
                transfer_id: offer1.transfer_id,
                sha256: hex_lower(&digest),
            })
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        let offer2 = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_OFFER {
                break FileOffer::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(offer2.files[0].name, "reject.bin");
        sess.send_inner(
            (FileDecision {
                transfer_id: offer2.transfer_id,
                resume_from: None,
                reverse_pull: false,
            })
            .reject_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        let offer3 = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_OFFER {
                break FileOffer::from_payload(&f.payload).unwrap();
            }
        };
        sess.send_inner(
            (FileDecision {
                transfer_id: offer3.transfer_id.clone(),
                resume_from: None,
                reverse_pull: false,
            })
            .accept_frame()
            .unwrap(),
        )
        .await
        .unwrap();
        let (mut conn3, _) = srv_file_l.accept().await.unwrap();
        let (tid3, _, _) = read_header_with_timeout(&mut conn3, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(tid3, offer3.transfer_id);
        let _ = cancel_chunk1_tx.send(());
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_REJECT {
                let rej = FileDecision::from_payload(&f.payload).unwrap();
                assert_eq!(rej.transfer_id, offer3.transfer_id);
                break;
            }
        }
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, done_srv_rx).await;
    });

    let dir_cli = dir.join("client-direct");
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir_cli, "android-out-direct").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected(&handle, "outbound_direct").await;
    drop(pair_permit);

    let tid1 = handle
        .send_file(&p_resume, Some("../sub/custom-up.bin"))
        .unwrap();
    assert!(tid1.starts_with("tr_") && tid1.len() == 19, "tid={tid1}");
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle.file_transfers_json()).unwrap();
        if let Some(st) = arr.iter().find(|v| v["transfer_id"] == tid1) {
            if st["state"] == "completed" {
                assert_eq!(st["direction"], "outbound");
                assert_eq!(st["bytes_transferred"], payload_resume.len() as u64);
                assert_eq!(st["bytes_received"], 0);
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "tid1 timeout: {}",
            handle.file_transfers_json()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let tid2 = handle.send_file(&p_rej, None).unwrap();
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle.file_transfers_json()).unwrap();
        if let Some(st) = arr.iter().find(|v| v["transfer_id"] == tid2) {
            if st["state"] == "failed" {
                assert_eq!(st["error"], "rejected by peer");
                assert_eq!(st["direction"], "outbound");
                break;
            }
        }
        assert!(Instant::now() < deadline, "tid2 reject timeout");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let tid3 = handle.send_file(&p_cancel, None).unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, cancel_chunk1_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(handle.cancel_file_transfer(&tid3));
    let arr: Vec<serde_json::Value> = serde_json::from_str(&handle.file_transfers_json()).unwrap();
    let st3 = arr.iter().find(|v| v["transfer_id"] == tid3).unwrap();
    assert_eq!(st3["state"], "cancelled");

    let _ = done_srv_tx.send(());
    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .unwrap()
        .unwrap();
    handle.stop();

    // Part B: Blind relay outbound upload via RelayChannel::File.
    let relay_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_l.local_addr().unwrap().to_string();
    let relay_tok = "relay-out-tok".to_string();
    let (relay_stop_tx, relay_stop_rx) = tokio::sync::watch::channel(false);
    let relay_task = tokio::spawn(run_relay_server(
        relay_l,
        RelayServerConfig {
            token: Some(relay_tok.clone()),
            ..Default::default()
        },
        relay_stop_rx,
    ));

    let relay_payload = b"hello-relay-outbound-tfl2-upload-payload!".to_vec();
    let p_relay = dir.join("relay-out.bin");
    std::fs::write(&p_relay, &relay_payload).unwrap();

    let relay_cfg = server_cfg();
    let host_id = relay_cfg.identity.device_id().as_str().to_string();
    let mut host_ctrl = relay_register(
        &relay_addr,
        &host_id,
        Some(&relay_tok),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    let (done_relay_tx, done_relay_rx) = tokio::sync::oneshot::channel::<()>();
    let done_relay_tx = Arc::new(Mutex::new(Some(done_relay_tx)));

    let host_task = tokio::spawn({
        let relay_addr = relay_addr.clone();
        let relay_tok = relay_tok.clone();
        let relay_payload = relay_payload.clone();
        async move {
            let (hh_tx, hh_rx) =
                tokio::sync::oneshot::channel::<([u8; 32], tokio::sync::mpsc::Sender<InnerFrame>)>(
                );
            let hh_tx = Arc::new(Mutex::new(Some(hh_tx)));
            let mut ctl_sender_rx_opt = Some(hh_rx);
            let mut synth = 2000u16;
            while let Ok((rdv_id, ch)) = host_ctrl.next_incoming().await {
                synth = synth.saturating_add(1);
                let addr: std::net::SocketAddr = format!("127.0.0.1:{synth}").parse().unwrap();
                let s = relay_accept(
                    &relay_addr,
                    &rdv_id,
                    Some(&relay_tok),
                    Duration::from_secs(5),
                )
                .await
                .unwrap();
                match ch {
                    RelayChannel::Control => {
                        let mut sess = accept_session(s, addr, &relay_cfg).await.unwrap();
                        let hh = *sess.handshake_hash();
                        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
                        if let Some(htx) = hh_tx.lock().unwrap().take() {
                            let _ = htx.send((hh, tx));
                        }
                        tokio::spawn(async move {
                            loop {
                                tokio::select! {
                                    out = rx.recv() => {
                                        let Some(f) = out else { break; };
                                        if sess.send_inner(f).await.is_err() { break; }
                                    }
                                    inf = sess.recv_inner() => {
                                        let Ok(f) = inf else { break; };
                                        if f.ty == TYPE_FILE_OFFER {
                                            let off = FileOffer::from_payload(&f.payload).unwrap();
                                            let acc = FileDecision {
                                                transfer_id: off.transfer_id,
                                                resume_from: None,
                                                reverse_pull: false,
                                            }
                                            .accept_frame()
                                            .unwrap();
                                            let _ = sess.send_inner(acc).await;
                                        }
                                    }
                                }
                            }
                        });
                    }
                    RelayChannel::File => {
                        let (hh, ctl_tx) = ctl_sender_rx_opt.take().unwrap().await.unwrap();
                        let rp = relay_payload.clone();
                        let dtx = done_relay_tx.clone();
                        tokio::spawn(async move {
                            let mut fs = s;
                            let (tid, total, start) =
                                read_header_with_timeout(&mut fs, Duration::from_secs(5))
                                    .await
                                    .unwrap();
                            let tok = file_token(&hh, tid.as_bytes());
                            let mut sink = Vec::new();
                            let digest = recv_chunks_to_sink(
                                &mut fs,
                                &mut sink,
                                &tok,
                                &tid,
                                total,
                                start,
                                tetherly_core::FILE_MAX,
                                IncrementalSha256::new(),
                                |_, _| Ok(()),
                            )
                            .await
                            .unwrap();
                            assert_eq!(sink, rp);
                            let _ = ctl_tx
                                .send(
                                    (FileDone {
                                        transfer_id: tid,
                                        sha256: hex_lower(&digest),
                                    })
                                    .to_frame()
                                    .unwrap(),
                                )
                                .await;
                            if let Some(tx) = dtx.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                        });
                        break;
                    }
                    _ => {}
                }
            }
        }
    });

    let dir_rcli = dir.join("client-relay");
    let pair_permit = acquire_pair_permit().await;
    let client_r = AndroidClient::load_or_create(dir_rcli, "android-out-relay").unwrap();
    let handle_r = client_r
        .start_multi_with_relay(
            vec![],
            Some(RelayTarget {
                relay_addr: relay_addr.clone(),
                target_device_id: Some(host_id.clone()),
                relay_token: Some(relay_tok),
            }),
            Some(pin()),
            false,
        )
        .unwrap();
    wait_connected(&handle_r, "outbound_relay").await;
    drop(pair_permit);

    let tid_r = handle_r.send_file(&p_relay, None).unwrap();
    tokio::time::timeout(SUBCHANNEL_WAIT, done_relay_rx)
        .await
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle_r.file_transfers_json()).unwrap();
        if let Some(st) = arr.iter().find(|v| v["transfer_id"] == tid_r) {
            if st["state"] == "completed" {
                assert_eq!(st["bytes_transferred"], relay_payload.len() as u64);
                break;
            }
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    handle_r.stop();
    let _ = relay_stop_tx.send(true);
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, host_task).await;
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, relay_task).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_direct_prefers_tflr_when_peer_fileport_nonzero_and_detach_cancels_pull() {
    use tetherly_core::frame::{
        FileDecision, FileDone, FileMeta, FileOffer, FILE_REVERSE_PULL_MAGIC, TYPE_FILE_ACCEPT,
        TYPE_FILE_DONE,
    };
    use tetherly_core::hex_sha256;
    use tetherly_crypto::{counter_nonce, file_token, FileCipher};
    use tetherly_net::filechan::{send_chunks_from, FILE_MAGIC_V2};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let srv_file_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_file_port = srv_file_l.local_addr().unwrap().port();
    let mut shared_cfg = server_cfg();
    shared_cfg.caps = Some(vec![format!("fileport={srv_file_port}")]);

    let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_l.local_addr().unwrap().port();

    let payload_ok = b"direct-lan-tflr-preferred-ok".to_vec();
    let sha_ok = hex_sha256(&payload_ok);
    let payload_detach: Vec<u8> = (0..(2 * 64 * 1024 + 512))
        .map(|i| (i % 233) as u8)
        .collect();
    let sha_detach = hex_sha256(&payload_detach);

    let (chunk1_tx, chunk1_rx) = tokio::sync::oneshot::channel::<()>();
    let (done_srv_tx, done_srv_rx) = tokio::sync::oneshot::channel::<()>();
    let payload_ok_srv = payload_ok.clone();
    let payload_detach_srv = payload_detach.clone();

    let server = tokio::spawn(async move {
        let (stream, addr) = ctl_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let hh = *sess.handshake_hash();

        let offer1 = FileOffer {
            transfer_id: "tr_direct_tflr_1".into(),
            files: vec![FileMeta {
                name: "direct-tflr.txt".into(),
                size: payload_ok_srv.len() as u64,
                sha256: sha_ok,
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer1.to_frame().unwrap()).await.unwrap();
        let acc1 = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                break FileDecision::from_payload(&f.payload).unwrap();
            }
        };
        assert!(
            acc1.reverse_pull,
            "direct with peer fileport > 0 must prefer TFLR"
        );

        let (mut s1, _) = srv_file_l.accept().await.unwrap();
        let mut magic = [0u8; 4];
        s1.read_exact(&mut magic).await.unwrap();
        assert_eq!(magic, FILE_REVERSE_PULL_MAGIC);
        let mut tok = [0u8; 32];
        s1.read_exact(&mut tok).await.unwrap();
        let id_len = s1.read_u16().await.unwrap() as usize;
        let mut id_buf = vec![0u8; id_len];
        s1.read_exact(&mut id_buf).await.unwrap();
        let _start = s1.read_u64().await.unwrap();
        assert_eq!(std::str::from_utf8(&id_buf).unwrap(), "tr_direct_tflr_1");
        assert_eq!(tok, file_token(&hh, b"tr_direct_tflr_1"));
        send_chunks_from(
            &mut s1,
            &tok,
            "tr_direct_tflr_1",
            payload_ok_srv.len() as u64,
            0,
            &payload_ok_srv,
        )
        .await
        .unwrap();
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_DONE {
                let d = FileDone::from_payload(&f.payload).unwrap();
                assert_eq!(d.transfer_id, "tr_direct_tflr_1");
                break;
            }
        }

        let offer2 = FileOffer {
            transfer_id: "tr_detach_pull".into(),
            files: vec![FileMeta {
                name: "detach-pull.bin".into(),
                size: payload_detach_srv.len() as u64,
                sha256: sha_detach,
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(offer2.to_frame().unwrap()).await.unwrap();
        let acc2 = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT {
                break FileDecision::from_payload(&f.payload).unwrap();
            }
        };
        assert!(acc2.reverse_pull);
        let (mut s2, _) = srv_file_l.accept().await.unwrap();
        let mut hdr = [0u8; 4 + 32];
        s2.read_exact(&mut hdr).await.unwrap();
        let id2_len = s2.read_u16().await.unwrap() as usize;
        let mut id2_buf = vec![0u8; id2_len];
        s2.read_exact(&mut id2_buf).await.unwrap();
        let _start2 = s2.read_u64().await.unwrap();

        let tok2 = file_token(&hh, b"tr_detach_pull");
        let lp = |b: &[u8]| {
            let mut v = Vec::with_capacity(4 + b.len());
            v.extend_from_slice(&(b.len() as u32).to_be_bytes());
            v.extend_from_slice(b);
            v
        };
        s2.write_all(&FILE_MAGIC_V2).await.unwrap();
        s2.write_all(&lp(b"tr_detach_pull")).await.unwrap();
        s2.write_all(&lp(&(payload_detach_srv.len() as u64).to_be_bytes()))
            .await
            .unwrap();
        s2.write_all(&lp(&0u64.to_be_bytes())).await.unwrap();
        let cipher = FileCipher::new(&tok2);
        let mut aad = Vec::from(b"tr_detach_pull".as_slice());
        aad.extend_from_slice(&0u64.to_le_bytes());
        let mut ct = Vec::new();
        cipher
            .seal_append(
                &counter_nonce(1),
                &aad,
                &payload_detach_srv[..65_536],
                &mut ct,
            )
            .unwrap();
        s2.write_all(&lp(&ct)).await.unwrap();
        s2.flush().await.unwrap();
        let _ = chunk1_tx.send(());
        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, done_srv_rx).await;
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-tflr-direct-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-tflr-pref").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected(&handle, "tflr_pref").await;
    drop(pair_permit);

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        if !handle.take_received_files().is_empty() {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    tokio::time::timeout(SUBCHANNEL_WAIT, chunk1_rx)
        .await
        .unwrap()
        .unwrap();
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle.file_transfers_json()).unwrap();
        if let Some(st) = arr.iter().find(|v| v["transfer_id"] == "tr_detach_pull") {
            if st["bytes_received"].as_u64().unwrap_or(0) >= 65_536 {
                break;
            }
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    handle.stop();
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle.file_transfers_json()).unwrap();
        if let Some(st) = arr.iter().find(|v| v["transfer_id"] == "tr_detach_pull") {
            if st["state"] == "failed" || st["state"] == "cancelled" {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "detach did not stop pull: {}",
            handle.file_transfers_json()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let part_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let part_files: Vec<_> = std::fs::read_dir(dir.join("inbox"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        if part_files.is_empty() {
            break;
        }
        assert!(
            Instant::now() < part_deadline,
            ".part file must be removed after detach"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let _ = done_srv_tx.send(());
    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_handoff_media_command_and_rd_audio_toggle_e2e() {
    let _audio_guard = acquire_rd_audio_lock().await;
    use tetherly_android::rd_viewer::set_audio_enabled;
    use tetherly_android::{RemoteViewerHandle, RD_CONTROLLING, RD_IDLE};
    use tetherly_core::frame::{
        CapsUpdate, ResourceHandoffFrame, TYPE_MEDIA_COMMAND, TYPE_REMOTE_SESSION_CLOSE,
        TYPE_REMOTE_SESSION_REQUEST, TYPE_RESOURCE_HANDOFF,
    };
    use tetherly_core::media::{MediaCommand, MediaCommandFrame};
    use tetherly_core::{RemoteSessionRequestFrame, RemoteSessionRespFrame, SCREEN_AUDIO_CAP};

    struct AudioReset;
    impl Drop for AudioReset {
        fn drop(&mut self) {
            set_audio_enabled(true);
        }
    }
    let _reset = AudioReset;

    let shared_cfg = server_cfg();
    let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_l.local_addr().unwrap().port();
    let scr_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_l.local_addr().unwrap().port();
    let inp_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inp_port = inp_l.local_addr().unwrap().port();

    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;
    let mut inp_cfg = shared_cfg.clone();
    inp_cfg.pin = None;
    inp_cfg.resume_only = true;
    inp_cfg.screen_only = false;

    let (handoff_tx, handoff_rx) = tokio::sync::oneshot::channel::<ResourceHandoffFrame>();
    let (media_tx, media_rx) = tokio::sync::oneshot::channel::<Vec<MediaCommand>>();
    let (scr_caps_tx, scr_caps_rx) = tokio::sync::oneshot::channel::<Vec<Vec<String>>>();

    let ctl_task = tokio::spawn(async move {
        let (stream, addr) = ctl_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let caps = CapsUpdate {
            caps: vec![
                format!("screenport={scr_port}"),
                format!("inputport={inp_port}"),
            ],
            node_name: Some("desktop".into()),
        }
        .to_frame()
        .unwrap();
        sess.send_inner(caps).await.unwrap();

        let mut media_cmds = Vec::new();
        let mut got_handoff = None;
        let mut handoff_tx = Some(handoff_tx);
        let mut media_tx = Some(media_tx);
        let mut closed = 0;

        loop {
            let Ok(f) = sess.recv_inner().await else {
                break;
            };
            match f.ty {
                TYPE_RESOURCE_HANDOFF => {
                    let h = ResourceHandoffFrame::from_payload(&f.payload).unwrap();
                    got_handoff = Some(h.clone());
                    if let Some(tx) = handoff_tx.take() {
                        let _ = tx.send(h);
                    }
                }
                TYPE_MEDIA_COMMAND => {
                    let mc = MediaCommandFrame::from_payload(&f.payload).unwrap();
                    media_cmds.push(mc.command);
                    if media_cmds.len() == 8 {
                        if let Some(tx) = media_tx.take() {
                            let _ = tx.send(media_cmds.clone());
                        }
                    }
                }
                TYPE_REMOTE_SESSION_REQUEST => {
                    let req = RemoteSessionRequestFrame::from_frame(&f).unwrap();
                    sess.send_inner(
                        RemoteSessionRespFrame {
                            session_id: req.session_id,
                            accepted: true,
                            reject_reason: None,
                            screen_width: 1280,
                            screen_height: 720,
                            keymap_profile: None,
                            timestamp_ms: 100,
                        }
                        .to_frame()
                        .unwrap(),
                    )
                    .await
                    .unwrap();
                }
                TYPE_REMOTE_SESSION_CLOSE => {
                    closed += 1;
                    if closed >= 2 && got_handoff.is_some() && media_cmds.len() >= 8 {
                        break;
                    }
                }
                _ => {}
            }
        }
    });

    let scr_task = tokio::spawn(async move {
        let mut caps_seen = Vec::new();
        for _ in 0..2 {
            let (stream, addr) = scr_l.accept().await.unwrap();
            let mut sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
            caps_seen.push(sess.peer_hello.caps.clone());
            tokio::spawn(async move { while sess.recv_inner().await.is_ok() {} });
        }
        let _ = scr_caps_tx.send(caps_seen);
    });
    let inp_task = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, addr) = inp_l.accept().await.unwrap();
            let mut sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
            tokio::spawn(async move { while sess.recv_inner().await.is_ok() {} });
        }
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-p2-e2e-{}-{ctl_port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-p2-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected_with_ports(&handle, scr_port, inp_port, "p2_e2e").await;
    drop(pair_permit);

    assert!(!handle.send_handoff("javascript:alert(1)", None));
    assert!(!handle.send_handoff("file:///etc/passwd", None));
    assert!(handle.send_handoff("https://tetherly.example/docs?q=1", Some("Tetherly\nDocs")));
    let ho = tokio::time::timeout(SUBCHANNEL_WAIT, handoff_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ho.url, "https://tetherly.example/docs?q=1");
    assert_eq!(ho.title, "TetherlyDocs");
    assert!(ho.auto_open_requested);

    assert!(!handle.send_media_command("unknown_cmd"));
    for cmd in [
        "play_pause",
        "next",
        "previous",
        "prev",
        "volume_up",
        "volume_down",
        "mute",
        "stop",
    ] {
        assert!(handle.send_media_command(cmd), "cmd={cmd} must succeed");
    }
    let cmds = tokio::time::timeout(SUBCHANNEL_WAIT, media_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        cmds,
        vec![
            MediaCommand::PlayPause,
            MediaCommand::Next,
            MediaCommand::Previous,
            MediaCommand::Previous,
            MediaCommand::SetVolume { volume_percent: 60 },
            MediaCommand::SetVolume { volume_percent: 50 },
            MediaCommand::ToggleMute,
            MediaCommand::Stop,
        ]
    );

    set_audio_enabled(false);
    let v1 = RemoteViewerHandle::start(&handle, "balanced".into()).unwrap();
    wait_viewer_state(&v1, RD_CONTROLLING, "audio_off controlling").await;
    v1.stop();
    wait_viewer_state(&v1, RD_IDLE, "audio_off idle").await;

    set_audio_enabled(true);
    let v2 = RemoteViewerHandle::start(&handle, "balanced".into()).unwrap();
    wait_viewer_state(&v2, RD_CONTROLLING, "audio_on controlling").await;
    v2.stop();
    wait_viewer_state(&v2, RD_IDLE, "audio_on idle").await;

    let caps_seen = tokio::time::timeout(SUBCHANNEL_WAIT, scr_caps_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(caps_seen.len(), 2);
    assert!(
        !caps_seen[0].iter().any(|c| c == SCREEN_AUDIO_CAP),
        "audio_off must omit SCREEN_AUDIO_CAP: {:?}",
        caps_seen[0]
    );
    assert!(
        caps_seen[1].iter().any(|c| c == SCREEN_AUDIO_CAP),
        "audio_on must advertise SCREEN_AUDIO_CAP: {:?}",
        caps_seen[1]
    );

    handle.stop();
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, ctl_task).await;
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_task).await;
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, inp_task).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn outbound_upload_survives_network_change_and_rd_sends_tunnel_heartbeats() {
    use tetherly_android::RD_CONTROLLING;
    use tetherly_core::frame::{
        hex_lower, hex_sha256, CapsUpdate, FileDone, FileMeta, FileOffer, TYPE_FILE_OFFER,
        TYPE_FILE_REJECT, TYPE_INPUT_TUNNEL_HEARTBEAT, TYPE_REMOTE_SESSION_CLOSE,
        TYPE_REMOTE_SESSION_REQUEST,
    };
    use tetherly_core::input_tunnel::InputTunnelHeartbeatFrame;
    use tetherly_core::{
        IncrementalSha256, RemoteSessionRequestFrame, RemoteSessionRespFrame, FILE_STREAM_CAP,
    };
    use tetherly_crypto::file_token;
    use tetherly_net::filechan::{
        read_header_with_timeout, recv_chunks_to_sink, recv_digest_trailer,
    };

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-netchg-hb-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 4 chunks (256 KiB + 512B) so we trigger on_network_changed() mid-upload.
    let payload: Vec<u8> = (0..(256 * 1024 + 512)).map(|i| (i % 241) as u8).collect();
    let src_path = dir.join("survive.bin");
    std::fs::write(&src_path, &payload).unwrap();

    let srv_file_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_file_port = srv_file_l.local_addr().unwrap().port();
    let scr_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let scr_port = scr_l.local_addr().unwrap().port();
    let inp_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let inp_port = inp_l.local_addr().unwrap().port();
    let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_l.local_addr().unwrap().port();

    let shared_cfg = server_cfg();
    let mut ctl_cfg = shared_cfg.clone();
    ctl_cfg.caps = Some(vec![
        FILE_STREAM_CAP.into(),
        format!("fileport={srv_file_port}"),
        format!("screenport={scr_port}"),
        format!("inputport={inp_port}"),
    ]);
    let mut scr_cfg = shared_cfg.clone();
    scr_cfg.pin = None;
    scr_cfg.resume_only = true;
    scr_cfg.screen_only = true;
    let mut inp_cfg = shared_cfg;
    inp_cfg.pin = None;
    inp_cfg.resume_only = true;

    let (mid_chunk_tx, mid_chunk_rx) = tokio::sync::oneshot::channel::<()>();
    let (netchg_done_tx, netchg_done_rx) = tokio::sync::oneshot::channel::<()>();
    let (hb_tx, hb_rx) = tokio::sync::oneshot::channel::<InputTunnelHeartbeatFrame>();
    let (in_rej_tx, in_rej_rx) = tokio::sync::oneshot::channel::<String>();

    let payload_srv = payload.clone();
    let srv_task = tokio::spawn(async move {
        let (stream, addr) = ctl_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &ctl_cfg).await.unwrap();
        let hh = *sess.handshake_hash();
        sess.send_inner(
            CapsUpdate {
                caps: vec![
                    FILE_STREAM_CAP.into(),
                    format!("fileport={srv_file_port}"),
                    format!("screenport={scr_port}"),
                    format!("inputport={inp_port}"),
                ],
                node_name: Some("desktop".into()),
            }
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        // 1) Outbound file upload: trigger mid-chunk pause so handle.on_network_changed() fires
        //    during active streaming, then finish receiving + send FileDone.
        let offer = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_OFFER {
                break tetherly_core::frame::FileOffer::from_payload(&f.payload).unwrap();
            }
        };
        sess.send_inner(
            (tetherly_core::frame::FileDecision {
                transfer_id: offer.transfer_id.clone(),
                resume_from: None,
                reverse_pull: false,
            })
            .accept_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        let (mut data_conn, _) = srv_file_l.accept().await.unwrap();
        let (rx_tid, total, start) =
            read_header_with_timeout(&mut data_conn, Duration::from_secs(5))
                .await
                .unwrap();
        assert_eq!(rx_tid, offer.transfer_id);
        let tok = file_token(&hh, offer.transfer_id.as_bytes());
        let mut mid_tx = Some(mid_chunk_tx);
        let mut netchg_rx = Some(netchg_done_rx);
        let mut sink = Vec::new();
        let mut bytes_seen = 0u64;
        // Wait for netchg after chunk 1, then drain remaining chunks.
        let mut mid_notified = false;
        let digest = recv_chunks_to_sink(
            &mut data_conn,
            &mut sink,
            &tok,
            &offer.transfer_id,
            total,
            start,
            tetherly_core::FILE_MAX,
            IncrementalSha256::new(),
            |_, len| {
                bytes_seen += len as u64;
                if !mid_notified && bytes_seen >= 64 * 1024 {
                    mid_notified = true;
                    if let Some(tx) = mid_tx.take() {
                        let _ = tx.send(());
                    }
                }
                Ok(())
            },
        )
        .await
        .unwrap();
        if let Some(rx) = netchg_rx.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
        }
        let trailer = recv_digest_trailer(&mut data_conn, &tok, &offer.transfer_id)
            .await
            .unwrap();
        assert_eq!(digest, trailer);
        assert_eq!(sink, payload_srv);
        sess.send_inner(
            (FileDone {
                transfer_id: offer.transfer_id,
                sha256: hex_lower(&digest),
            })
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        // 2) Accept RD session and wait for a 2s TYPE_INPUT_TUNNEL_HEARTBEAT frame.
        let req = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_REQUEST {
                break RemoteSessionRequestFrame::from_frame(&f).unwrap();
            }
        };
        sess.send_inner(
            RemoteSessionRespFrame {
                session_id: req.session_id.clone(),
                accepted: true,
                reject_reason: None,
                screen_width: 1280,
                screen_height: 720,
                keymap_profile: None,
                timestamp_ms: 100,
            }
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        let hb = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_INPUT_TUNNEL_HEARTBEAT {
                break InputTunnelHeartbeatFrame::from_frame(&f).unwrap();
            }
        };
        assert_eq!(hb.session_id, req.session_id);
        let _ = hb_tx.send(hb);

        // Wait for viewer close before inbound FileOffer/cancel check.
        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_REMOTE_SESSION_CLOSE {
                break;
            }
        }

        // 3) Send inbound FileOffer with bogus unreachable fileport after clearing reverse_pull?
        // Actually phone has bound_file_port so with desktop fileport=0 direct TCP offer enters
        // pending_files; then client calls cancel_file_transfer and desktop sees TYPE_FILE_REJECT.
        sess.send_inner(
            CapsUpdate {
                caps: vec!["fileport=0".into()],
                node_name: Some("desktop".into()),
            }
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();
        let in_tid = "tr_e2e_in_rej".to_string();
        sess.send_inner(
            (FileOffer {
                transfer_id: in_tid.clone(),
                files: vec![FileMeta {
                    name: "cancel_in.bin".into(),
                    size: 128 * 1024,
                    sha256: hex_sha256(&[0u8; 4]),
                    bundle: None,
                    sha256_trailer: false,
                }],
                file_key: None,
            })
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_REJECT {
                let dec = tetherly_core::frame::FileDecision::from_payload(&f.payload).unwrap();
                let _ = in_rej_tx.send(dec.transfer_id);
                break;
            }
        }
    });

    let scr_task = tokio::spawn(async move {
        let (stream, addr) = scr_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &scr_cfg).await.unwrap();
        while sess.recv_inner().await.is_ok() {}
    });
    let inp_task = tokio::spawn(async move {
        let (stream, addr) = inp_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &inp_cfg).await.unwrap();
        while sess.recv_inner().await.is_ok() {}
    });

    let dir_cli = dir.join("client");
    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir_cli, "android-a4-a5").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected_with_ports(&handle, scr_port, inp_port, "a4_a5").await;
    drop(pair_permit);

    let tid = handle.send_file(&src_path, None).unwrap();
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, mid_chunk_rx)
        .await
        .unwrap();
    let ep_before = handle.control_epoch();
    handle.on_network_changed();
    assert_eq!(handle.control_epoch(), ep_before);
    let _ = netchg_done_tx.send(());

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let arr: Vec<serde_json::Value> =
            serde_json::from_str(&handle.file_transfers_json()).unwrap();
        if let Some(st) = arr.iter().find(|t| t["transfer_id"] == tid) {
            if st["state"] == "completed" {
                break;
            }
            assert_ne!(
                st["state"], "failed",
                "upload must survive on_network_changed: {st:?}"
            );
        }
        assert!(Instant::now() < deadline, "outbound upload timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let viewer = RemoteViewerHandle::start(&handle, "balanced".into()).unwrap();
    wait_viewer_state(&viewer, RD_CONTROLLING, "a5_hb controlling").await;
    let hb = tokio::time::timeout(Duration::from_secs(5), hb_rx)
        .await
        .expect("timed out waiting for 2s TYPE_INPUT_TUNNEL_HEARTBEAT")
        .unwrap();
    assert!(hb.seq >= 1);
    viewer.stop();
    wait_viewer_state(&viewer, tetherly_android::RD_IDLE, "a5_hb idle").await;

    let rej_tid_deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        if handle.cancel_file_transfer("tr_e2e_in_rej") {
            break;
        }
        assert!(
            Instant::now() < rej_tid_deadline,
            "inbound offer never appeared"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rej_seen = tokio::time::timeout(SUBCHANNEL_WAIT, in_rej_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rej_seen, "tr_e2e_in_rej");

    handle.stop();
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, srv_task).await;
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, scr_task).await;
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, inp_task).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn desktop_to_mobile_handoff_media_locate_end_to_end_and_disconnect_clearing() {
    use tetherly_core::frame::ResourceHandoffFrame;
    use tetherly_core::locate::{LocatePattern, LocateRequestFrame, LocateStopFrame};
    use tetherly_core::media::{MediaStateFrame, PlaybackState};

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-track-c-e2e-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);

    let ctl_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctl_port = ctl_l.local_addr().unwrap().port();
    let shared_cfg = server_cfg();

    let (caps_tx, caps_rx) = tokio::sync::oneshot::channel::<Vec<String>>();
    let (drop_tx, drop_rx) = tokio::sync::oneshot::channel::<()>();

    let srv_task = tokio::spawn(async move {
        let (stream, addr) = ctl_l.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        let _ = caps_tx.send(sess.peer_hello.caps.clone());

        // Unsafe handoff must be ignored; valid HTTPS must arrive.
        sess.send_inner(
            ResourceHandoffFrame {
                id: "ho-bad".into(),
                url: "javascript:alert(1)".into(),
                title: "Bad".into(),
                auto_open_requested: true,
                timestamp_ms: 100,
            }
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();
        sess.send_inner(
            ResourceHandoffFrame::new(
                "ho-1",
                "https://example.org/hello",
                "Hello\nWorld",
                true,
                123_456,
            )
            .unwrap()
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();
        sess.send_inner(
            MediaStateFrame {
                player_id: "vlc".into(),
                state: PlaybackState::Paused,
                title: "Song".into(),
                artist: "Band".into(),
                album: "LP".into(),
                position_ms: 10_000,
                duration_ms: 90_000,
                volume_percent: 44,
                muted: true,
                can_play: true,
                can_pause: false,
                can_go_next: false,
                can_go_previous: true,
                can_seek: true,
                timestamp_ms: 777_000,
            }
            .to_frame()
            .unwrap(),
        )
        .await
        .unwrap();
        sess.send_inner(
            LocateRequestFrame {
                request_id: "loc-e2e".into(),
                duration_secs: 45,
                pattern: LocatePattern::Siren,
                override_silent: true,
                message: Some("Desk Ring".into()),
                timestamp_ms: 888_000,
            }
            .to_inner_frame()
            .unwrap(),
        )
        .await
        .unwrap();
        sess.send_inner(
            LocateStopFrame {
                request_id: Some("loc-e2e".into()),
                reason: "found".into(),
                timestamp_ms: 889_000,
            }
            .to_inner_frame()
            .unwrap(),
        )
        .await
        .unwrap();

        let _ = tokio::time::timeout(SUBCHANNEL_WAIT, drop_rx).await;
        drop(sess);
    });

    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(&dir, "android-track-c").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{ctl_port}").parse().unwrap(),
        Some(pin()),
        false,
    );
    wait_connected(&handle, "track_c_e2e").await;
    drop(pair_permit);

    let caps = tokio::time::timeout(SUBCHANNEL_WAIT, caps_rx)
        .await
        .unwrap()
        .unwrap();
    for expected in ["handoff", "media", "locate"] {
        assert!(
            caps.iter().any(|c| c == expected),
            "peer_hello.caps missing {expected}: {caps:?}"
        );
    }

    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    let mut ho_vec: Vec<serde_json::Value> = Vec::new();
    let mut med_json = String::new();
    let mut loc_vec = Vec::new();
    while Instant::now() < deadline {
        if ho_vec.is_empty() {
            let s = handle.take_handoffs_json();
            if s != "[]" {
                ho_vec = serde_json::from_str(&s).unwrap();
            }
        }
        if med_json.is_empty() {
            med_json = handle.media_state_json();
        }
        let ls = handle.take_locate_events_json();
        if ls != "[]" {
            let more: Vec<serde_json::Value> = serde_json::from_str(&ls).unwrap();
            loc_vec.extend(more);
        }
        if !ho_vec.is_empty() && !med_json.is_empty() && loc_vec.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(ho_vec.len(), 1);
    assert_eq!(ho_vec[0]["id"], "ho-1");
    assert_eq!(ho_vec[0]["url"], "https://example.org/hello");
    assert_eq!(ho_vec[0]["auto_open"], true);
    assert_eq!(ho_vec[0]["received_ms"], 123_456);

    let mj: serde_json::Value = serde_json::from_str(&med_json).unwrap();
    assert_eq!(mj["player_id"], "vlc");
    assert_eq!(mj["state"], "paused");
    assert_eq!(mj["volume_percent"], 44);
    assert_eq!(mj["muted"], true);
    assert_eq!(mj["can_play_pause"], true);
    assert_eq!(mj["can_next"], false);
    assert_eq!(mj["can_previous"], true);
    assert_eq!(mj["can_seek"], true);
    assert_eq!(mj["updated_ms"], 777_000);

    assert_eq!(loc_vec.len(), 2);
    assert_eq!(loc_vec[0]["kind"], "start");
    assert_eq!(loc_vec[0]["request_id"], "loc-e2e");
    assert_eq!(loc_vec[0]["duration_secs"], 45);
    assert_eq!(loc_vec[0]["override_silent"], true);
    assert_eq!(loc_vec[0]["message"], "Desk Ring");
    assert_eq!(loc_vec[1]["kind"], "stop");
    assert_eq!(loc_vec[1]["request_id"], "loc-e2e");

    // Re-populate media state wait? It's still set right now; dropping desktop closes control
    // session and must clear latest_media_state!
    assert!(!handle.media_state_json().is_empty());
    let _ = drop_tx.send(());
    let _ = tokio::time::timeout(SUBCHANNEL_WAIT, srv_task).await;

    let clear_deadline = Instant::now() + SUBCHANNEL_WAIT;
    while !handle.media_state_json().is_empty() && Instant::now() < clear_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(handle.media_state_json(), "");
    assert_eq!(handle.take_handoffs_json(), "[]");
    assert_eq!(handle.take_locate_events_json(), "[]");

    handle.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn android_file_key_v2_rejects_downgrade_and_uses_v2_token_both_ways() {
    use tetherly_core::frame::{
        FileDecision, FileDone, FileMeta, FileOffer, FILE_KEY_CAP, IK_CONFIRM_CAP,
        TYPE_FILE_ACCEPT, TYPE_FILE_DONE, TYPE_FILE_OFFER, TYPE_FILE_REJECT,
    };
    use tetherly_core::{hex_lower, hex_sha256};
    use tetherly_crypto::{file_token, file_token_v2, random_file_key};
    use tetherly_net::filechan::{
        read_header_with_timeout, recv_chunks_to_sink, send_chunks_from, FILE_HEADER_TIMEOUT,
    };
    use tokio::net::TcpStream;

    let file_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let srv_file_port = file_srv.local_addr().unwrap().port();
    let mut shared_cfg = server_cfg();
    shared_cfg.caps = Some(vec![
        "notify".into(),
        "clip".into(),
        "file".into(),
        FILE_KEY_CAP.into(),
        IK_CONFIRM_CAP.into(),
        "fileport=0".into(),
    ]);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let in_bytes = b"android-v2-file-key-inbound-secret".to_vec();
    let in_sha = hex_sha256(&in_bytes);
    let in_bytes_srv = in_bytes.clone();
    let in_sha_srv = in_sha.clone();

    let out_bytes = b"android-v2-file-key-outbound-secret".to_vec();
    let out_bytes_srv = out_bytes.clone();

    let (server_ready_out_tx, server_ready_out_rx) = tokio::sync::oneshot::channel::<()>();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        let (stream, addr) = listener.accept().await.unwrap();
        let mut sess = accept_session(stream, addr, &shared_cfg).await.unwrap();
        assert!(sess.peer_hello.caps.iter().any(|c| c == FILE_KEY_CAP));
        assert!(sess.peer_hello.caps.iter().any(|c| c == IK_CONFIRM_CAP));
        let phone_file_port: u16 = sess
            .peer_hello
            .caps
            .iter()
            .find_map(|c| c.strip_prefix("fileport=").and_then(|s| s.parse().ok()))
            .expect("phone must advertise bound fileport=<port>");
        let hh = *sess.handshake_hash();

        // 1. Downgrade attempt: server advertised filekey=1 but sends file_key: None -> rejected.
        let downgrade = FileOffer {
            transfer_id: "tr_android_downgrade".into(),
            files: vec![FileMeta {
                name: "downgrade.bin".into(),
                size: 4,
                sha256: hex_sha256(b"test"),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: None,
        };
        sess.send_inner(downgrade.to_frame().unwrap())
            .await
            .unwrap();
        let (ty, dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(ty, TYPE_FILE_REJECT);
        assert_eq!(dec.transfer_id, "tr_android_downgrade");

        // 2. Malformed file_key -> rejected.
        let malformed = FileOffer {
            transfer_id: "tr_android_bad_key".into(),
            files: vec![FileMeta {
                name: "bad.bin".into(),
                size: 4,
                sha256: hex_sha256(b"test"),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: Some("GGGG".into()),
        };
        sess.send_inner(malformed.to_frame().unwrap())
            .await
            .unwrap();
        let (ty, dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(ty, TYPE_FILE_REJECT);
        assert_eq!(dec.transfer_id, "tr_android_bad_key");

        // 3. Valid v2 file_key inbound transfer (push with file_token_v2).
        let in_tid = "tr_android_v2_ok".to_string();
        let in_key = random_file_key();
        let offer_ok = FileOffer {
            transfer_id: in_tid.clone(),
            files: vec![FileMeta {
                name: "secret-v2.txt".into(),
                size: in_bytes_srv.len() as u64,
                sha256: in_sha_srv.clone(),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: Some(hex_lower(&*in_key)),
        };
        sess.send_inner(offer_ok.to_frame().unwrap()).await.unwrap();
        let (ty, dec) = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_ACCEPT || f.ty == TYPE_FILE_REJECT {
                break (f.ty, FileDecision::from_payload(&f.payload).unwrap());
            }
        };
        assert_eq!(ty, TYPE_FILE_ACCEPT);
        assert_eq!(dec.transfer_id, in_tid);

        let mut data_conn = TcpStream::connect(format!("127.0.0.1:{phone_file_port}"))
            .await
            .unwrap();
        let v2_tok = file_token_v2(&in_key, in_tid.as_bytes());
        assert_ne!(v2_tok, file_token(&hh, in_tid.as_bytes()));
        send_chunks_from(
            &mut data_conn,
            &v2_tok,
            &in_tid,
            in_bytes_srv.len() as u64,
            0,
            &in_bytes_srv,
        )
        .await
        .unwrap();
        drop(data_conn);

        let done = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_DONE {
                break FileDone::from_payload(&f.payload).unwrap();
            }
        };
        assert_eq!(done.transfer_id, in_tid);
        assert_eq!(done.sha256, in_sha_srv);

        // 4. Advertise our real file listener port via CapsUpdate and verify phone outbound FileOffer uses file_key v2.
        let caps_upd = tetherly_core::frame::CapsUpdate {
            caps: vec![
                "file".into(),
                FILE_KEY_CAP.into(),
                format!("fileport={srv_file_port}"),
            ],
            node_name: None,
        };
        sess.send_inner(caps_upd.to_frame().unwrap()).await.unwrap();
        let _ = server_ready_out_tx.send(());

        let out_offer = loop {
            let f = sess.recv_inner().await.unwrap();
            if f.ty == TYPE_FILE_OFFER {
                break FileOffer::from_payload(&f.payload).unwrap();
            }
        };
        let out_key = out_offer
            .decode_file_key()
            .unwrap()
            .expect("android client must embed 32-byte file_key for filekey=1 peer");
        let out_tok = file_token_v2(&out_key, out_offer.transfer_id.as_bytes());
        assert_ne!(out_tok, file_token(&hh, out_offer.transfer_id.as_bytes()));

        let accept = FileDecision {
            transfer_id: out_offer.transfer_id.clone(),
            resume_from: None,
            reverse_pull: false,
        };
        sess.send_inner(accept.accept_frame().unwrap())
            .await
            .unwrap();

        let (mut out_conn, _) = tokio::time::timeout(SUBCHANNEL_WAIT, file_srv.accept())
            .await
            .expect("outbound file push timed out")
            .unwrap();
        let (hdr_tid, hdr_total, hdr_start) =
            read_header_with_timeout(&mut out_conn, FILE_HEADER_TIMEOUT)
                .await
                .unwrap();
        assert_eq!(hdr_tid, out_offer.transfer_id);
        assert_eq!(hdr_total, out_bytes_srv.len() as u64);
        assert_eq!(hdr_start, 0);
        let mut received = Vec::new();
        recv_chunks_to_sink(
            &mut out_conn,
            &mut received,
            &out_tok,
            &hdr_tid,
            hdr_total,
            0,
            tetherly_core::FILE_MAX,
            tetherly_core::IncrementalSha256::new(),
            |_, _| Ok(()),
        )
        .await
        .unwrap();
        assert_eq!(received, out_bytes_srv);
        let out_done = FileDone {
            transfer_id: hdr_tid,
            sha256: hex_sha256(&received),
        };
        sess.send_inner(out_done.to_frame().unwrap()).await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(10), done_rx).await;
    });

    let dir = std::env::temp_dir().join(format!(
        "tetherly-android-filekey-e2e-{}-{port}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out_file_path = dir.join("send-v2.txt");
    std::fs::write(&out_file_path, &out_bytes).unwrap();

    let pair_permit = acquire_pair_permit().await;
    let client = AndroidClient::load_or_create(dir.clone(), "android-filekey-test").unwrap();
    let handle = client.start(
        format!("127.0.0.1:{port}").parse().unwrap(),
        Some(pin()),
        false,
    );

    wait_connected(&handle, "filekey_v2").await;
    drop(pair_permit);

    tokio::time::timeout(SUBCHANNEL_WAIT, server_ready_out_rx)
        .await
        .expect("inbound v2 transfer timed out")
        .unwrap();
    assert_eq!(
        std::fs::read(dir.join("inbox").join("secret-v2.txt")).unwrap(),
        in_bytes
    );

    // Give the client loop a brief moment to apply the updated fileport CapsUpdate.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let out_tid = handle
        .send_file(&out_file_path, Some("send-v2.txt"))
        .expect("send_file should queue");
    let deadline = Instant::now() + SUBCHANNEL_WAIT;
    loop {
        let json = handle.file_transfers_json();
        let items: Vec<serde_json::Value> = serde_json::from_str(&json).unwrap_or_default();
        if items
            .iter()
            .any(|t| t["transfer_id"] == out_tid && t["state"] == "completed")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "outbound v2 transfer did not complete: {json}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let _ = done_tx.send(());
    handle.stop();
    tokio::time::timeout(SUBCHANNEL_WAIT, server)
        .await
        .expect("filekey_v2 server timed out")
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
