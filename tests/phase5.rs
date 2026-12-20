// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Phase 5 remote-screen port 45720. Resume-only Noise, binary TMV1,
//! explicit local consent. Frames only flow after both `allow()` (host) and
//! `Start` (visitor). Real OS capture / encode / present stay Manual-required.
//! RustDesk is not linked (AGPL-3.0).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tetherly_core::{MemoryScreenSource, ScreenState};
use tetherly_net::session::{dial_session, SessionConfig, HANDSHAKE_TIMEOUT};
use tetherly_net::NetError;
use tetherly_node::{Node, NodeConfig, OverlayConfig};
use tokio::net::TcpStream;

struct DirGuard(PathBuf);

impl Drop for DirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> (PathBuf, DirGuard) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "tetherly-p5-{tag}-{}-{}-{n}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    (dir.clone(), DirGuard(dir))
}

fn cfg(
    dir: PathBuf,
    name: &str,
    screen_source: Option<Arc<dyn tetherly_core::ScreenSource>>,
) -> NodeConfig {
    NodeConfig {
        data_dir: dir,
        name: name.into(),
        platform: "windows".into(),
        control_port: 0,
        file_port: 0,
        input_port: 0,
        screen_port: 0,
        advertise: false,
        memory_clip: true,
        memory_notifier: true,
        loopback_only: true,
        reconnect: false,
        ui_port: 0,
        overlay: OverlayConfig {
            enabled: false,
            ..OverlayConfig::default()
        },
        ancs: None,
        ancs_peripheral: "test-iphone".into(),
        screen_source,
        screen_codec: None,
        screen_codec_h264: false,
        screen_bitrate_kbps: 4000,
        screen_bitrate_auto: true,
        screen_fps: 30,
        screen_fps_auto: true,
        screen_scale_pct: 100,
        screen_scale_auto: true,
        screen_profile: tetherly_core::ScreenContentProfile::Auto,
        screen_profile_auto: true,
        screen_qp_min: tetherly_core::SCREEN_QP_MIN_DEFAULT,
        screen_qp_max: tetherly_core::SCREEN_QP_MAX_DEFAULT,
        screen_matrix_mode: tetherly_core::ScreenMatrixMode::Auto,
        screen_playout_mode: tetherly_core::ScreenPlayoutMode::Adaptive,
        screen_cursor_mode: tetherly_core::ScreenCursorMode::Decoupled,
        screen_squelch_mode: tetherly_core::ScreenSquelchMode::Auto,
        screen_fec_mode: tetherly_core::ScreenFecMode::Auto,
        screen_pacer_mode: tetherly_core::ScreenPacerMode::Auto,
        screen_trendline_mode: tetherly_core::ScreenTrendlineMode::Auto,
        screen_harq_mode: tetherly_core::ScreenHarqMode::Auto,
        screen_twcc_mode: tetherly_core::ScreenTwccMode::Auto,
        screen_probe_mode: tetherly_core::ScreenProbeMode::Auto,
        screen_sync_mode: tetherly_core::ScreenAudioSyncMode::Auto,
        screen_latency_mode: tetherly_core::ScreenProfilerMode::Auto,
        screen_tuning_mode: tetherly_core::ScreenTunerMode::Standard,
        screen_display_id: 0,
        screen_sink: None,
        input_sink: None,
        relay: tetherly_node::store::RelayConfig::default(),
    }
}

async fn wait_live(node: &Node, timeout: Duration) {
    let start = std::time::Instant::now();
    while node.live_peers().is_empty() {
        if start.elapsed() > timeout {
            panic!("peer did not come up");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_screen_port(node: &Node, peer: &tetherly_core::DeviceId, timeout: Duration) {
    let start = std::time::Instant::now();
    loop {
        if node
            .live_peers()
            .iter()
            .any(|p| &p.device_id == peer && p.screen_port.is_some())
        {
            return;
        }
        if start.elapsed() > timeout {
            panic!("screenport= never advertised");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Wait until the *host* has consumed the visitor's `Start` and reports
/// `streaming`.
///
fn mem_source() -> Arc<dyn tetherly_core::ScreenSource> {
    Arc::new(MemoryScreenSource::new(16, 16).expect("16x16 screen"))
}

/// Pair two nodes on 45717. The host (first) injects a MemoryScreenSource and
/// is the machine being viewed.
async fn pair_view() -> (Node, Node, DirGuard, DirGuard) {
    let (da, ga) = temp_dir("host");
    let (db, gb) = temp_dir("visitor");
    let host = Node::start(cfg(da, "host", Some(mem_source()))).unwrap();
    let visitor = Node::start(cfg(db, "visitor", None)).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();
    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &host,
        visitor.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;
    (host, visitor, ga, gb)
}

// --------------------------------------------------------------------------
// M5.4 — unpaired 45720 refuses pairing (ScreenRequiresTrust)
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn unpaired_45720_refuses_pairing() {
    let (dir, _g) = temp_dir("unpaired");
    let host = Node::start(cfg(dir, "host", None)).unwrap();
    host.spawn_listeners().await.unwrap();
    let stream = TcpStream::connect(host.screen_addr()).await.unwrap();
    let addr = stream.peer_addr().unwrap();
    let stranger = tetherly_crypto::Identity::generate().unwrap();
    let cfg = SessionConfig {
        identity: stranger,
        name: "stranger".into(),
        platform: "windows".into(),
        trust: Arc::new(std::sync::Mutex::new(Default::default())),
        lockout: Arc::new(std::sync::Mutex::new(Default::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(Default::default())),
        pin: Some(tetherly_core::pin::parse_pin("25170394").unwrap()),
        pin_created_ms: 1,
        clock: Arc::new(tetherly_core::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: true,
        is_relayed: false,
        caps: None,
    };
    let err = match dial_session(stream, addr, &cfg).await {
        Err(e) => e,
        Ok(_) => panic!("unpaired screen dial must fail"),
    };
    assert!(
        matches!(err, NetError::ScreenRequiresTrust),
        "unpaired 45720 must refuse pairing, got {err}"
    );
    // The listener bound an ephemeral port (config asked for 0); a zero here
    // would mean it never came up. `screen_addr` dials this same port.
    assert_ne!(host.screen_port(), 0, "screen listener did not bind");
    let _ = SocketAddr::from(([127, 0, 0, 1], host.screen_port()));
}

// --------------------------------------------------------------------------
// M5.2 — Start before allow is refused. No frames flow until consented.
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_2_start_refused_until_allow() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(host.screen_state(), ScreenState::Requested);

    // Start without allow is counted as refused.
    let _ = visitor.screen_start().await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(host.screen_state(), ScreenState::Requested);
    assert_eq!(host.screen_stats().refused, 1);

    // Push does nothing while not streaming.
    assert!(!host.screen_send_frame().await.unwrap());

    host.shutdown();
    visitor.shutdown();
}

// --------------------------------------------------------------------------
// M5.1 — Consent-and-start flow: frames arrive monotonic, no jumps.
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_1_consent_then_start_flows_frames_monotonic() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Host consents locally.
    host.screen_allow();
    assert_eq!(host.screen_state(), ScreenState::Allowed);

    // Visitor sends Start.
    visitor.screen_start().await.unwrap();

    // Wait for host to enter Streaming.
    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Push 5 frames.
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(35)).await;
        let sent = host.screen_send_frame().await.unwrap();
        assert!(sent, "frame should queue while streaming");
    }

    // Wait for frames to land on the visitor.
    let start = std::time::Instant::now();
    loop {
        let sink = visitor.screen_sink_snapshot();
        if sink.count() >= 5 {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("frames did not arrive, count={}", sink.count());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sink = visitor.screen_sink_snapshot();
    let presented: Vec<u64> = sink.presented();
    assert_eq!(presented.len(), 5);
    assert_eq!(
        presented,
        vec![1, 2, 3, 4, 5],
        "seqs must be strictly monotonic 1..=5"
    );

    assert_eq!(host.screen_stats().sent, 5);
    assert_eq!(host.screen_stats().refused, 0);

    host.shutdown();
    visitor.shutdown();
}

// --------------------------------------------------------------------------
// M5.1-h264 — negotiated H.264 frames cross the wire and decode (ADR-079)
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_1_h264_stream_roundtrips_through_the_wire() {
    // The host's source is the memory screen behind a codec that prefers
    // H.264 with peer support pre-armed; the runtime caps-merge hook keeps it
    // armed because both peers advertise screencodecs=zstd,h264.
    let src: Arc<dyn tetherly_core::ScreenSource> = Arc::new(tetherly_node::EncodedSource::new(
        MemoryScreenSource::new(16, 16).expect("16x16 screen"),
        Arc::new(tetherly_node::NegotiatedCodec::new(true, 1_000_000, true)),
    ));
    let (da, ga) = temp_dir("host-h264");
    let (db, gb) = temp_dir("visitor-h264");
    let host = Node::start(cfg(da, "host", Some(src))).unwrap();
    let visitor = Node::start(cfg(db, "visitor", None)).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();
    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &host,
        visitor.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;

    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    host.screen_allow();
    visitor.screen_start().await.unwrap();
    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming (h264)");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(35)).await;
        assert!(host.screen_send_frame().await.unwrap());
    }
    let start = std::time::Instant::now();
    loop {
        if visitor.screen_sink_snapshot().count() >= 5 {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "h264 frames did not arrive, count={}",
                visitor.screen_sink_snapshot().count()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sink = visitor.screen_sink_snapshot();
    assert_eq!(sink.presented(), vec![1, 2, 3, 4, 5]);
    // The visitor presents *decoded* frames: a decoded 16x16 BGRA body means
    // the tag-3 dispatch went through the real H.264 decoder, not zstd.
    let last = sink.last().expect("presented frame");
    assert!(!last.compressed());
    assert_eq!(last.bytes.len(), 16 * 16 * 4);

    host.shutdown();
    visitor.shutdown();
    drop(ga);
    drop(gb);
}

// --------------------------------------------------------------------------
// §218-d — the pump's heavy encode stages (damage scan, motion/tile/patch
// encode, FEC framing) must run on the blocking pool, never on a tokio
// runtime worker: inline encode under load is what starves the input chain
// (macOS mouse/keyboard lag under high CPU, §218).
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_1_encode_stages_run_off_the_runtime_workers() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    host.screen_allow();
    visitor.screen_start().await.unwrap();
    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming (encode-pool probe)");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Drive the pump through the full encode path (damage + delta + FEC).
    // Production calls screen_send_frame from a spawned pump task (cmd_core
    // §218 comment), so reproduce that topology: run the pump on a spawned
    // task — it lands on a tokio runtime worker, exactly the thread class
    // the encode work must stay off of.
    let pump_host = host.clone_handle();
    let pump = tokio::spawn(async move {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(35)).await;
            let _ = pump_host.screen_send_frame().await;
        }
    });
    pump.await.unwrap();
    // Let the async send path (FEC probe site) settle.
    tokio::time::sleep(Duration::from_millis(80)).await;

    let (blocking_thread, inline_thread) = host.screen_encode_thread_report();
    assert!(
        !blocking_thread.is_empty(),
        "encode path never executed; probe wiring broken"
    );
    // tokio names worker and blocking-pool threads identically, so the pool
    // identity comes from the probe sites themselves: each site records only
    // from inside a `spawn_blocking` closure, and the inline slot records a
    // site executing outside one (must never happen).
    assert!(
        inline_thread.is_empty(),
        "encode stage ran inline on thread {inline_thread:?} — it must run inside the pump's blocking closures (§218)"
    );
    assert!(
        blocking_thread.starts_with("pump:") || blocking_thread.starts_with("fec:"),
        "encode probe recorded an unexpected site {blocking_thread:?}"
    );

    host.shutdown();
    visitor.shutdown();
}

// --------------------------------------------------------------------------
// M5.3 — Peer disconnection resets state and seq.
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_3_peer_gone_resets_to_idle() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    host.screen_allow();
    visitor.screen_start().await.unwrap();

    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    host.screen_send_frame().await.unwrap();

    // Shutdown the visitor — host must go back to Idle.
    visitor.shutdown();
    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Idle {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host did not go idle, state={:?}", host.screen_state());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // After returning to Idle, a later frame push is dropped.
    assert!(!host.screen_send_frame().await.unwrap());

    host.shutdown();
}

// --------------------------------------------------------------------------
// Grab-failure recovery: one failed grab must never poison the next tick.
// The pump keeps calling `screen_send_frame`, so source-level self-healing
// (AdbSource respawn, DXGI retry) can actually engage.
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn grab_failure_does_not_poison_the_next_frame() {
    let (da, _ga) = temp_dir("host-fail");
    let (db, _gb) = temp_dir("visitor-fail");
    let src = Arc::new(MemoryScreenSource::new(16, 16).unwrap());
    let host = Node::start(cfg(da, "host", Some(src.clone()))).unwrap();
    let visitor = Node::start(cfg(db, "visitor", None)).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();
    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &host,
        visitor.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;
    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    host.screen_allow();
    visitor.screen_start().await.unwrap();
    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // One grab fails (the device-blip analog).
    src.fail_on_grab(1);
    assert!(
        host.screen_send_frame().await.is_err(),
        "the failed grab surfaces as an error"
    );

    // The very next tick recovers and the frame reaches the visitor.
    assert!(
        host.screen_send_frame().await.unwrap(),
        "recovered grab queues a frame"
    );
    let start = std::time::Instant::now();
    loop {
        let sink = visitor.screen_sink_snapshot();
        if sink.count() >= 1 {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("recovered frame did not arrive");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    host.shutdown();
    visitor.shutdown();
}

// --------------------------------------------------------------------------
// v1.34 / ADR-027 — Screen & input loopback API, revoke, and peer targeting.
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// v1.54 / ADR-047 — Screen & input lifecycle governance, typed reports, active
// peer tracking, and event bus integration.
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// M5.1-ack-rtt — Bi-directional frame acknowledgment, RTT telemetry,
// and congestion control backpressure (v1.93 / ADR-080)
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_1_bidirectional_frame_ack_rtt_and_congestion_backpressure() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    visitor.open_screen(&host_id).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Host consents locally
    host.screen_allow();
    assert_eq!(host.screen_state(), ScreenState::Allowed);

    // Visitor starts streaming
    visitor.screen_start().await.unwrap();

    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Push 3 frames
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(35)).await;
        let sent = host.screen_send_frame().await.unwrap();
        assert!(sent, "frame should queue while streaming");
    }

    // Wait for frames to be presented by the visitor and Acknowledged back to the host
    let start = std::time::Instant::now();
    loop {
        let h_stats = host.screen_stats();
        if h_stats.acked >= 3 {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "host did not receive acks in time: acked={}, sent={}, in_flight={}",
                h_stats.acked, h_stats.sent, h_stats.in_flight
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let h_stats = host.screen_stats();
    assert_eq!(h_stats.sent, 3);
    assert!(h_stats.acked >= 3, "expected at least 3 acked frames");
    assert_eq!(h_stats.last_acked_seq, 3);
    assert_eq!(
        h_stats.in_flight, 0,
        "in_flight should drain to 0 after all acks"
    );
    assert!(
        h_stats.rtt_latest_us.is_some(),
        "rtt_latest_us must be recorded"
    );
    assert!(
        !host.is_screen_congested(),
        "channel should not be congested"
    );

    // Telemetry DTO validation via screen_status_report
    let rep = host.screen_status_report().await;
    assert!(rep.ok);
    assert_eq!(rep.state, "streaming");
    assert_eq!(rep.sent, 3);
    assert_eq!(rep.acked, 3);
    assert_eq!(rep.in_flight, 0);
    assert!(rep.rtt_latest_us.is_some());
    assert!(!rep.is_congested);

    host.shutdown();
    visitor.shutdown();
}

// --------------------------------------------------------------------------
// M5.5 — On-demand keyframe (IDR) request & recovery across the wire (ADR-081)
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn m5_5_keyframe_request_triggers_idr_recovery() {
    let src: Arc<dyn tetherly_core::ScreenSource> = Arc::new(tetherly_node::EncodedSource::new(
        MemoryScreenSource::new(16, 16).expect("16x16 screen"),
        Arc::new(tetherly_node::NegotiatedCodec::new(true, 1_000_000, true)),
    ));
    let (da, ga) = temp_dir("host-h264-keyframe");
    let (db, gb) = temp_dir("visitor-h264-keyframe");
    let host = Node::start(cfg(da, "host", Some(src))).unwrap();
    let visitor = Node::start(cfg(db, "visitor", None)).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();
    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &host,
        visitor.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;

    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    host.screen_allow();
    visitor.screen_start().await.unwrap();
    let start = std::time::Instant::now();
    loop {
        if host.screen_state() == ScreenState::Streaming {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host never started streaming (h264)");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Host sends 2 frames (seq 1, seq 2)
    assert!(host.screen_send_frame().await.unwrap());
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert!(host.screen_send_frame().await.unwrap());

    // Wait for visitor to receive and present 2 frames
    let start = std::time::Instant::now();
    loop {
        if visitor.screen_sink_snapshot().count() >= 2 {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "h264 frames did not arrive, count={}",
                visitor.screen_sink_snapshot().count()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(host.screen_stats().keyframes_requested, 0);

    // Visitor issues on-demand keyframe request
    visitor.screen_keyframe_request().await.unwrap();

    // Verify host receives the KeyframeRequest control message
    let start = std::time::Instant::now();
    loop {
        if host.screen_stats().keyframes_requested >= 1 {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "host did not receive keyframe request, count={}",
                host.screen_stats().keyframes_requested
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Host sends frame 3, which must encode as an IDR frame due to force_idr latch
    tokio::time::sleep(Duration::from_millis(35)).await;
    assert!(host.screen_send_frame().await.unwrap());

    // Wait for visitor to receive frame 3
    let start = std::time::Instant::now();
    loop {
        if visitor.screen_sink_snapshot().count() >= 3 {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "frame 3 did not arrive, count={}",
                visitor.screen_sink_snapshot().count()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let sink = visitor.screen_sink_snapshot();
    assert_eq!(sink.presented(), vec![1, 2, 3]);

    // Verify status report reports keyframes_requested
    let rep = host.screen_status_report().await;
    assert!(rep.keyframes_requested >= 1);

    host.shutdown();
    visitor.shutdown();
    drop(ga);
    drop(gb);
}

// --------------------------------------------------------------------------
// M5.6 — Dynamic AIMD rate adaptation and runtime bitrate control (v1.96 / ADR-082)
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// M5.7 — Dynamic FPS & Adaptive Frame Pacing Controller (v1.97 / ADR-083)
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// v1.99 / ADR-085 — Screen dynamic content profiles & QP quality controller.
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// v2.00 / ADR-086 — Screen streaming 4D autonomous adaptation matrix coordinator.
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// M5.11-playout-dejitter — Receiver Playout Jitter Buffer & Dejittering
// Controller (v2.01 / ADR-087)
// --------------------------------------------------------------------------

// ADR-100 Screen Streaming Bottleneck-Driven Autonomous Tuning Closed Loop

// ADR-101 Screen Streaming Session Recording Container & Replay Pipeline

// --------------------------------------------------------------------------
// M5.47 — Screen Streaming Dynamic Tile Saliency, Semantic Importance Tiering
// & Per-Tile Priority Protection Pipeline (ADR-123 / v2.37)
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// M5.48 — Screen Streaming Dynamic Spatial Tile Multi-Resolution Level-of-Detail
// Downsampling & Progressive Bilinear Reconstruction Pipeline (ADR-124 / v2.38)
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// M5.49: Screen Streaming Dynamic Tile Batching, MTU Chunking & Coalesced
// Pacing Pipeline with Dual CLI Isomorphism (ADR-125 / v2.39)
// --------------------------------------------------------------------------

// --------------------------------------------------------------------------
// M5.50: Screen Streaming Dynamic Tile Local Motion Vector Estimation &
// Inter-Tile Displacement Compensation Pipeline with Dual CLI Isomorphism (ADR-126 / v2.40)
// --------------------------------------------------------------------------
// ADR-138 remote desktop session pipeline (m6_1 ~ m6_6)
// --------------------------------------------------------------------------

/// Poll until the viewer reports Controlling: the host answered the session
/// request, the viewer sent its Session Enter through 45719. Shares the
/// wait-shape of `wait_host_streaming` — poll the state you assert about,
/// never sleep a guessed interval.
async fn wait_session_controlling(viewer: &Node, timeout: Duration) {
    let start = std::time::Instant::now();
    loop {
        let rep = viewer.remote_session_report();
        if rep.message == "controlling" {
            return;
        }
        if start.elapsed() > timeout {
            panic!(
                "session never reached controlling: {:?} / {:?}",
                rep.message, rep.session_id
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_session_gone(node: &Node, timeout: Duration) {
    let start = std::time::Instant::now();
    while node.remote_session_active() {
        if start.elapsed() > timeout {
            panic!("remote session slot never cleared");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_screen_state(node: &Node, expected: ScreenState, timeout: Duration, context: &str) {
    let start = std::time::Instant::now();
    loop {
        let state = node.screen_state();
        if state == expected {
            return;
        }
        if start.elapsed() > timeout {
            panic!("{context}, got {state:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// m6_1 — request → accept → host MemorySink receives the Session Enter+Move
/// sequence. The host auto-allows screen consent (ADR-138 §2.4), registers as
/// SessionTarget, and the viewer's resp-driven Enter parks the host sink
/// cursor at screen center with seat=Remote.
#[tokio::test(flavor = "multi_thread")]
async fn m6_1_remote_session_request_accept_enter_pipeline() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    let rep = viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start");
    assert!(rep.ok, "start report must be ok");
    assert_eq!(rep.message, "remote session controlling");
    let session_id = rep.session_id.clone().expect("session id in report");
    assert_eq!(rep.peer_id.as_deref(), Some(host_id.to_string().as_str()));
    assert!(rep.screen_width.unwrap_or(0) > 0);
    assert!(rep.screen_height.unwrap_or(0) > 0);

    // Host: SessionTarget registered, screen consent auto-opened.
    assert!(host.remote_session_active());
    let target = host.remote_session_status().expect("host session state");
    assert_eq!(target.session_id, session_id);
    assert_eq!(target.role, tetherly_core::InputTunnelRole::SessionTarget);
    let start = std::time::Instant::now();
    loop {
        // Allowed is consent; Streaming is consent + viewer Start landed.
        if matches!(
            host.screen_state(),
            ScreenState::Allowed | ScreenState::Streaming
        ) {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "host screen consent was not auto-allowed, state={:?}",
                host.screen_state()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Host MemorySink: the session Enter+Move(center) sequence landed through
    // 45719 — focused, parked at center, seat Remote. Note: the MemorySink
    // observer never records Enter (the engine consumes it internally: focus
    // + release_all_inputs), so the observable trace is the center Move.
    let start = std::time::Instant::now();
    loop {
        let sink = host.input_sink_snapshot();
        let centered = sink.applied.iter().any(|k| match k {
            tetherly_core::InputKind::Move { x, y } => {
                *x == tetherly_core::SCREEN_UNITS / 2 && *y == tetherly_core::SCREEN_UNITS / 2
            }
            _ => false,
        });
        if centered {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "host sink never received the session center Move (tail: {:?})",
                sink.applied.iter().rev().take(8).collect::<Vec<_>>()
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sink = host.input_sink_snapshot();
    let last_move = sink
        .applied
        .iter()
        .rev()
        .find_map(|k| match k {
            tetherly_core::InputKind::Move { x, y } => Some((*x, *y)),
            _ => None,
        })
        .expect("move after enter");
    assert_eq!(
        last_move,
        (
            tetherly_core::SCREEN_UNITS / 2,
            tetherly_core::SCREEN_UNITS / 2
        ),
        "session Enter parks the cursor at screen center"
    );
    assert_eq!(
        host.input_seat(),
        Some(tetherly_core::CursorSeat::Remote),
        "session Enter focuses the host client (input_seat, not the local engine)"
    );

    // Graceful stop: close frame flows, both slots clear, host seat back to
    // Local with a Leave-driven release.
    viewer
        .remote_session_stop("m6_1 end")
        .await
        .expect("session stop");
    wait_session_gone(&viewer, Duration::from_secs(3)).await;
    wait_session_gone(&host, Duration::from_secs(3)).await;
    // The session slot is cleared by the control path while the seat is
    // restored by the host input pump when it applies the Leave; the two run
    // on separate tasks, so wait (bounded) for the seat instead of racing it.
    let seat_start = std::time::Instant::now();
    while host.input_seat() != Some(tetherly_core::CursorSeat::Local)
        && seat_start.elapsed() < Duration::from_secs(3)
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        host.input_seat(),
        Some(tetherly_core::CursorSeat::Local),
        "session stop restores the host seat to local"
    );

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_2 — policy reject: `allow_inbound_control=false` on the host answers
/// `PolicyDisabled`, no session state is created on either side.
#[tokio::test(flavor = "multi_thread")]
async fn m6_2_remote_session_policy_reject() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    let mut policy = host.input_policy();
    policy.allow_inbound_control = false;
    host.set_input_policy(policy).unwrap();

    let err = viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect_err("policy-disabled host must reject");
    assert!(
        err.to_string().contains("rejected or closed by peer"),
        "unexpected error: {err}"
    );

    // Neither side leaks state; the reject reason reached the wire correctly.
    wait_session_gone(&viewer, Duration::from_secs(2)).await;
    wait_session_gone(&host, Duration::from_secs(2)).await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_3 — Session roaming-guard: while a session drives the host
/// (SessionTarget), local `drive_input` edge pushes are suppressed entirely —
/// the deliberate edge-push takeover must not fire, and the watcher-style
/// `active_tunnel_role()`/`remote_session_active()` predicates the watcher
/// consults report the session so auto-attach is skipped.
#[tokio::test(flavor = "multi_thread")]
async fn m6_3_remote_session_roaming_guard_skips_takeover() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start");
    wait_session_controlling(&viewer, Duration::from_secs(5)).await;

    // Deliberate edge push on the host while being session-controlled: the
    // guard must swallow it (no edge, no takeover, seat unchanged).
    let edge = host.drive_input(0, 10, 100, 50).unwrap();
    assert_eq!(
        edge, None,
        "edge-push takeover must be suppressed during a session"
    );
    assert_eq!(
        host.input_seat(),
        Some(tetherly_core::CursorSeat::Remote),
        "session keeps the host seat remote"
    );
    assert!(host.remote_session_active());
    // The watcher consults exactly these predicates; the session's receiving
    // role lives in the remote_session slot (active_input_tunnel stays None).
    assert_eq!(
        host.remote_session_status().map(|s| s.role),
        Some(tetherly_core::InputTunnelRole::SessionTarget)
    );
    assert!(host
        .remote_session_status()
        .map(|s| s.role.is_receiving())
        .unwrap_or(false));

    viewer.remote_session_stop("m6_3 end").await.expect("stop");
    wait_session_gone(&host, Duration::from_secs(3)).await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_4 — idle timeout: with `idle_timeout_secs` at the floor, a session the
/// heartbeat no longer touches is force-closed by `remote_session_idle_check`,
/// the host's held keys are flushed (MemorySink keys_down emptied via the
/// Leave-driven release) and the slot clears.
#[tokio::test(flavor = "multi_thread")]
async fn m6_4_remote_session_idle_timeout_flushes_inputs() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start");
    wait_session_controlling(&viewer, Duration::from_secs(5)).await;

    // Hold a key so the flush assertion has something to observe.
    host.drive_input_key(0x1E, true).unwrap();

    // Floor the idle budget after the key is held; the heartbeat keeps the
    // tunnel table alive but the session sweep uses its own clock.
    let mut policy = host.input_policy();
    policy.idle_timeout_secs = 1;
    host.set_input_policy(policy).unwrap();

    // Simulate silence: pause the controller's session heartbeats — they are
    // what refreshes the host slot now, so real silence means no heartbeat
    // traffic at all. (The policy floor clamps to 10s, hence the 15s budget
    // below.) Then run the same sweep the watcher tick runs every second.
    viewer.set_session_heartbeat_paused(true);
    let started = std::time::Instant::now();
    loop {
        let closed = host.remote_session_idle_check();
        if closed {
            break;
        }
        if started.elapsed() > Duration::from_secs(15) {
            let host_rep = host.remote_session_report();
            panic!(
                "idle sweep never force-closed the session; host_session={:?} viewer_session={:?}",
                host_rep.session_id,
                viewer.remote_session_report().session_id
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_session_gone(&host, Duration::from_secs(3)).await;
    wait_session_gone(&viewer, Duration::from_secs(3)).await;

    // Held key flushed: the Leave-driven release emptied keys_down.
    let start = std::time::Instant::now();
    loop {
        let sink = host.input_sink_snapshot();
        if sink.keys_down.is_empty() {
            break;
        }
        if start.elapsed() > Duration::from_secs(3) {
            panic!(
                "keys_down not flushed after idle close: {:?}",
                sink.keys_down
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(host.input_engine_seat(), tetherly_core::CursorSeat::Local);

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_5 — a session whose screen flow is refused rolls the viewer back to
/// Idle, clears both slots, and the host learns via Close rather than idling
/// Busy. Forced deterministically: consent is revoked on the host *between*
/// its session accept (auto-allow) and the viewer's screen Start, so the
/// host's Start-refusal `Stop` reply reaches the viewer and `screen_start`
/// errors — the viewer tears down (slot cleared + Close sent) and the host's
/// session slot is freed by the received Close. The controller may already
/// have sent Enter before the screen Start fails, so wait for input-pump
/// cleanup to restore the host seat after the session slot has cleared.
#[tokio::test(flavor = "multi_thread")]
async fn m6_5_remote_session_screen_failure_returns_to_idle() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    // Revoke consent while the request is in flight: the accept handler's
    // auto-allow wins the race, then this revoke closes it before the
    // viewer's screen Start arrives.
    let revoke_host = host.clone_handle();
    tokio::spawn(async move {
        let start = std::time::Instant::now();
        loop {
            if matches!(
                revoke_host.screen_state(),
                ScreenState::Allowed | ScreenState::Streaming
            ) {
                revoke_host.screen_revoke();
                return;
            }
            if start.elapsed() > Duration::from_secs(5) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let err = viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect_err("refused screen flow must fail the session start");
    assert!(
        err.to_string().contains("refused") || err.to_string().contains("screen"),
        "unexpected failure mode: {err}"
    );

    wait_session_gone(&viewer, Duration::from_secs(3)).await;
    wait_session_gone(&host, Duration::from_secs(3)).await;
    let seat_deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let seat = host.input_seat();
        if seat == Some(tetherly_core::CursorSeat::Local) {
            break;
        }
        assert!(
            std::time::Instant::now() < seat_deadline,
            "host input seat did not return to local after session close: {seat:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_7 — session-scoped screen consent (root fix #9): the host's accept-path
/// auto-allow is revoked when the session ends, so the peer cannot re-dial
/// 45720 without a fresh grant; an operator allow that predates the session
/// survives the teardown. Verified via `screen_state()` on the host.
#[tokio::test(flavor = "multi_thread")]
async fn m6_7_remote_session_teardown_revokes_auto_allowed_screen() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    // Full session lifecycle: request → accept (auto-allow) → controlling.
    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start must succeed");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;
    assert!(
        matches!(
            host.screen_state(),
            ScreenState::Allowed | ScreenState::Streaming
        ),
        "host screen must be allowed while the session is active, got {:?}",
        host.screen_state()
    );

    // Controller-initiated stop → host receives Close → auto-allow revoked.
    viewer
        .remote_session_stop("m6_7")
        .await
        .expect("session stop must succeed");
    wait_session_gone(&host, Duration::from_secs(3)).await;
    wait_screen_state(
        &host,
        ScreenState::Requested,
        Duration::from_secs(3),
        "session-scoped screen consent must be revoked after the session — \
         the peer must not stream again without a fresh operator grant. \
         Revocation lands in `Requested` (not the channel-death `Idle`): the \
         45720 channel survives the session and is reused by the next one, \
         and an Idle engine would refuse every later Start while the \
         still-attached receiver would black-screen on a reset next_seq",
    )
    .await;

    // Operator-granted consent survives a session teardown. The first session's
    // 45720 channel survives Close and sits at Requested — grant consent on the
    // live channel (without re-dialing open_screen and racing conn #1's async EOF
    // against conn #2's connect), then run a second session and verify Allowed
    // survives teardown.
    assert_eq!(
        host.screen_state(),
        ScreenState::Requested,
        "45720 channel from first session must remain connected in Requested"
    );
    host.screen_allow();
    assert!(
        matches!(host.screen_state(), ScreenState::Allowed),
        "operator allow on a connected peer must grant consent, got {:?}",
        host.screen_state()
    );
    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("second session start must succeed");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;
    viewer
        .remote_session_stop("m6_7b")
        .await
        .expect("second session stop must succeed");
    wait_session_gone(&host, Duration::from_secs(3)).await;
    // ControlMsg::Stop travels over the 45720 screen channel asynchronously
    // after RemoteSessionClose clears 45717, so Streaming -> Allowed can lag
    // briefly behind wait_session_gone on loaded runners.
    wait_screen_state(
        &host,
        ScreenState::Allowed,
        Duration::from_secs(3),
        "operator consent must survive session teardown",
    )
    .await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_8 — the cross-session 45720 channel-reuse path must survive REAL frame
/// flow (the m6 series previously only exercised the control plane). Session
/// 1 streams frames, ends, consent is revoked, and session 2 REUSES the
/// still-open channel (no re-dial). Two regression classes live here:
/// 1. session 2 must start at all — revocation must land in `Requested`
///    (re-allowable), not the channel-death `Idle` that refuses every Start;
/// 2. no seq cliff — revocation must keep the sender's `next_seq` monotonic
///    because the receiver instance is NOT recreated on reuse and would
///    silently drop every frame until seq caught up with `last_seq`.
#[tokio::test(flavor = "multi_thread")]
async fn m6_8_reused_channel_second_session_streams_frames() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    // ---- Session 1: full lifecycle with real frames on the wire. ----
    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session 1 start must succeed");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    // Stream a substantial run (24 frames): the seq-cliff failure mode drops
    // the WHOLE previous run (>= 24 stale drops) while slow-runner HARQ
    // duplicate delivery contributes only 2-4 counted drops — a full-order
    // of magnitude of assertion margin between the two.
    let start = std::time::Instant::now();
    loop {
        host.screen_send_frame()
            .await
            .expect("session 1 frame send");
        let rx = viewer.screen_rx_stats();
        if rx.received >= 24 {
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            panic!(
                "session 1 never streamed frames to the viewer; received={}",
                rx.received
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let session1_received = viewer.screen_rx_stats().received;
    assert!(
        session1_received >= 24,
        "precondition: session 1 must have advanced the receiver's sequence"
    );

    viewer
        .remote_session_stop("m6_8 s1")
        .await
        .expect("session 1 stop must succeed");
    wait_session_gone(&host, Duration::from_secs(3)).await;
    let state_wait = std::time::Instant::now();
    while host.screen_state() != ScreenState::Requested
        && state_wait.elapsed() < Duration::from_secs(3)
    {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        host.screen_state(),
        ScreenState::Requested,
        "revocation must leave the engine re-allowable (Requested), not Idle"
    );

    // ---- Session 2: the reuse path (screen_ctl + screen_peer still point
    // at the host) — must start without a fresh dial and keep streaming. ----
    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect(
            "session 2 start MUST succeed on the reused channel — an Idle \
             engine or a seq reset here is the regression this test pins",
        );
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    let start = std::time::Instant::now();
    loop {
        host.screen_send_frame()
            .await
            .expect("session 2 frame send");
        let rx = viewer.screen_rx_stats();
        if rx.received >= session1_received + 3 {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "session 2 frames not arriving after channel reuse; \
                 received={} (session 1 got {session1_received}), dropped={}",
                rx.received, rx.dropped
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let rx = viewer.screen_rx_stats();
    // Cliff signature, decided from the seq-decision trace: a DEEP drop is a
    // rejected seq far below the accepted high-water mark (the sender
    // restarted). Per-frame duplicate deliveries — the same seq applied once
    // then rejected once, (n,true),(n,false) — are legitimate FEC/HARQ
    // retransmits of an already-applied frame under load and must NOT fail
    // the test. A real reset produces a descending run of deep drops covering
    // the whole previous run.
    let trace = viewer.screen_seq_trace();
    let mut high_water = 0u64;
    let mut deep_drops = 0usize;
    for (seq, accepted) in &trace {
        if *accepted {
            high_water = (*seq).max(high_water);
        } else if *seq + 8 < high_water {
            deep_drops += 1;
        }
    }
    assert!(
        deep_drops < session1_received as usize / 2,
        "reused-channel session hit a stale-seq cliff — a reset next_seq \
         drops deep below the accepted high-water mark for the whole \
         previous run (deep_drops={deep_drops}, session1={session1_received}). \
         Stats: received={}, dropped={}. seq-trace tail: {:?}",
        rx.received,
        rx.dropped,
        trace.iter().rev().take(48).rev().collect::<Vec<_>>()
    );

    viewer
        .remote_session_stop("m6_8 s2")
        .await
        .expect("session 2 stop must succeed");
    wait_session_gone(&host, Duration::from_secs(3)).await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_9 — the controller's session heartbeat keeps the HOST's session slot
/// alive. Before the heartbeat→`remote_session.last_activity_ms` wiring, the
/// host-side timestamp was written only once at accept and the idle sweep
/// force-closed EVERY session after `idle_timeout_secs`, active or not.
#[tokio::test(flavor = "multi_thread")]
async fn m6_9_session_heartbeat_keeps_host_slot_alive() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    // The policy floor clamps `idle_timeout_secs` to 10s. Without the
    // heartbeat wiring the sweep closes the session at accept+10s; with it,
    // the 2s heartbeats keep the host slot fresh forever. Run past 12s —
    // past the floor — and demand both slots are still alive.
    let mut policy = host.input_policy();
    policy.idle_timeout_secs = 2;
    host.set_input_policy(policy).unwrap();

    tokio::time::sleep(Duration::from_secs(12)).await;
    let viewer_rep = viewer.remote_session_report();
    assert!(
        viewer_rep.session_id.is_some(),
        "controller session slot must survive while heartbeats flow"
    );
    let host_rep = host.remote_session_report();
    assert!(
        host_rep.session_id.is_some(),
        "host session slot must be kept alive by the controller's heartbeats — \
         a 300s-style force close during active use is the P1 regression"
    );
    // And the sweep itself must agree the session is not expired.
    assert!(
        !host.remote_session_idle_check(),
        "idle sweep must not fire while the controller's heartbeats keep \
         the host slot fresh"
    );

    viewer
        .remote_session_stop("m6_9")
        .await
        .expect("session stop");
    wait_session_gone(&host, Duration::from_secs(3)).await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_10 — the session CONTROLLER's physical mouse must reach the target.
/// The m6_3 target-suppression guard in `drive_input_delta` used to fire
/// unconditionally on `remote_session_active()`, which also dead-ended the
/// controller's seat-Remote delta forwarding: the session's keyboard
/// (drive_input_key, never guarded) worked while the mouse did not — the
/// "Windows mouse cannot control the Mac" production bug.
#[tokio::test(flavor = "multi_thread")]
async fn m6_10_session_controller_mouse_delta_reaches_target() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    // The controller's engine must be in the Remote seat once Controlling
    // (same precondition drive_input_key relies on for m6_6 keys).
    let sink_before = host.input_sink_snapshot().applied.len();

    // Drive a controller-side mouse delta (position + displacement) while
    // the session is live. This is exactly what the macOS CGEventTap feeds
    // on real hardware.
    viewer
        .drive_input_delta(1000, 500, 12, 6, 1920, 1080)
        .expect("controller delta must not error under the session guard");

    let start = std::time::Instant::now();
    loop {
        let sink = host.input_sink_snapshot();
        let moved = sink
            .applied
            .iter()
            .skip(sink_before)
            .any(|k| matches!(k, tetherly_core::InputKind::Move { .. }));
        if moved {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!(
                "session controller's mouse delta never reached the target \
                 sink — the seat-Remote forward path is blocked again"
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    viewer
        .remote_session_stop("m6_10")
        .await
        .expect("session stop");
    wait_session_gone(&host, Duration::from_secs(3)).await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

/// m6_6 — keymap end-to-end: the host suggests `mac_to_windows`; the session
/// resp carries it; a Mac-source VK_LWIN from the viewer remaps to
/// VK_LCONTROL on the wire and the host MemorySink records VK_LCONTROL.
#[tokio::test(flavor = "multi_thread")]
async fn m6_6_remote_session_keymap_end_to_end() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().clone();

    let mut policy = host.input_policy();
    policy.keymap = Some("mac_to_windows".to_string());
    host.set_input_policy(policy).unwrap();

    let rep = viewer
        .remote_session_start(
            host_id.to_string().as_str(),
            tetherly_core::RemoteSessionReason::UserInitiated,
        )
        .await
        .expect("session start");
    assert_eq!(rep.message, "remote session controlling");

    // The viewer drives a Mac Command press (VK_LWIN) in Session mode; the
    // host-side policy remap applies on the wire and lands as VK_LCONTROL.
    const VK_LWIN: u16 = 0x5B;
    const VK_LCONTROL: u16 = 0xA2;
    viewer.drive_input_key(VK_LWIN, true).unwrap();
    viewer.drive_input_key(VK_LWIN, false).unwrap();

    let start = std::time::Instant::now();
    loop {
        let sink = host.input_sink_snapshot();
        let remapped = sink.applied.iter().any(|k| {
            matches!(
                k,
                tetherly_core::InputKind::Key {
                    code: VK_LCONTROL,
                    down: true,
                    ..
                }
            )
        });
        if remapped {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            panic!("host sink never received remapped VK_LCONTROL");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    viewer.remote_session_stop("m6_6 end").await.expect("stop");
    wait_session_gone(&host, Duration::from_secs(3)).await;

    host.shutdown();
    viewer.shutdown();
    drop(_ga);
    drop(_gb);
}

struct CountingSink {
    inner: tetherly_core::MemoryScreenSink,
    close_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl tetherly_core::ScreenSink for CountingSink {
    fn present(&self, frame: &tetherly_core::ScreenFrame) -> Result<(), tetherly_core::CoreError> {
        self.inner.present(frame)
    }

    fn close(&self) {
        self.close_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct QueuedScreenSource {
    frames: std::sync::Mutex<std::collections::VecDeque<tetherly_core::ScreenFrame>>,
}

impl tetherly_core::ScreenSource for QueuedScreenSource {
    fn grab(&self) -> Result<Option<tetherly_core::ScreenFrame>, tetherly_core::CoreError> {
        Ok(self.frames.lock().unwrap().pop_front())
    }
}

// --------------------------------------------------------------------------
// Phase 3 Fix 1 + Fix 2 — Pre-allow from Idle + screen/stop closes sink & 45720 channel
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn pre_allow_from_idle_and_stop_closes_sink_and_channel() {
    let (da, ga) = temp_dir("pre-allow-host");
    let (db, gb) = temp_dir("pre-allow-visitor");
    let close_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sink_mem = tetherly_core::MemoryScreenSink::new();
    let counting_sink = Arc::new(CountingSink {
        inner: sink_mem.clone(),
        close_calls: Arc::clone(&close_calls),
    });

    let host = Node::start(cfg(da, "host", Some(mem_source()))).unwrap();
    let mut visitor_cfg = cfg(db, "visitor", None);
    visitor_cfg.screen_sink = Some(counting_sink);
    let visitor = Node::start(visitor_cfg).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();

    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;

    // Pre-allow while Idle (no 45720 channel opened yet): must transition to Allowed.
    let allow_rep = host.screen_allow_reported();
    assert_eq!(allow_rep.state, "allowed");
    assert!(allow_rep.allowed);

    // Visitor's first screen_start_reported must stream immediately without refusal.
    let host_id = host.identity().device_id().to_string();
    visitor
        .screen_start_reported(Some(&host_id))
        .await
        .expect("first start must succeed with pre-allow");

    let start = std::time::Instant::now();
    while host.screen_state() != ScreenState::Streaming {
        if start.elapsed() > Duration::from_secs(3) {
            panic!(
                "host did not reach Streaming, state={:?}",
                host.screen_state()
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(host.screen_stats().refused, 0);
    tokio::time::sleep(Duration::from_millis(40)).await;
    host.screen_send_frame().await.unwrap();
    let start = std::time::Instant::now();
    while sink_mem.last().is_none() {
        if start.elapsed() > Duration::from_secs(3) {
            panic!("visitor never presented frame after pre-allow");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // screen_stop_reported must close viewer sink AND tear down 45720 channel to Idle.
    let stop_rep = visitor
        .screen_stop_reported()
        .await
        .expect("screen_stop_reported");
    assert_eq!(stop_rep.state, "idle");
    assert!(
        !visitor.screen_channel_open().await,
        "visitor screen channel must close on screen_stop_reported"
    );
    assert!(
        close_calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "viewer ScreenSink::close() must be invoked on screen_stop_reported"
    );

    let start = std::time::Instant::now();
    while host.screen_state() != ScreenState::Idle {
        if start.elapsed() > Duration::from_secs(3) {
            panic!(
                "host did not return to Idle after visitor screen_stop_reported, state={:?}",
                host.screen_state()
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    host.shutdown();
    visitor.shutdown();
    drop(ga);
    drop(gb);
}

// --------------------------------------------------------------------------
// Phase 3 Fix 3 — ScaledSource + deferred full-frame codec unblocks tile grid
// --------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn production_scaled_source_enables_tile_grid_and_zstd_fallback() {
    let (da, ga) = temp_dir("scaled-tile-host");
    let (db, gb) = temp_dir("scaled-tile-visitor");

    let rect = tetherly_core::ScreenRect::new(0, 0, 128, 128).unwrap();
    let f1_bytes = vec![0x10u8; 128 * 128 * 4];
    let mut f2_bytes = f1_bytes.clone();
    // Dirty only top-left 64x64 quadrant (1 of 4 64x64 tiles).
    for y in 0..64usize {
        for x in 0..64usize {
            let idx = (y * 128 + x) * 4;
            f2_bytes[idx..idx + 4].copy_from_slice(&[0x11, 0x22, 0x33, 0xFF]);
        }
    }
    let f1 = tetherly_core::ScreenFrame::raw(0, rect, tetherly_core::PixelFormat::Bgra8, f1_bytes)
        .unwrap();
    let f2 = tetherly_core::ScreenFrame::raw(
        0,
        rect,
        tetherly_core::PixelFormat::Bgra8,
        f2_bytes.clone(),
    )
    .unwrap();

    let queued = QueuedScreenSource {
        frames: std::sync::Mutex::new(std::collections::VecDeque::from([f1, f2])),
    };
    let zstd_codec: Arc<dyn tetherly_core::ScreenCodec> =
        Arc::new(tetherly_node::ZstdCodec::default());
    let scaled_source: Arc<dyn tetherly_core::ScreenSource> = Arc::new(
        tetherly_node::ScaledSource::new(queued, Arc::clone(&zstd_codec)),
    );

    let host = Node::start(cfg(da, "host", Some(scaled_source))).unwrap();
    host.set_screen_full_frame_codec_for_test(Some(zstd_codec));
    let sink_mem = tetherly_core::MemoryScreenSink::new();
    let mut visitor_cfg = cfg(db, "visitor", None);
    visitor_cfg.screen_sink = Some(Arc::new(sink_mem.clone()));
    let visitor = Node::start(visitor_cfg).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();

    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(3),
    )
    .await;

    host.screen_allow();
    let host_id = host.identity().device_id().to_string();
    visitor.screen_start_reported(Some(&host_id)).await.unwrap();
    let start = std::time::Instant::now();
    while host.screen_state() != ScreenState::Streaming {
        if start.elapsed() > Duration::from_secs(3) {
            panic!("host did not start streaming");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    host.screen_set_tile_mode(true, 64).await.unwrap();

    // Frame 1: full-frame fallback (zstd) establishes initial canvas
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let start = std::time::Instant::now();
    while visitor.screen_rx_stats().received < 1 {
        if start.elapsed() > Duration::from_secs(3) {
            panic!("visitor never received frame 1");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Frame 2: only 1 of 4 tiles dirty → emitted via Tile-Grid pipeline
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let start = std::time::Instant::now();
    while sink_mem.count() < 2 {
        if start.elapsed() > Duration::from_secs(3) {
            panic!(
                "visitor never presented frame 2 (received={}, sink_count={})",
                visitor.screen_rx_stats().received,
                sink_mem.count()
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let tile_rep = host.screen_tile_report();
    assert!(tile_rep.enabled);
    assert!(
        tile_rep.grid_frames_sent >= 1,
        "expected tile grid frame, got {tile_rep:?}"
    );
    assert_eq!(tile_rep.dirty_tiles_sent, 1);
    assert_eq!(tile_rep.skipped_tiles_count, 3);
    assert!(tile_rep.saved_bandwidth_bytes > 0);

    let last = sink_mem.last().expect("visitor last frame");
    assert_eq!(last.rect, rect);
    assert_eq!(last.bytes, f2_bytes);

    let _ = visitor.screen_stop_reported().await;
    host.shutdown();
    visitor.shutdown();
    drop(ga);
    drop(gb);
}

#[tokio::test(flavor = "multi_thread")]
async fn m6_11_embedded_remote_session_preset_and_binary_frame() {
    let (da, _ga) = temp_dir("m6-11-host");
    let (db, _gb) = temp_dir("m6-11-visitor");

    let raw_source = MemoryScreenSource::new(128, 96).expect("128x96 source");
    let zstd_codec: Arc<dyn tetherly_core::ScreenCodec> =
        Arc::new(tetherly_node::ZstdCodec::default());
    let scaled_source: Arc<dyn tetherly_core::ScreenSource> = Arc::new(
        tetherly_node::ScaledSource::new(raw_source, Arc::clone(&zstd_codec)),
    );

    let host = Node::start(cfg(da, "host", Some(scaled_source))).unwrap();
    host.set_screen_full_frame_codec_for_test(Some(zstd_codec));

    let sink_mem = tetherly_core::MemoryScreenSink::new();
    let mut visitor_cfg = cfg(db, "visitor", None);
    visitor_cfg.screen_sink = Some(Arc::new(sink_mem.clone()));
    let visitor = Node::start(visitor_cfg).unwrap();

    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();

    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(5),
    )
    .await;

    let host_id = host.identity().device_id().to_string();
    let start_rep = visitor
        .remote_session_start_with_options(
            &host_id,
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("embedded remote session start");
    assert!(start_rep.ok);
    assert!(start_rep.viewer_pid.is_none());
    assert!(visitor.is_embedded_remote_session());
    wait_session_controlling(&visitor, Duration::from_secs(10)).await;

    // Host receives SetStreamEncoder(smooth: scale=75, fps=30, bitrate=1500kbps, Manual).
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_scale_pct() != 75
        || host.screen_fps() != 30
        || host.screen_bitrate_bps() != 1_500_000
        || host.screen_state() != ScreenState::Streaming
    {
        if std::time::Instant::now() > deadline {
            panic!(
                "host did not apply smooth preset: scale={} fps={} bps={} state={:?}",
                host.screen_scale_pct(),
                host.screen_fps(),
                host.screen_bitrate_bps(),
                host.screen_state()
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        host.screen_matrix_mode(),
        tetherly_core::ScreenMatrixMode::Manual
    );

    // Emit frame -> visitor receives RGBA8 binary frame WITHOUT presenting to native ScreenSink.
    tokio::time::sleep(Duration::from_millis(55)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let pkt1 = visitor
        .wait_screen_frame_rgba(0, Duration::from_secs(3))
        .await
        .expect("embedded binary frame 1");
    assert!(pkt1.len() >= 16);
    let gen1 = u64::from_le_bytes(pkt1[0..8].try_into().unwrap());
    let w1 = u32::from_le_bytes(pkt1[8..12].try_into().unwrap());
    let h1 = u32::from_le_bytes(pkt1[12..16].try_into().unwrap());
    assert!(gen1 >= 1);
    assert_eq!((w1, h1), (96, 72));
    assert_eq!(pkt1.len(), 16 + (w1 as usize * h1 as usize * 4));
    assert_eq!(
        sink_mem.count(),
        0,
        "embedded session must suppress native ScreenSink::present"
    );

    // Switch preset dynamically -> ultra_smooth (50% -> 64x48, 20fps, 600kbps).
    visitor
        .screen_apply_remote_preset(&tetherly_api::RemoteSessionPresetRequest {
            preset: Some("ultra_smooth".into()),
            ..Default::default()
        })
        .await
        .expect("apply ultra_smooth");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_scale_pct() != 50
        || host.screen_fps() != 20
        || host.screen_bitrate_bps() != 600_000
    {
        if std::time::Instant::now() > deadline {
            panic!("host did not apply ultra_smooth preset");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    tokio::time::sleep(Duration::from_millis(65)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let pkt2 = visitor
        .wait_screen_frame_rgba(gen1, Duration::from_secs(3))
        .await
        .expect("embedded binary frame 2");
    let gen2 = u64::from_le_bytes(pkt2[0..8].try_into().unwrap());
    let w2 = u32::from_le_bytes(pkt2[8..12].try_into().unwrap());
    let h2 = u32::from_le_bytes(pkt2[12..16].try_into().unwrap());
    assert!(gen2 > gen1);
    assert_eq!((w2, h2), (64, 48));

    // Inject pointer + wheel + key events through viewer session without local hooks.
    let sent = visitor
        .remote_session_inject_input(&[
            tetherly_api::RemoteInputItem::Move { x: 6250, y: 4800 },
            tetherly_api::RemoteInputItem::Button {
                mask: 1,
                down: true,
            },
            tetherly_api::RemoteInputItem::Wheel { dx: 0, dy: -2 },
            tetherly_api::RemoteInputItem::Key {
                code: 0x41,
                down: true,
                mods: Some(0),
            },
            tetherly_api::RemoteInputItem::ReleaseAll,
        ])
        .expect("inject embedded remote input");
    assert!(sent >= 4);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let applied = host.input_sink_snapshot().applied;
        let has_move = applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Move { x: 6250, y: 4800 }));
        let has_wheel = applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Wheel { dx: 0, dy: -2 }));
        let has_key = applied.iter().any(|k| {
            matches!(
                k,
                tetherly_core::InputKind::Key {
                    code: 0x41,
                    down: true,
                    ..
                }
            )
        });
        if has_move && has_wheel && has_key {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("injected embedded input did not arrive on host: {applied:?}");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Stop and restart immediately to prove monotonic `gen` prevents stale-seq stalls.
    visitor
        .remote_session_stop("m6_11 restart")
        .await
        .expect("stop session 1");
    assert!(!visitor.is_embedded_remote_session());
    wait_session_gone(&host, Duration::from_secs(5)).await;

    visitor
        .remote_session_start_with_options(
            &host_id,
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("restart session 2");
    wait_session_controlling(&visitor, Duration::from_secs(10)).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_state() != ScreenState::Streaming {
        if std::time::Instant::now() > deadline {
            panic!("host did not restart streaming");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    tokio::time::sleep(Duration::from_millis(55)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let pkt3 = visitor
        .wait_screen_frame_rgba(gen2, Duration::from_secs(3))
        .await
        .expect("reconnected frame must have strictly higher generation");
    let gen3 = u64::from_le_bytes(pkt3[0..8].try_into().unwrap());
    assert!(gen3 > gen2, "gen3={gen3} must exceed gen2={gen2}");

    let _ = visitor.remote_session_stop("m6_11 done").await;
    wait_session_gone(&host, Duration::from_secs(5)).await;
    host.shutdown();
    visitor.shutdown();
}

async fn v1_raw_http(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    json_body: Option<&str>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let body_bytes = json_body.unwrap_or("").as_bytes();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n"
    );
    if json_body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body_bytes.len()
        ));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    if json_body.is_some() {
        s.write_all(body_bytes).await.unwrap();
    }
    s.flush().await.unwrap();

    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head_str = std::str::from_utf8(&raw[..sep]).unwrap();
    let mut lines = head_str.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let headers = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    (status, headers, raw[sep + 4..].to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn m6_12_v1_remote_session_http_and_screen_frame_endpoints() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().to_string();
    let ui_port = tetherly_node::uihttp::bind_and_spawn(visitor.clone_handle(), 0)
        .await
        .unwrap();
    let client_token = tetherly_node::apitoken::read_client(visitor.data_dir())
        .expect("client.token must be minted beside uihttp");

    // 1. Initial status (Write/Read tier via client.token).
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/remote/session",
        None,
    )
    .await;
    assert_eq!(st, 200);
    let init_status: tetherly_api::RemoteSessionStatus = serde_json::from_slice(&body).unwrap();
    assert!(!init_status.active);

    // 2. Start embedded remote session via POST /api/v1/remote/session/start using client.token.
    let start_json = serde_json::json!({
        "peer": host_id,
        "preset": "smooth",
        "embedded_viewer": true
    })
    .to_string();
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/start",
        Some(&start_json),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let started: tetherly_api::RemoteSessionStatus = serde_json::from_slice(&body).unwrap();
    assert!(started.active);
    assert_eq!(started.preset.as_deref(), Some("smooth"));
    assert!(started.viewer_pid.is_none());

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_state() != ScreenState::Streaming {
        if std::time::Instant::now() > deadline {
            panic!("host never started streaming");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 3. Emit a frame and pull it via binary GET /api/v1/screen/frame.
    tokio::time::sleep(Duration::from_millis(55)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let (st, hdrs, pkt) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/screen/frame?after_seq=0&timeout_ms=1000",
        None,
    )
    .await;
    assert_eq!(st, 200);
    let seq_hdr: u64 = hdrs
        .iter()
        .find(|(k, _)| k == "x-frame-seq")
        .unwrap()
        .1
        .parse()
        .unwrap();
    let w_hdr: u32 = hdrs
        .iter()
        .find(|(k, _)| k == "x-frame-width")
        .unwrap()
        .1
        .parse()
        .unwrap();
    let h_hdr: u32 = hdrs
        .iter()
        .find(|(k, _)| k == "x-frame-height")
        .unwrap()
        .1
        .parse()
        .unwrap();
    assert_eq!(w_hdr, 16);
    assert_eq!(h_hdr, 16);
    assert_eq!(pkt.len(), 16 + 16 * 16 * 4);
    assert_eq!(u64::from_le_bytes(pkt[0..8].try_into().unwrap()), seq_hdr);

    // 4. Subsequent poll with current seq returns 204 No Content.
    let (st, _, empty_body) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        &format!("/api/v1/screen/frame?after_seq={seq_hdr}&timeout_ms=30"),
        None,
    )
    .await;
    assert_eq!(st, 204);
    assert!(empty_body.is_empty());

    // 5. Switch preset via PATCH /api/v1/remote/session/preset.
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "PATCH",
        "/api/v1/remote/session/preset",
        Some(r#"{"preset":"balanced"}"#),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let patched: tetherly_api::RemoteSessionStatus = serde_json::from_slice(&body).unwrap();
    assert_eq!(patched.preset.as_deref(), Some("balanced"));

    // 6. Send input via POST /api/v1/remote/session/input.
    let input_json = serde_json::json!({
        "events": [
            { "kind": "move", "x": 6400, "y": 3200 },
            { "kind": "release_all" }
        ]
    })
    .to_string();
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/input",
        Some(&input_json),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let in_rep: tetherly_api::RemoteSessionInputReport = serde_json::from_slice(&body).unwrap();
    assert!(in_rep.ok);
    assert!(in_rep.sent >= 1);

    // 7. Stop session via POST /api/v1/remote/session/stop using client.token.
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/stop",
        Some(r#"{"reason":"v1 test complete"}"#),
    )
    .await;
    assert_eq!(st, 200);
    let stopped: tetherly_api::RemoteSessionStatus = serde_json::from_slice(&body).unwrap();
    assert!(!stopped.active);

    wait_session_gone(&host, Duration::from_secs(5)).await;
    host.shutdown();
    visitor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m6_13_session_symmetry_cursor_move_and_encoder_cfg_reset() {
    let (host, visitor, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().to_string();

    // 1. Failed embedded session start against unknown peer leaves no leaked flags.
    let err = visitor
        .remote_session_start_with_options(
            "00000000000000000000000000000000",
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await;
    assert!(err.is_err());
    assert!(!visitor.is_embedded_remote_session());
    assert!(visitor.remote_session_status().is_none());

    let orig_scale = host.screen_scale_pct();
    let orig_fps = host.screen_fps();
    let orig_bps = host.screen_bitrate_bps();

    // 2. Start embedded session with ultra_smooth preset, verify Move after ReleaseAll works.
    let start_rep = visitor
        .remote_session_start_with_options(
            &host_id,
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("ultra_smooth"),
        )
        .await
        .expect("embedded start");
    assert!(start_rep.ok);
    wait_session_controlling(&visitor, Duration::from_secs(10)).await;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_scale_pct() != 50
        || host.screen_fps() != 20
        || host.screen_bitrate_bps() != 600_000
    {
        if std::time::Instant::now() > deadline {
            panic!("host did not apply ultra_smooth preset");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    visitor
        .remote_session_inject_input(&[
            tetherly_api::RemoteInputItem::Move { x: 2500, y: 2500 },
            tetherly_api::RemoteInputItem::ReleaseAll,
            tetherly_api::RemoteInputItem::Move { x: 7200, y: 4100 },
        ])
        .expect("inject move after release_all");

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let applied = host.input_sink_snapshot().applied;
        if applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Move { x: 7200, y: 4100 }))
        {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("cursor move after release_all did not arrive: {applied:?}");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 3. Stopping from host cleanly clears visitor embedded/session state too.
    host.remote_session_stop("host closed")
        .await
        .expect("host stops session");
    wait_session_gone(&host, Duration::from_secs(5)).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while visitor.remote_session_status().is_some() || visitor.is_embedded_remote_session() {
        if std::time::Instant::now() > deadline {
            panic!("visitor did not clear session state after host close");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 4. Starting a fresh session without overrides restores host cfg encoder parameters.
    visitor
        .remote_session_start(&host_id, tetherly_core::RemoteSessionReason::UserInitiated)
        .await
        .expect("plain remote session restart");
    wait_session_controlling(&visitor, Duration::from_secs(10)).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_state() != ScreenState::Streaming {
        if std::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(host.screen_scale_pct(), orig_scale);
    assert_eq!(host.screen_fps(), orig_fps);
    assert_eq!(host.screen_bitrate_bps(), orig_bps);

    let _ = visitor.remote_session_stop("m6_13 done").await;
    wait_session_gone(&host, Duration::from_secs(5)).await;
    host.shutdown();
    visitor.shutdown();
}

async fn wait_input_port(node: &Node, peer: &tetherly_core::DeviceId, timeout: Duration) {
    let start = std::time::Instant::now();
    loop {
        if node
            .live_peers()
            .iter()
            .any(|p| &p.device_id == peer && p.input_port.is_some())
        {
            return;
        }
        if start.elapsed() > timeout {
            panic!("inputport= never advertised for {peer}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn spawn_trio_mesh() -> (Node, Node, Node, DirGuard, DirGuard, DirGuard) {
    let (da, ga) = temp_dir("m6-viewer");
    let (db, gb) = temp_dir("m6-rd-host");
    let (dc, gc) = temp_dir("m6-roam-peer");

    let viewer = Node::start(cfg(da, "viewer", None)).unwrap();
    let rd_host = Node::start(cfg(db, "rd-host", Some(mem_source()))).unwrap();
    let roam_peer = Node::start(cfg(dc, "roam-peer", None)).unwrap();

    viewer.spawn_listeners().await.unwrap();
    rd_host.spawn_listeners().await.unwrap();
    roam_peer.spawn_listeners().await.unwrap();

    let pin_ab = tetherly_core::pin::parse_pin("25170394").unwrap();
    viewer.set_pin(pin_ab);
    rd_host.set_pin(pin_ab);
    viewer.dial(rd_host.control_addr()).await.unwrap();

    let pin_ac = tetherly_core::pin::parse_pin("36281405").unwrap();
    viewer.set_pin(pin_ac);
    roam_peer.set_pin(pin_ac);
    viewer.dial(roam_peer.control_addr()).await.unwrap();

    let rd_id = rd_host.identity().device_id().clone();
    let roam_id = roam_peer.identity().device_id().clone();
    let viewer_id = viewer.identity().device_id().clone();

    wait_screen_port(&viewer, &rd_id, Duration::from_secs(5)).await;
    wait_input_port(&viewer, &rd_id, Duration::from_secs(5)).await;
    wait_input_port(&viewer, &roam_id, Duration::from_secs(5)).await;
    wait_input_port(&roam_peer, &viewer_id, Duration::from_secs(5)).await;
    wait_input_port(&rd_host, &viewer_id, Duration::from_secs(5)).await;

    (viewer, rd_host, roam_peer, ga, gb, gc)
}

/// m6_14 — Embedded Remote Desktop must NOT lock physical cross-screen roaming
/// or reject inbound/outbound neighbor switches.
#[tokio::test(flavor = "multi_thread")]
async fn m6_14_embedded_rd_does_not_lock_roaming_or_reject_neighbor_switch() {
    let (viewer, rd_host, roam_peer, _ga, _gb, _gc) = spawn_trio_mesh().await;
    let rd_id = rd_host.identity().device_id().clone();
    let roam_id = roam_peer.identity().device_id().clone();
    let viewer_id = viewer.identity().device_id().clone();

    // Configure topology between viewer (Right) <-> roam_peer (Left).
    viewer
        .topology_link_neighbor(
            tetherly_core::DisplayEdge::Right,
            &roam_id.to_string(),
            Some(tetherly_core::DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();
    roam_peer
        .topology_link_neighbor(
            tetherly_core::DisplayEdge::Left,
            &viewer_id.to_string(),
            Some(tetherly_core::DisplayEdge::Right),
            None,
        )
        .await
        .unwrap();

    // Open embedded RD session to rd_host.
    let rep = viewer
        .remote_session_start_with_options(
            &rd_id.to_string(),
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("embedded RD start");
    assert!(rep.ok);
    assert!(viewer.is_embedded_remote_session());
    assert!(
        !viewer.remote_session_locks_local_roaming(),
        "embedded RD must not lock local roaming"
    );
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    // 1. Neighbor roam_peer can attach inbound roaming onto viewer while embedded RD is open.
    roam_peer
        .input_tunnel_attach(
            &viewer_id.to_string(),
            Some(tetherly_core::DisplayEdge::Left),
            None,
            None,
        )
        .await
        .expect("roam_peer attach to viewer during embedded RD");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while viewer.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
        if std::time::Instant::now() > deadline {
            panic!("viewer rejected or missed inbound roaming tunnel during embedded RD");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let roam_crossed = roam_peer
        .drive_input_delta(0, 540, -10, 0, 1920, 1080)
        .expect("roam_peer crosses Left edge onto viewer");
    assert_eq!(roam_crossed, Some(tetherly_core::ScreenEdge::Left));
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while viewer.input_seat() != Some(tetherly_core::CursorSeat::Remote) {
        if std::time::Instant::now() > deadline {
            panic!("viewer dropped inbound roaming frames during embedded RD");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    roam_peer.input_stop().await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while viewer.active_tunnel_role().is_some() {
        if std::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 2. Viewer can still cross edge outward onto roam_peer while embedded RD is open.
    viewer
        .input_tunnel_attach(
            &roam_id.to_string(),
            Some(tetherly_core::DisplayEdge::Right),
            None,
            None,
        )
        .await
        .expect("viewer attach to roam_peer during embedded RD");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while roam_peer.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
        if std::time::Instant::now() > deadline {
            panic!("roam_peer did not accept viewer roaming tunnel");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let crossed = viewer
        .drive_input_delta(1920, 540, 10, 0, 1920, 1080)
        .expect("physical crossing to neighbor");
    assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
    assert_eq!(
        viewer.input_engine_seat(),
        tetherly_core::CursorSeat::Remote
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while roam_peer.input_seat() != Some(tetherly_core::CursorSeat::Remote) {
        if std::time::Instant::now() > deadline {
            panic!("roam_peer never entered Remote seat from viewer crossing");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let _ = viewer.remote_session_stop("m6_14 done").await;
    let _ = viewer.input_stop().await;
    wait_session_gone(&rd_host, Duration::from_secs(5)).await;
    viewer.shutdown();
    rd_host.shutdown();
    roam_peer.shutdown();
}

/// m6_15 — Opening and closing an embedded RD session while physical roaming is
/// active to another peer leaves the roaming tunnel, channel, and Remote seat intact.
#[tokio::test(flavor = "multi_thread")]
async fn m6_15_embedded_rd_preserves_active_roaming_on_open_and_close() {
    let (viewer, rd_host, roam_peer, _ga, _gb, _gc) = spawn_trio_mesh().await;
    let rd_id = rd_host.identity().device_id().clone();
    let roam_id = roam_peer.identity().device_id().clone();

    // Start active physical roaming viewer -> roam_peer first.
    viewer
        .input_tunnel_attach(
            &roam_id.to_string(),
            Some(tetherly_core::DisplayEdge::Right),
            None,
            None,
        )
        .await
        .expect("attach roaming to roam_peer");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while roam_peer.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
        if std::time::Instant::now() > deadline {
            panic!("roam_peer never accepted roaming");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let crossed = viewer
        .drive_input_delta(1920, 540, 10, 0, 1920, 1080)
        .expect("enter roam_peer");
    assert_eq!(crossed, Some(tetherly_core::ScreenEdge::Right));
    assert_eq!(
        viewer.input_engine_seat(),
        tetherly_core::CursorSeat::Remote
    );

    let orig_tunnel = viewer
        .input_tunnel_status()
        .session
        .expect("active roaming tunnel before RD");
    assert_eq!(orig_tunnel.peer_id, roam_id.to_string());

    // Open embedded RD to rd_host while roaming to roam_peer is active.
    viewer
        .remote_session_start_with_options(
            &rd_id.to_string(),
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("start embedded RD");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    let during_tunnel = viewer
        .input_tunnel_status()
        .session
        .expect("roaming tunnel must remain active while embedded RD is open");
    assert_eq!(during_tunnel.session_id, orig_tunnel.session_id);
    assert_eq!(during_tunnel.peer_id, roam_id.to_string());
    assert_eq!(
        viewer.input_engine_seat(),
        tetherly_core::CursorSeat::Remote
    );
    assert!(viewer.input_channel_open_sync());

    // Close embedded RD and confirm physical roaming to roam_peer is completely untouched.
    viewer
        .remote_session_stop("m6_15 close RD")
        .await
        .expect("stop embedded RD");
    wait_session_gone(&rd_host, Duration::from_secs(5)).await;
    assert!(!viewer.is_embedded_remote_session());

    let after_tunnel = viewer
        .input_tunnel_status()
        .session
        .expect("roaming tunnel must remain active after embedded RD closes");
    assert_eq!(after_tunnel.session_id, orig_tunnel.session_id);
    assert_eq!(after_tunnel.peer_id, roam_id.to_string());
    assert_eq!(
        viewer.input_engine_seat(),
        tetherly_core::CursorSeat::Remote
    );
    assert!(viewer.input_channel_open_sync());

    // Confirm roaming channel still delivers keys to roam_peer.
    viewer
        .drive_input_key(0x43, true)
        .expect("roaming key after embedded RD stop");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let applied = roam_peer.input_sink_snapshot().applied;
        if applied.iter().any(|k| {
            matches!(
                k,
                tetherly_core::InputKind::Key {
                    code: 0x43,
                    down: true,
                    ..
                }
            )
        }) {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("roaming key did not reach roam_peer after embedded RD stop: {applied:?}");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let _ = viewer.input_stop().await;
    viewer.shutdown();
    rd_host.shutdown();
    roam_peer.shutdown();
}

/// m6_16 — Embedded RD WebView input delivers strictly to the RD host via the
/// isolated `RemoteSessionInputChannel` without corrupting physical roaming state
/// or keymap on a neighboring roaming peer.
#[tokio::test(flavor = "multi_thread")]
async fn m6_16_embedded_rd_webview_input_delivers_to_target_without_corrupting_roaming() {
    let (viewer, rd_host, roam_peer, _ga, _gb, _gc) = spawn_trio_mesh().await;
    let rd_id = rd_host.identity().device_id().clone();
    let roam_id = roam_peer.identity().device_id().clone();

    // Viewer local policy is identity; RD host suggests mac_to_windows.
    let mut vp = viewer.input_policy();
    vp.keymap = Some("identity".to_string());
    viewer.set_input_policy(vp).unwrap();

    let mut rdp = rd_host.input_policy();
    rdp.keymap = Some("mac_to_windows".to_string());
    rd_host.set_input_policy(rdp).unwrap();

    // Establish active roaming viewer -> roam_peer.
    viewer
        .input_tunnel_attach(
            &roam_id.to_string(),
            Some(tetherly_core::DisplayEdge::Right),
            None,
            None,
        )
        .await
        .expect("attach roaming");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while roam_peer.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
        if std::time::Instant::now() > deadline {
            panic!("roam_peer never accepted roaming");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        viewer
            .drive_input_delta(1920, 540, 10, 0, 1920, 1080)
            .unwrap(),
        Some(tetherly_core::ScreenEdge::Right)
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while roam_peer.input_seat() != Some(tetherly_core::CursorSeat::Remote) {
        if std::time::Instant::now() > deadline {
            panic!("roam_peer never entered Remote seat");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Start embedded RD to rd_host.
    viewer
        .remote_session_start_with_options(
            &rd_id.to_string(),
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("start embedded RD");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    // Inject WebView DOM events into embedded RD session.
    let sent = viewer
        .remote_session_inject_input(&[
            tetherly_api::RemoteInputItem::Move { x: 6100, y: 4200 },
            tetherly_api::RemoteInputItem::Button {
                mask: 1,
                down: true,
            },
            tetherly_api::RemoteInputItem::Wheel { dx: 0, dy: -3 },
            tetherly_api::RemoteInputItem::Key {
                code: 0x42,
                down: true,
                mods: Some(0),
            },
            tetherly_api::RemoteInputItem::ReleaseAll,
            tetherly_api::RemoteInputItem::Move { x: 7300, y: 5100 },
        ])
        .expect("inject embedded RD input");
    assert!(sent >= 6);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let applied = rd_host.input_sink_snapshot().applied;
        let has_move1 = applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Move { x: 6100, y: 4200 }));
        let has_wheel = applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Wheel { dx: 0, dy: -3 }));
        let has_key = applied.iter().any(|k| {
            matches!(
                k,
                tetherly_core::InputKind::Key {
                    code: 0x42,
                    down: true,
                    ..
                }
            )
        });
        let has_move2 = applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Move { x: 7300, y: 5100 }));
        if has_move1 && has_wheel && has_key && has_move2 {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("embedded RD events did not reach rd_host: {applied:?}");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Physical roaming key (VK_LWIN) to roam_peer must still use identity keymap (not RD host's mac_to_windows)
    // and must never leak onto rd_host.
    const VK_LWIN: u16 = 0x5B;
    viewer
        .drive_input_key(VK_LWIN, true)
        .expect("physical roaming key");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let applied = roam_peer.input_sink_snapshot().applied;
        if applied.iter().any(|k| {
            matches!(
                k,
                tetherly_core::InputKind::Key {
                    code: VK_LWIN,
                    down: true,
                    ..
                }
            )
        }) {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("roam_peer did not receive unremapped VK_LWIN: {applied:?}");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let roam_applied = roam_peer.input_sink_snapshot().applied;
    assert!(
        !roam_applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Move { x: 6100, y: 4200 })),
        "embedded RD input must not leak to roaming peer"
    );
    let rd_applied = rd_host.input_sink_snapshot().applied;
    assert!(
        !rd_applied
            .iter()
            .any(|k| matches!(k, tetherly_core::InputKind::Key { code: VK_LWIN, .. })),
        "physical roaming key must not leak to embedded RD host"
    );

    viewer.remote_session_stop("m6_16 done").await.unwrap();
    wait_session_gone(&rd_host, Duration::from_secs(5)).await;
    assert_eq!(
        viewer.input_engine_seat(),
        tetherly_core::CursorSeat::Remote
    );

    let _ = viewer.input_stop().await;
    viewer.shutdown();
    rd_host.shutdown();
    roam_peer.shutdown();
}

/// m6_17 — Embedded RD two-stage startup (P1-1):
/// 1) Fast reject (`allow_inbound_control=false`) returns an error cleanly without
///    opening `remote_session_input` or leaking 45719 tasks on either side.
/// 2) When accepted, 45719 opens first and `send_remote_session_enter` always
///    lands `Move(center)` + `seat=Remote` on the host.
#[tokio::test(flavor = "multi_thread")]
async fn m6_17_embedded_rd_fast_reject_and_two_stage_enter_never_fails() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().to_string();

    let mut policy = host.input_policy();
    policy.allow_inbound_control = false;
    host.set_input_policy(policy).unwrap();

    let err = viewer
        .remote_session_start_with_options(
            &host_id,
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect_err("policy-disabled host must reject embedded RD");
    assert!(
        err.to_string().contains("rejected or closed by peer"),
        "unexpected reject error: {err}"
    );
    wait_session_gone(&viewer, Duration::from_secs(2)).await;
    wait_session_gone(&host, Duration::from_secs(2)).await;
    assert!(!viewer.is_embedded_remote_session());
    assert_ne!(host.input_seat(), Some(tetherly_core::CursorSeat::Remote));

    // Re-enable and start embedded RD: two-stage Enter must land on host sink.
    let mut policy = host.input_policy();
    policy.allow_inbound_control = true;
    host.set_input_policy(policy).unwrap();

    let rep = viewer
        .remote_session_start_with_options(
            &host_id,
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("embedded RD start after re-enable");
    assert!(rep.ok);
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let sink = host.input_sink_snapshot();
        let centered = sink.applied.iter().any(|k| {
            matches!(
                k,
                tetherly_core::InputKind::Move { x, y }
                    if *x == tetherly_core::SCREEN_UNITS / 2
                        && *y == tetherly_core::SCREEN_UNITS / 2
            )
        });
        if centered && host.input_seat() == Some(tetherly_core::CursorSeat::Remote) {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!(
                "embedded Enter+Move(center) never landed on host: seat={:?} applied={:?}",
                host.input_seat(),
                sink.applied
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    viewer
        .remote_session_stop("m6_17 done")
        .await
        .expect("stop embedded RD");
    wait_session_gone(&host, Duration::from_secs(5)).await;
    host.shutdown();
    viewer.shutdown();
}

/// m6_18 — Host-initiated `remote_session_stop` revokes auto-allowed screen
/// consent back to `ScreenState::Requested` (P1-12a).
#[tokio::test(flavor = "multi_thread")]
async fn m6_18_host_remote_session_stop_revokes_auto_allowed_screen() {
    let (host, viewer, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().to_string();

    viewer
        .remote_session_start_with_options(
            &host_id,
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("embedded RD start");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;
    assert!(
        matches!(
            host.screen_state(),
            ScreenState::Allowed | ScreenState::Streaming
        ),
        "host screen must be auto-allowed during session, got {:?}",
        host.screen_state()
    );

    host.remote_session_stop("host ended session")
        .await
        .expect("host remote_session_stop");
    wait_session_gone(&host, Duration::from_secs(3)).await;
    wait_session_gone(&viewer, Duration::from_secs(5)).await;

    assert_eq!(
        host.screen_state(),
        ScreenState::Requested,
        "host remote_session_stop must revoke auto-allowed screen consent"
    );

    host.shutdown();
    viewer.shutdown();
}

/// m6_19 — Accepting `SessionTarget` evicts an active 3rd-peer roaming `Target`
/// tunnel (flushing its held keys) before accepting; embedded viewer rejects
/// reverse `input_tunnel_attach` from the RD host; `ReleaseAll` on `SessionTarget`
/// flushes held inputs without cursor parking (P1-10).
#[tokio::test(flavor = "multi_thread")]
async fn m6_19_session_target_evicts_3rd_peer_roaming_and_release_all_skips_park() {
    let (viewer, rd_host, roam_peer, _ga, _gb, _gc) = spawn_trio_mesh().await;
    let rd_id = rd_host.identity().device_id().clone();
    let roam_id = roam_peer.identity().device_id().clone();
    let viewer_id = viewer.identity().device_id().clone();

    // Pair roam_peer <-> rd_host and link topology Left <-> Right so roam_peer can roam onto rd_host.
    let pin_bc = tetherly_core::pin::parse_pin("47392516").unwrap();
    rd_host.set_pin(pin_bc);
    roam_peer.set_pin(pin_bc);
    roam_peer.dial(rd_host.control_addr()).await.unwrap();
    wait_input_port(&roam_peer, &rd_id, Duration::from_secs(5)).await;
    wait_input_port(&rd_host, &roam_id, Duration::from_secs(5)).await;
    roam_peer
        .topology_link_neighbor(
            tetherly_core::DisplayEdge::Left,
            &rd_id.to_string(),
            Some(tetherly_core::DisplayEdge::Right),
            None,
        )
        .await
        .unwrap();
    rd_host
        .topology_link_neighbor(
            tetherly_core::DisplayEdge::Right,
            &roam_id.to_string(),
            Some(tetherly_core::DisplayEdge::Left),
            None,
        )
        .await
        .unwrap();

    // 1. Third peer `roam_peer` roams onto `rd_host` and holds a key down.
    roam_peer
        .input_tunnel_attach(
            &rd_id.to_string(),
            Some(tetherly_core::DisplayEdge::Left),
            None,
            None,
        )
        .await
        .expect("roam_peer attach onto rd_host");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while rd_host.active_tunnel_role() != Some(tetherly_core::InputTunnelRole::Target) {
        if std::time::Instant::now() > deadline {
            panic!("rd_host did not accept roam_peer Target tunnel");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert_eq!(
        roam_peer
            .drive_input_delta(0, 540, -10, 0, 1920, 1080)
            .unwrap(),
        Some(tetherly_core::ScreenEdge::Left)
    );
    roam_peer.drive_input_key(0x1E, true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while rd_host.input_sink_snapshot().keys_down.is_empty() {
        if std::time::Instant::now() > deadline {
            panic!("rd_host never received roam_peer held key");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 2. Viewer opens embedded RD onto rd_host -> rd_host evicts roam_peer's Target tunnel
    //    and flushes held key 0x1E before accepting SessionTarget.
    viewer
        .remote_session_start_with_options(
            &rd_id.to_string(),
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("viewer embedded RD start");
    wait_session_controlling(&viewer, Duration::from_secs(10)).await;

    assert!(
        rd_host.active_tunnel_role().is_none(),
        "rd_host must evict 3rd-peer roaming tunnel on SessionTarget accept"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !rd_host.input_sink_snapshot().keys_down.is_empty() {
        if std::time::Instant::now() > deadline {
            panic!(
                "evicted roaming peer's held key was not flushed: {:?}",
                rd_host.input_sink_snapshot().keys_down
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // 3. Reverse `input_tunnel_attach` from rd_host back to viewer is rejected.
    let _ = rd_host
        .input_tunnel_attach(
            &viewer_id.to_string(),
            Some(tetherly_core::DisplayEdge::Right),
            None,
            None,
        )
        .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        viewer.active_tunnel_role().is_none(),
        "embedded RD viewer must reject reverse roaming tunnel from RD host"
    );

    // 4. `ReleaseAll` over embedded RD flushes held buttons/keys without cursor parking.
    viewer
        .remote_session_inject_input(&[
            tetherly_api::RemoteInputItem::Button {
                mask: tetherly_core::BTN_LEFT,
                down: true,
            },
            tetherly_api::RemoteInputItem::Key {
                code: 0x44,
                down: true,
                mods: Some(0),
            },
        ])
        .expect("inject held button/key");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while rd_host.input_sink_snapshot().buttons == 0
        || rd_host.input_sink_snapshot().keys_down.is_empty()
    {
        if std::time::Instant::now() > deadline {
            panic!("rd_host did not observe held button/key");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    viewer
        .remote_session_inject_input(&[tetherly_api::RemoteInputItem::ReleaseAll])
        .expect("inject ReleaseAll");
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while rd_host.input_sink_snapshot().buttons != 0
        || !rd_host.input_sink_snapshot().keys_down.is_empty()
    {
        if std::time::Instant::now() > deadline {
            panic!("ReleaseAll did not flush held button/key on SessionTarget");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let _ = viewer.remote_session_stop("m6_19 done").await;
    wait_session_gone(&rd_host, Duration::from_secs(5)).await;
    viewer.shutdown();
    rd_host.shutdown();
    roam_peer.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m6_20_h264_webcodecs_passthrough_snapshot_guard_and_instant_rgba_fallback() {
    let (da, _ga) = temp_dir("m6-20-host");
    let (db, _gb) = temp_dir("m6-20-visitor");

    let enc = Arc::new(tetherly_node::NegotiatedCodec::new(true, 2_000_000, true));
    let src: Arc<dyn tetherly_core::ScreenSource> = Arc::new(tetherly_node::EncodedSource::new(
        MemoryScreenSource::new(64, 48).expect("64x48 host source"),
        enc.clone(),
    ));
    let mut host_cfg = cfg(da, "host", Some(src));
    host_cfg.screen_codec_h264 = true;
    let host = Node::start(host_cfg).unwrap();
    host.set_screen_full_frame_codec_for_test(Some(enc));

    // Give visitor a distinct 16x16 local screen to prove snapshot under pass-through never leaks it.
    let mut visitor_cfg = cfg(
        db,
        "visitor",
        Some(Arc::new(
            MemoryScreenSource::new(16, 16).expect("16x16 local visitor source"),
        )),
    );
    let sink_mem = tetherly_core::MemoryScreenSink::new();
    visitor_cfg.screen_sink = Some(Arc::new(sink_mem.clone()));
    let visitor = Node::start(visitor_cfg).unwrap();

    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();
    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(25)).await;
    wait_live(&visitor, Duration::from_secs(25)).await;
    wait_screen_port(
        &visitor,
        host.identity().device_id(),
        Duration::from_secs(5),
    )
    .await;

    let ui_port = tetherly_node::uihttp::bind_and_spawn(visitor.clone_handle(), 0)
        .await
        .unwrap();
    let client_token = tetherly_node::apitoken::read_client(visitor.data_dir()).expect("token");
    let host_id = host.identity().device_id().to_string();

    let start_json = serde_json::json!({
        "peer": host_id,
        "preset": "auto",
        "embedded_viewer": true
    })
    .to_string();
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/start",
        Some(&start_json),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    wait_session_controlling(&visitor, Duration::from_secs(10)).await;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_state() != ScreenState::Streaming {
        if std::time::Instant::now() > deadline {
            panic!("host never entered Streaming");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    // Arm H.264 consumer first, then push 2 H.264 frames and read both cleanly via FIFO ring.
    let (st_arm, _, _) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/screen/frame/h264?after_seq=0&timeout_ms=60",
        None,
    )
    .await;
    assert!(matches!(st_arm, 200 | 204), "unexpected status {st_arm}");

    tokio::time::sleep(Duration::from_millis(55)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let (st1, _, h264_1) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/screen/frame/h264?after_seq=0&timeout_ms=1500",
        None,
    )
    .await;
    assert_eq!(st1, 200, "expected first H.264 unit");
    assert!(h264_1.len() > 36);
    let gen1 = u64::from_le_bytes(h264_1[0..8].try_into().unwrap());
    let w1 = u32::from_le_bytes(h264_1[16..20].try_into().unwrap());
    let h1 = u32::from_le_bytes(h264_1[20..24].try_into().unwrap());
    let flags1 = u32::from_le_bytes(h264_1[24..28].try_into().unwrap());
    assert_eq!((w1, h1), (64, 48));
    assert_ne!(flags1 & 0b10, 0, "expected H.264 flag bit");

    tokio::time::sleep(Duration::from_millis(55)).await;
    assert!(host.screen_send_frame().await.unwrap());
    tokio::time::sleep(Duration::from_millis(55)).await;
    assert!(host.screen_send_frame().await.unwrap());
    let (st2, _, h264_2) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        &format!("/api/v1/screen/frame/h264?after_seq={gen1}&timeout_ms=1500"),
        None,
    )
    .await;
    assert_eq!(st2, 200, "expected second H.264 FIFO unit");
    let gen2 = u64::from_le_bytes(h264_2[0..8].try_into().unwrap());
    assert!(gen2 > gen1, "gen2={gen2} must advance beyond gen1={gen1}");

    // During pass-through, snapshot MUST NOT fall back to visitor's local 16x16 desktop.
    let (snap_st, _, snap_body) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/screen/snapshot?format=png",
        None,
    )
    .await;
    assert_ne!(
        snap_st,
        200,
        "snapshot under H.264 pass-through must not capture local desktop: {}",
        String::from_utf8_lossy(&snap_body)
    );
    assert_eq!(sink_mem.count(), 0);

    // Instant fallback to RGBA must clear H.264 consumer timer and deliver decoded frame < 1.5s.
    let t_fallback = std::time::Instant::now();
    let rgba_fut = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/screen/frame?after_seq=0&timeout_ms=1500",
        None,
    );
    let push_fut = async {
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert!(host.screen_send_frame().await.unwrap());
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert!(host.screen_send_frame().await.unwrap());
    };
    let ((st_rgba, _, rgba_body), ()) = tokio::join!(rgba_fut, push_fut);
    assert_eq!(
        st_rgba,
        200,
        "instant RGBA fallback must recover without 3s stall (elapsed {:?}): {}",
        t_fallback.elapsed(),
        String::from_utf8_lossy(&rgba_body)
    );
    assert!(t_fallback.elapsed() < Duration::from_secs(2));
    assert!(rgba_body.len() >= 16);
    let rw = u32::from_le_bytes(rgba_body[8..12].try_into().unwrap());
    let rh = u32::from_le_bytes(rgba_body[12..16].try_into().unwrap());
    assert_eq!((rw, rh), (64, 48));

    let _ = visitor.remote_session_stop("m6_20 done").await;
    wait_session_gone(&host, Duration::from_secs(5)).await;
    host.shutdown();
    visitor.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m6_21_displays_unicode_and_legacy_peer_compat() {
    // 1. Wire compatibility check: new v0.6.0 frames never set FLAG_MUST_UNDERSTAND.
    let disp_frame = tetherly_core::ScreenDisplaysFrame {
        active_display_id: 0,
        displays: vec![tetherly_core::ScreenDisplayInfo::new(
            0, "Primary", 1920, 1080, 100, true, false,
        )],
    }
    .to_frame()
    .unwrap();
    assert_eq!(
        disp_frame.flags & tetherly_core::frame::FLAG_MUST_UNDERSTAND,
        0,
        "TYPE_SCREEN_DISPLAYS must omit FLAG_MUST_UNDERSTAND for v0.5.7 rolling compat"
    );
    let uni_frame = tetherly_core::InputEvent::unicode(1, '中' as u32)
        .to_frame()
        .unwrap();
    assert_eq!(
        uni_frame.flags & tetherly_core::frame::FLAG_MUST_UNDERSTAND,
        0,
        "TYPE_INPUT_UNICODE must omit FLAG_MUST_UNDERSTAND for v0.5.7 rolling compat"
    );

    // 2. End-to-end Unicode text over HTTP /api/v1/remote/session/input -> 45719 -> host InputSink.
    let (host, visitor, _ga, _gb) = pair_view().await;
    let host_id = host.identity().device_id().to_string();
    let ui_port = tetherly_node::uihttp::bind_and_spawn(visitor.clone_handle(), 0)
        .await
        .unwrap();
    let client_token = tetherly_node::apitoken::read_client(visitor.data_dir()).expect("token");

    assert!(visitor
        .local_caps_report()
        .caps
        .iter()
        .any(|c| c == tetherly_core::INPUT_UNICODE_CAP));
    assert!(visitor
        .local_caps_report()
        .caps
        .iter()
        .any(|c| c == tetherly_core::SCREEN_DISPLAYS_CAP));

    let start_json = serde_json::json!({
        "peer": host_id,
        "preset": "balanced",
        "embedded_viewer": true
    })
    .to_string();
    let (st, _, _) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/start",
        Some(&start_json),
    )
    .await;
    assert_eq!(st, 200);
    wait_session_controlling(&visitor, Duration::from_secs(10)).await;

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while host.screen_state() != ScreenState::Streaming {
        if std::time::Instant::now() > deadline {
            panic!("host never started streaming");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let (disp_st, _, disp_body) = v1_raw_http(
            ui_port,
            &client_token,
            "GET",
            "/api/v1/screen/displays",
            None,
        )
        .await;
        assert_eq!(disp_st, 200);
        let displays: tetherly_api::ScreenDisplays = serde_json::from_slice(&disp_body).unwrap();
        if !displays.displays.is_empty() {
            break;
        }
        if std::time::Instant::now() > deadline {
            panic!("visitor never received TYPE_SCREEN_DISPLAYS from host");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let text_req = serde_json::json!({
        "events": [
            { "kind": "text", "text": "你好\r\n世界" }
        ]
    })
    .to_string();
    let (in_st, _, in_body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/input",
        Some(&text_req),
    )
    .await;
    assert_eq!(in_st, 200, "{}", String::from_utf8_lossy(&in_body));

    let expected = vec![
        '你' as u32,
        '好' as u32,
        '\n' as u32,
        '世' as u32,
        '界' as u32,
    ];
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while host.input_sink_snapshot().unicode_chars != expected {
        if std::time::Instant::now() > deadline {
            panic!(
                "host did not receive normalized Unicode sequence: {:?}",
                host.input_sink_snapshot().unicode_chars
            );
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let _ = visitor.remote_session_stop("m6_21 done").await;
    wait_session_gone(&host, Duration::from_secs(5)).await;
    host.shutdown();
    visitor.shutdown();
}

async fn pair_mobile_client_with_desktop(
    desktop: &Node,
    mobile_id: tetherly_crypto::Identity,
    caps: Vec<String>,
) -> (
    tetherly_net::session::ActiveSession,
    Arc<std::sync::Mutex<tetherly_core::MemoryTrustStore>>,
) {
    let pin_digits = tetherly_core::pin::parse_pin("25170394").expect("parse pin");
    desktop.set_pin(pin_digits);
    let trust = Arc::new(std::sync::Mutex::new(
        tetherly_core::MemoryTrustStore::default(),
    ));
    let addr = SocketAddr::from(([127, 0, 0, 1], desktop.control_port()));
    let stream = TcpStream::connect(addr).await.expect("connect 45717");
    let cfg = SessionConfig {
        identity: mobile_id,
        name: "Pixel-Phone".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: Some(pin_digits),
        pin_created_ms: tetherly_core::ports::SystemClock.unix_ms(),
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        is_relayed: false,
        caps: Some(caps),
    };
    use tetherly_core::ports::Clock;
    let _ = cfg.clock.unix_ms();
    let sess = dial_session(stream, addr, &cfg).await.expect("pair 45717");
    (sess, trust)
}

#[tokio::test(flavor = "multi_thread")]
async fn m7_1_mobile_reverse_push_mirror_streams_h264_and_receives_control() {
    let (da, _ga) = temp_dir("m7-1-desktop");
    let desktop = Node::start(cfg(da, "desktop", None)).unwrap();
    desktop.spawn_listeners().await.unwrap();

    let mobile_id = tetherly_crypto::Identity::from_secrets([0x41; 32], [0x42; 32]);
    let mobile_dev_id = mobile_id.device_id().clone();
    let caps = vec![
        "notify".into(),
        "screen".into(),
        "screencodecs=h264".into(),
        "input".into(),
        tetherly_core::input_units_cap(),
        tetherly_core::INPUT_UNICODE_CAP.into(),
        tetherly_core::INPUT_TOUCH_CAP.into(),
        tetherly_core::MOBILE_ACTIONS_CAP.into(),
        tetherly_core::REVERSE_MIRROR_CAP.into(),
    ];
    let (mut ctrl_sess, trust) =
        pair_mobile_client_with_desktop(&desktop, mobile_id.clone(), caps).await;
    wait_live(&desktop, Duration::from_secs(5)).await;

    // 1. Phone requests PushMirror on 45717.
    let sid = "rs-mobile-push-1";
    let req = tetherly_core::RemoteSessionRequestFrame {
        session_id: sid.into(),
        client_device_id: mobile_dev_id.to_string(),
        reason: tetherly_core::RemoteSessionReason::UserInitiated,
        timestamp_ms: 1000,
        direction: Some(tetherly_core::RemoteSessionDirection::PushMirror),
        allow_control: Some(true),
        screen_width: Some(1080),
        screen_height: Some(2400),
        keymap_profile: Some("identity".into()),
    };
    ctrl_sess
        .send_bounded(req.to_frame().unwrap())
        .await
        .unwrap();

    let resp = loop {
        let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
            .await
            .expect("resp timeout")
            .expect("resp frame");
        if f.ty == tetherly_core::frame::TYPE_REMOTE_SESSION_RESP {
            break tetherly_core::RemoteSessionRespFrame::from_frame(&f).unwrap();
        }
    };
    assert!(resp.accepted, "push mirror must be accepted");
    assert_eq!(resp.session_id, sid);

    // 2. Phone dials 45720 with screenrole=source + session=<sid>.
    let scr_addr = SocketAddr::from(([127, 0, 0, 1], desktop.screen_port()));
    let scr_stream = TcpStream::connect(scr_addr).await.unwrap();
    let scr_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-Phone".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: true,
        is_relayed: false,
        caps: Some(vec![
            "screen".into(),
            "screencodecs=h264".into(),
            tetherly_core::SCREEN_ROLE_SOURCE_CAP.into(),
            tetherly_core::session_cap(sid),
        ]),
    };
    let mut scr_sess = dial_session(scr_stream, scr_addr, &scr_cfg)
        .await
        .expect("reverse 45720 connect");

    // 3. Phone dials 45719 with inputrole=target + session=<sid>.
    let inp_addr = SocketAddr::from(([127, 0, 0, 1], desktop.input_port()));
    let inp_stream = TcpStream::connect(inp_addr).await.unwrap();
    let inp_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-Phone".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: false,
        is_relayed: false,
        caps: Some(vec![
            "input".into(),
            tetherly_core::input_units_cap(),
            tetherly_core::INPUT_UNICODE_CAP.into(),
            tetherly_core::INPUT_TOUCH_CAP.into(),
            tetherly_core::MOBILE_ACTIONS_CAP.into(),
            tetherly_core::INPUT_ROLE_TARGET_CAP.into(),
            tetherly_core::session_cap(sid),
        ]),
    };
    let mut inp_sess = dial_session(inp_stream, inp_addr, &inp_cfg)
        .await
        .expect("reverse 45719 connect");

    wait_session_controlling(&desktop, Duration::from_secs(5)).await;

    // Arm WebCodecs H.264 consumer on desktop, then push Annex-B IDR from phone.
    let desk_h264 = desktop.clone_handle();
    let h264_waiter = tokio::spawn(async move {
        desk_h264
            .wait_screen_h264_chunk(0, Duration::from_secs(3))
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let annex_b = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xE0, 0x1F, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR
    ];
    let rect = tetherly_core::ScreenRect::new(0, 0, 1080, 2400).unwrap();
    let sf = tetherly_core::ScreenFrame {
        seq: 1,
        rect,
        format: tetherly_core::PixelFormat::Rgba8,
        codec_tag: tetherly_core::SCREEN_COMPRESS_H264,
        stride: 0,
        bytes: annex_b.clone(),
    };
    for f in sf.to_frames().unwrap() {
        scr_sess.send_bounded(f).await.unwrap();
    }

    let got_chunk = h264_waiter
        .await
        .unwrap()
        .expect("desktop must receive phone H.264 chunk");
    assert!(got_chunk.len() > 36);
    assert_eq!(&got_chunk[36..], annex_b.as_slice());

    // Desktop sends Touch + DeviceAction back to phone over 45719.
    desktop
        .remote_session_send_touch(0, tetherly_core::TOUCH_ACTION_DOWN, 5400, 1200, 65535)
        .unwrap();
    desktop
        .remote_session_send_device_action(tetherly_core::DEVICE_ACTION_BACK)
        .unwrap();

    let mut saw_touch = false;
    let mut saw_action = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while (!saw_touch || !saw_action) && std::time::Instant::now() < deadline {
        if let Ok(Ok(f)) =
            tokio::time::timeout(Duration::from_millis(200), inp_sess.recv_inner()).await
        {
            if let Ok(ev) = tetherly_core::InputEvent::from_frame(&f) {
                match ev.kind {
                    tetherly_core::InputKind::Touch {
                        pointer_id: 0,
                        action: 0,
                        x: 5400,
                        y: 1200,
                        ..
                    } => saw_touch = true,
                    tetherly_core::InputKind::DeviceAction { action: 1 } => saw_action = true,
                    _ => {}
                }
            }
        }
    }
    assert!(saw_touch, "phone must receive Touch event from desktop");
    assert!(saw_action, "phone must receive DeviceAction from desktop");

    desktop.remote_session_stop("m7_1 done").await.unwrap();
    desktop.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m7_2_unauthorized_reverse_screen_and_input_roles_rejected() {
    let (da, _ga) = temp_dir("m7-2-desktop");
    let desktop = Node::start(cfg(da, "desktop", None)).unwrap();
    desktop.spawn_listeners().await.unwrap();

    let mobile_id = tetherly_crypto::Identity::from_secrets([0x51; 32], [0x52; 32]);
    let (_ctrl_sess, trust) =
        pair_mobile_client_with_desktop(&desktop, mobile_id.clone(), vec!["notify".into()]).await;
    wait_live(&desktop, Duration::from_secs(5)).await;

    // Attempt reverse 45720 WITHOUT negotiating PushMirror/PullMirror first.
    let scr_addr = SocketAddr::from(([127, 0, 0, 1], desktop.screen_port()));
    let scr_stream = TcpStream::connect(scr_addr).await.unwrap();
    let scr_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Rogue-Phone".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: true,
        is_relayed: false,
        caps: Some(vec![
            "screen".into(),
            tetherly_core::SCREEN_ROLE_SOURCE_CAP.into(),
            tetherly_core::session_cap("forged-sid"),
        ]),
    };
    let mut scr_sess = dial_session(scr_stream, scr_addr, &scr_cfg).await.unwrap();
    // Server must close the connection cleanly without attaching viewer!
    let closed = tokio::time::timeout(Duration::from_secs(2), scr_sess.recv_inner()).await;
    assert!(
        matches!(closed, Ok(Err(_))),
        "unauthorized screenrole=source must be dropped by server: {closed:?}"
    );
    assert!(desktop.remote_session_status().is_none());

    // Attempt reverse 45719 WITHOUT authorization.
    let inp_addr = SocketAddr::from(([127, 0, 0, 1], desktop.input_port()));
    let inp_stream = TcpStream::connect(inp_addr).await.unwrap();
    let inp_cfg = SessionConfig {
        identity: mobile_id,
        name: "Rogue-Phone".into(),
        platform: "android".into(),
        trust,
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: false,
        is_relayed: false,
        caps: Some(vec![
            "input".into(),
            tetherly_core::INPUT_ROLE_TARGET_CAP.into(),
            tetherly_core::session_cap("forged-sid"),
        ]),
    };
    let mut inp_sess = dial_session(inp_stream, inp_addr, &inp_cfg).await.unwrap();
    let inp_closed = tokio::time::timeout(Duration::from_secs(2), inp_sess.recv_inner()).await;
    assert!(
        matches!(inp_closed, Ok(Err(_))),
        "unauthorized inputrole=target must be dropped by server: {inp_closed:?}"
    );

    desktop.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m7_3_mobile_pull_mirror_from_desktop_initiates_reverse_attach() {
    let (da, _ga) = temp_dir("m7-3-desktop");
    let desktop = Node::start(cfg(da, "desktop", None)).unwrap();
    desktop.spawn_listeners().await.unwrap();

    let mobile_id = tetherly_crypto::Identity::from_secrets([0x61; 32], [0x62; 32]);
    let mobile_dev_id = mobile_id.device_id().clone();
    let caps = vec![
        "notify".into(),
        "screen".into(),
        "screencodecs=h264".into(),
        "input".into(),
        tetherly_core::input_units_cap(),
        tetherly_core::REVERSE_MIRROR_CAP.into(),
    ];
    let (mut ctrl_sess, trust) =
        pair_mobile_client_with_desktop(&desktop, mobile_id.clone(), caps).await;
    wait_live(&desktop, Duration::from_secs(5)).await;

    let desk_scr_port = desktop.screen_port();
    let desk_inp_port = desktop.input_port();
    let mobile_task = tokio::spawn(async move {
        let req = loop {
            let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
                .await
                .unwrap()
                .unwrap();
            if f.ty == tetherly_core::frame::TYPE_REMOTE_SESSION_REQUEST {
                break tetherly_core::RemoteSessionRequestFrame::from_frame(&f).unwrap();
            }
        };
        assert_eq!(
            req.effective_direction(),
            tetherly_core::RemoteSessionDirection::PullMirror
        );

        let resp = tetherly_core::RemoteSessionRespFrame {
            session_id: req.session_id.clone(),
            accepted: true,
            reject_reason: None,
            screen_width: 1080,
            screen_height: 2400,
            keymap_profile: Some("identity".into()),
            timestamp_ms: 2000,
        };
        ctrl_sess
            .send_bounded(resp.to_frame().unwrap())
            .await
            .unwrap();

        let scr_addr = SocketAddr::from(([127, 0, 0, 1], desk_scr_port));
        let scr_stream = TcpStream::connect(scr_addr).await.unwrap();
        let scr_cfg = SessionConfig {
            identity: mobile_id.clone(),
            name: "Pixel-Phone".into(),
            platform: "android".into(),
            trust: Arc::clone(&trust),
            lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
            tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
            pin: None,
            pin_created_ms: 0,
            clock: Arc::new(tetherly_core::ports::SystemClock),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hello_override: None,
            resume_only: true,
            screen_only: true,
            is_relayed: false,
            caps: Some(vec![
                "screen".into(),
                "screencodecs=h264".into(),
                tetherly_core::SCREEN_ROLE_SOURCE_CAP.into(),
                tetherly_core::session_cap(&req.session_id),
            ]),
        };
        let mut scr_sess = dial_session(scr_stream, scr_addr, &scr_cfg).await.unwrap();

        let inp_addr = SocketAddr::from(([127, 0, 0, 1], desk_inp_port));
        let inp_stream = TcpStream::connect(inp_addr).await.unwrap();
        let inp_cfg = SessionConfig {
            identity: mobile_id,
            name: "Pixel-Phone".into(),
            platform: "android".into(),
            trust,
            lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
            tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
            pin: None,
            pin_created_ms: 0,
            clock: Arc::new(tetherly_core::ports::SystemClock),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hello_override: None,
            resume_only: true,
            screen_only: false,
            is_relayed: false,
            caps: Some(vec![
                "input".into(),
                tetherly_core::input_units_cap(),
                tetherly_core::INPUT_ROLE_TARGET_CAP.into(),
                tetherly_core::session_cap(&req.session_id),
            ]),
        };
        let mut inp_sess = dial_session(inp_stream, inp_addr, &inp_cfg).await.unwrap();

        // Keep channels alive until desktop finishes start + stop.
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                tokio::select! {
                    _ = scr_sess.recv_inner() => {}
                    r = inp_sess.recv_inner() => {
                        if r.is_err() { break; }
                    }
                    r = ctrl_sess.recv_inner() => {
                        if let Ok(f) = r {
                            if f.ty == tetherly_core::frame::TYPE_REMOTE_SESSION_CLOSE {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
        })
        .await;
    });

    let rep = desktop
        .remote_session_start_with_options(
            &mobile_dev_id.to_string(),
            tetherly_core::RemoteSessionReason::UserInitiated,
            true,
            Some("smooth"),
        )
        .await
        .expect("desktop pull mirror start");
    assert!(rep.ok);
    assert_eq!(rep.screen_width, Some(1080));
    assert_eq!(rep.screen_height, Some(2400));

    desktop.remote_session_stop("m7_3 done").await.unwrap();
    let _ = mobile_task.await;
    desktop.shutdown();
}

#[test]
fn m7_4_android_auto_keymap_stays_identity() {
    let pol = tetherly_node::store::InputTunnelPolicy {
        keymap: Some("auto".to_string()),
        ..Default::default()
    };
    assert_eq!(
        pol.resolved_keymap_profile(Some("android")),
        tetherly_core::KeyMapProfile::identity()
    );
    assert_eq!(
        pol.resolved_keymap_profile(Some("ios")),
        tetherly_core::KeyMapProfile::identity()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn m7_5_v1_http_mobile_touch_device_action_and_pin_pair_uri() {
    let (da, _ga) = temp_dir("m7-5-desktop");
    let desktop = Node::start(cfg(da, "desktop", None)).unwrap();
    desktop.spawn_listeners().await.unwrap();

    let ui_port = tetherly_node::uihttp::bind_and_spawn(desktop.clone_handle(), 0)
        .await
        .unwrap();
    let client_token = tetherly_node::apitoken::read_client(desktop.data_dir())
        .expect("client.token must be minted beside uihttp");

    // 1. POST /api/v1/pairing/pin/rotate & GET /api/v1/pairing/pin expose port, addrs, and pair_uri.
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/pairing/pin/rotate",
        Some("{}"),
    )
    .await;
    assert_eq!(st, 201, "{}", String::from_utf8_lossy(&body));
    let rotated: tetherly_api::PinGrant = serde_json::from_slice(&body).unwrap();
    assert_eq!(rotated.port, Some(desktop.control_port()));
    let rotated_addrs = rotated.addrs.as_ref().expect("addrs must be present");
    if !rotated_addrs.is_empty() {
        let uri = rotated
            .pair_uri
            .as_deref()
            .expect("pair_uri must be present when non-loopback IPs exist");
        assert!(uri.starts_with("tetherly://pair?addrs="), "uri={uri}");
        assert!(
            uri.contains(&format!("&port={}", desktop.control_port())),
            "uri={uri}"
        );
        assert!(uri.contains("&pin="), "uri={uri}");
        assert!(uri.contains("&name="), "uri={uri}");
    } else {
        assert!(rotated.pair_uri.is_none());
    }

    let (st, _, body) =
        v1_raw_http(ui_port, &client_token, "GET", "/api/v1/pairing/pin", None).await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let fetched: tetherly_api::PinGrant = serde_json::from_slice(&body).unwrap();
    assert_eq!(fetched.pin, rotated.pin);
    assert_eq!(fetched.port, rotated.port);
    assert_eq!(fetched.addrs, rotated.addrs);
    assert_eq!(fetched.pair_uri, rotated.pair_uri);

    // 2. Pair Android phone and establish PushMirror session.
    let mobile_id = tetherly_crypto::Identity::from_secrets([0x71; 32], [0x72; 32]);
    let mobile_dev_id = mobile_id.device_id().clone();
    let caps = vec![
        "notify".into(),
        "screen".into(),
        "screencodecs=h264".into(),
        "input".into(),
        tetherly_core::input_units_cap(),
        tetherly_core::INPUT_UNICODE_CAP.into(),
        tetherly_core::INPUT_TOUCH_CAP.into(),
        tetherly_core::MOBILE_ACTIONS_CAP.into(),
        tetherly_core::REVERSE_MIRROR_CAP.into(),
    ];
    let (mut ctrl_sess, trust) =
        pair_mobile_client_with_desktop(&desktop, mobile_id.clone(), caps).await;
    wait_live(&desktop, Duration::from_secs(5)).await;

    let sid = "rs-mobile-push-http-1";
    let req = tetherly_core::RemoteSessionRequestFrame {
        session_id: sid.into(),
        client_device_id: mobile_dev_id.to_string(),
        reason: tetherly_core::RemoteSessionReason::UserInitiated,
        timestamp_ms: 1000,
        direction: Some(tetherly_core::RemoteSessionDirection::PushMirror),
        allow_control: Some(true),
        screen_width: Some(1080),
        screen_height: Some(2400),
        keymap_profile: Some("identity".into()),
    };
    ctrl_sess
        .send_bounded(req.to_frame().unwrap())
        .await
        .unwrap();

    let resp = loop {
        let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
            .await
            .expect("resp timeout")
            .expect("resp frame");
        if f.ty == tetherly_core::frame::TYPE_REMOTE_SESSION_RESP {
            break tetherly_core::RemoteSessionRespFrame::from_frame(&f).unwrap();
        }
    };
    assert!(resp.accepted);

    let scr_addr = SocketAddr::from(([127, 0, 0, 1], desktop.screen_port()));
    let scr_stream = TcpStream::connect(scr_addr).await.unwrap();
    let scr_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-Phone".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: true,
        is_relayed: false,
        caps: Some(vec![
            "screen".into(),
            "screencodecs=h264".into(),
            tetherly_core::SCREEN_ROLE_SOURCE_CAP.into(),
            tetherly_core::session_cap(sid),
        ]),
    };
    let _scr_sess = dial_session(scr_stream, scr_addr, &scr_cfg)
        .await
        .expect("reverse 45720 connect");

    let inp_addr = SocketAddr::from(([127, 0, 0, 1], desktop.input_port()));
    let inp_stream = TcpStream::connect(inp_addr).await.unwrap();
    let inp_cfg = SessionConfig {
        identity: mobile_id,
        name: "Pixel-Phone".into(),
        platform: "android".into(),
        trust,
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: false,
        is_relayed: false,
        caps: Some(vec![
            "input".into(),
            tetherly_core::input_units_cap(),
            tetherly_core::INPUT_UNICODE_CAP.into(),
            tetherly_core::INPUT_TOUCH_CAP.into(),
            tetherly_core::MOBILE_ACTIONS_CAP.into(),
            tetherly_core::INPUT_ROLE_TARGET_CAP.into(),
            tetherly_core::session_cap(sid),
        ]),
    };
    let mut inp_sess = dial_session(inp_stream, inp_addr, &inp_cfg)
        .await
        .expect("reverse 45719 connect");

    wait_session_controlling(&desktop, Duration::from_secs(5)).await;

    // 3. GET /api/v1/remote/session exposes push_mirror metadata.
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/remote/session",
        None,
    )
    .await;
    assert_eq!(st, 200);
    let status: tetherly_api::RemoteSessionStatus = serde_json::from_slice(&body).unwrap();
    assert!(status.active);
    assert_eq!(status.direction.as_deref(), Some("push_mirror"));
    assert_eq!(status.allow_control, Some(true));
    assert_eq!(status.peer_platform.as_deref(), Some("android"));
    assert_eq!(status.screen_width, Some(1080));
    assert_eq!(status.screen_height, Some(2400));

    // 4. Invalid touch.action (>3) or device_action (0 or 12) returns HTTP 400.
    for bad_body in [
        r#"{"events":[{"kind":"touch","pointer_id":0,"action":4,"x":100,"y":100}]}"#,
        r#"{"events":[{"kind":"device_action","action":0}]}"#,
        r#"{"events":[{"kind":"device_action","action":12}]}"#,
    ] {
        let (st, _, resp_body) = v1_raw_http(
            ui_port,
            &client_token,
            "POST",
            "/api/v1/remote/session/input",
            Some(bad_body),
        )
        .await;
        assert_eq!(
            st,
            400,
            "expected 400 for {bad_body}, got {st}: {}",
            String::from_utf8_lossy(&resp_body)
        );
    }

    // 5. Valid touch & device_action items over HTTP deliver InputKind::Touch & DeviceAction.
    let valid_input = serde_json::json!({
        "events": [
            { "kind": "touch", "pointer_id": 0, "action": 0, "x": 5400, "y": 1200 },
            { "kind": "touch", "pointer_id": 0, "action": 2, "x": 5400, "y": 1200 },
            { "kind": "device_action", "action": 1 }
        ]
    })
    .to_string();
    let (st, _, body) = v1_raw_http(
        ui_port,
        &client_token,
        "POST",
        "/api/v1/remote/session/input",
        Some(&valid_input),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let in_rep: tetherly_api::RemoteSessionInputReport = serde_json::from_slice(&body).unwrap();
    assert!(in_rep.ok);
    assert_eq!(in_rep.sent, 3);

    let mut saw_down = false;
    let mut saw_up = false;
    let mut saw_action = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while (!saw_down || !saw_up || !saw_action) && std::time::Instant::now() < deadline {
        if let Ok(Ok(f)) =
            tokio::time::timeout(Duration::from_millis(200), inp_sess.recv_inner()).await
        {
            if let Ok(ev) = tetherly_core::InputEvent::from_frame(&f) {
                match ev.kind {
                    tetherly_core::InputKind::Touch {
                        pointer_id: 0,
                        action: 0,
                        x: 5400,
                        y: 1200,
                        pressure: 65535,
                    } => saw_down = true,
                    tetherly_core::InputKind::Touch {
                        pointer_id: 0,
                        action: 2,
                        x: 5400,
                        y: 1200,
                        pressure: 0,
                    } => saw_up = true,
                    tetherly_core::InputKind::DeviceAction { action: 1 } => saw_action = true,
                    _ => {}
                }
            }
        }
    }
    assert!(
        saw_down,
        "phone must receive Touch DOWN with default pressure 65535"
    );
    assert!(
        saw_up,
        "phone must receive Touch UP with default pressure 0"
    );
    assert!(saw_action, "phone must receive DeviceAction Back");

    desktop.remote_session_stop("m7_5 done").await.unwrap();
    desktop.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m8_1_relay_full_duplex_mobile_mirror_and_remote_control() {
    // 1. Spin up a local blind TCP relay server.
    let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap().to_string();
    let (relay_stop_tx, relay_stop_rx) = tokio::sync::watch::channel(false);
    let relay_task = tokio::spawn(async move {
        let cfg = tetherly_net::relay::RelayServerConfig {
            token: Some("m8-secret".into()),
            ..Default::default()
        };
        let _ = tetherly_net::relay::run_relay_server(relay_listener, cfg, relay_stop_rx).await;
    });

    // 2. Start desktop Node configured with the relay (never dialed directly by mobile).
    let (da, _ga) = temp_dir("m8-1-desktop");
    let mut desktop_cfg = cfg(da, "desktop-relay", None);
    desktop_cfg.relay = tetherly_node::store::RelayConfig {
        enabled: true,
        addr: Some(relay_addr.clone()),
        token: Some("m8-secret".into()),
    };
    let desktop = Node::start(desktop_cfg).unwrap();
    desktop.spawn_listeners().await.unwrap();
    let desktop_id = desktop.identity().device_id().to_string();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !desktop.relay_status_v1().connected && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(desktop.relay_status_v1().connected);

    // 3. Pair mobile phone strictly via TRLY1 relay Control channel.
    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    desktop.set_pin(pin);
    let mobile_id = tetherly_crypto::Identity::from_secrets([0x81; 32], [0x82; 32]);
    let trust = Arc::new(std::sync::Mutex::new(
        tetherly_core::MemoryTrustStore::default(),
    ));
    let (ctrl_stream, ctrl_peer_addr) = tetherly_net::relay::relay_dial(
        &relay_addr,
        &desktop_id,
        tetherly_net::relay::RelayChannel::Control,
        Some("m8-secret"),
        Duration::from_secs(5),
    )
    .await
    .expect("relay control dial");
    let ctrl_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-Relay".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: Some(pin),
        pin_created_ms: tetherly_core::Clock::unix_ms(&tetherly_core::ports::SystemClock),
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        is_relayed: false,
        caps: Some(vec![
            "notify".into(),
            "screen".into(),
            "screencodecs=h264".into(),
            "input".into(),
            tetherly_core::input_units_cap(),
            tetherly_core::INPUT_TOUCH_CAP.into(),
            tetherly_core::MOBILE_ACTIONS_CAP.into(),
            tetherly_core::REVERSE_MIRROR_CAP.into(),
        ]),
    };
    let mut ctrl_sess = dial_session(ctrl_stream, ctrl_peer_addr, &ctrl_cfg)
        .await
        .expect("pair via relay");
    wait_live(&desktop, Duration::from_secs(5)).await;

    let peers = desktop.live_peers();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].path, tetherly_core::PathKind::Relay);
    // Critical: relayed inbound must NEVER pollute routes.json with relay server IP.
    assert!(
        desktop.routes().is_empty(),
        "relayed control session must not persist relay IP in routes.json: {:?}",
        desktop.routes()
    );

    // 4. PushMirror signaling + relayed 45720 Screen + relayed 45719 Input.
    let sid = "rs-relay-push-1";
    let req = tetherly_core::RemoteSessionRequestFrame {
        session_id: sid.into(),
        client_device_id: mobile_id.device_id().to_string(),
        reason: tetherly_core::RemoteSessionReason::UserInitiated,
        timestamp_ms: 1000,
        direction: Some(tetherly_core::RemoteSessionDirection::PushMirror),
        allow_control: Some(true),
        screen_width: Some(1080),
        screen_height: Some(2400),
        keymap_profile: Some("identity".into()),
    };
    ctrl_sess
        .send_bounded(req.to_frame().unwrap())
        .await
        .unwrap();
    let resp = loop {
        let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
            .await
            .unwrap()
            .unwrap();
        if f.ty == tetherly_core::frame::TYPE_REMOTE_SESSION_RESP {
            break tetherly_core::RemoteSessionRespFrame::from_frame(&f).unwrap();
        }
    };
    assert!(resp.accepted);

    let (scr_stream, scr_addr) = tetherly_net::relay::relay_dial(
        &relay_addr,
        &desktop_id,
        tetherly_net::relay::RelayChannel::Screen,
        Some("m8-secret"),
        Duration::from_secs(5),
    )
    .await
    .expect("relay screen dial");
    let scr_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-Relay".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: true,
        is_relayed: false,
        caps: Some(vec![
            "screen".into(),
            "screencodecs=h264".into(),
            tetherly_core::SCREEN_ROLE_SOURCE_CAP.into(),
            tetherly_core::session_cap(sid),
        ]),
    };
    let mut scr_sess = dial_session(scr_stream, scr_addr, &scr_cfg).await.unwrap();

    let (inp_stream, inp_addr) = tetherly_net::relay::relay_dial(
        &relay_addr,
        &desktop_id,
        tetherly_net::relay::RelayChannel::Input,
        Some("m8-secret"),
        Duration::from_secs(5),
    )
    .await
    .expect("relay input dial");
    let inp_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-Relay".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: None,
        pin_created_ms: 0,
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: true,
        screen_only: false,
        is_relayed: false,
        caps: Some(vec![
            "input".into(),
            tetherly_core::input_units_cap(),
            tetherly_core::INPUT_TOUCH_CAP.into(),
            tetherly_core::MOBILE_ACTIONS_CAP.into(),
            tetherly_core::INPUT_ROLE_TARGET_CAP.into(),
            tetherly_core::session_cap(sid),
        ]),
    };
    let mut inp_sess = dial_session(inp_stream, inp_addr, &inp_cfg).await.unwrap();

    // Verify phone pushes H.264 IDR over relay -> desktop viewer receives it, and desktop sends DeviceAction back.
    let desk_h264 = desktop.clone_handle();
    let h264_wait = tokio::spawn(async move {
        desk_h264
            .wait_screen_h264_chunk(0, Duration::from_secs(5))
            .await
    });
    let annex_b = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, 0, 0, 0, 1, 0x65, 0x88,
    ];
    let rect = tetherly_core::ScreenRect::new(0, 0, 1080, 2400).unwrap();
    let sf = tetherly_core::ScreenFrame {
        seq: 1,
        rect,
        format: tetherly_core::PixelFormat::Rgba8,
        codec_tag: tetherly_core::SCREEN_COMPRESS_H264,
        stride: 0,
        bytes: annex_b.clone(),
    };
    for f in sf.to_frames().unwrap() {
        scr_sess.send_bounded(f).await.unwrap();
    }
    let chunk = h264_wait.await.unwrap().expect("relayed h264 chunk");
    assert_eq!(&chunk[36..], annex_b.as_slice());

    // Screen and input are separate relay streams. Receiving H.264 only proves
    // the screen attach; wait until the input attach has completed its initial
    // Enter before sending a controller action.
    let attach_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = desktop.remote_session_status_v1();
        if status.session_id.as_deref() == Some(sid) && status.phase == "controlling" {
            break;
        }
        assert!(
            std::time::Instant::now() < attach_deadline,
            "relay input attach did not reach controlling: {status:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    desktop
        .remote_session_send_device_action(tetherly_core::DEVICE_ACTION_HOME)
        .unwrap();
    let mut got_home = false;
    let dl = std::time::Instant::now() + Duration::from_secs(3);
    while !got_home && std::time::Instant::now() < dl {
        if let Ok(Ok(f)) =
            tokio::time::timeout(Duration::from_millis(200), inp_sess.recv_inner()).await
        {
            if let Ok(ev) = tetherly_core::InputEvent::from_frame(&f) {
                if matches!(
                    ev.kind,
                    tetherly_core::InputKind::DeviceAction {
                        action: tetherly_core::DEVICE_ACTION_HOME
                    }
                ) {
                    got_home = true;
                }
            }
        }
    }
    assert!(got_home, "relayed phone must receive DeviceAction HOME");
    let relay_st = desktop.relay_status_v1();
    assert!(
        relay_st.enabled
            && relay_st.connected
            && relay_st.has_token
            && relay_st.last_error.is_none(),
        "unexpected relay status: {relay_st:?}"
    );

    desktop.remote_session_stop("m8_1 done").await.unwrap();
    desktop.shutdown();
    let _ = relay_stop_tx.send(true);
    let _ = relay_task.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn m8_2_airplay_reopen_lifecycle_and_idr_cache() {
    let (da, _ga) = temp_dir("m8-2-desktop");
    let mut desktop_cfg = cfg(da, "desktop-airplay-e2e", None);
    desktop_cfg.screen_codec_h264 = true;
    let desktop = Node::start(desktop_cfg).unwrap();
    desktop.spawn_listeners().await.unwrap();

    // 1. Strict AirPlay binary override validation rejects arbitrary executables.
    let err = desktop
        .airplay_start_v1(None, Some("/bin/sh".into()))
        .await
        .expect_err("arbitrary binary override must be rejected");
    assert!(
        err.to_string().contains("uxplay"),
        "unexpected error: {err}"
    );
    let err_win = desktop
        .airplay_start_v1(None, Some(r"C:\Windows\System32\cmd.exe".into()))
        .await
        .expect_err("cmd.exe override must be rejected");
    assert!(
        err_win.to_string().contains("uxplay"),
        "unexpected error: {err_win}"
    );

    // 2. Pair a mobile peer with PushMirror + H.264 stream to exercise >60-frame IDR cache & reopen.
    let pin = tetherly_core::pin::parse_pin("51920481").unwrap();
    desktop.set_pin(pin);
    let mobile_id = tetherly_crypto::Identity::from_secrets([0x83; 32], [0x84; 32]);
    let trust = Arc::new(std::sync::Mutex::new(
        tetherly_core::MemoryTrustStore::default(),
    ));
    let mut ctrl_sess = dial_session(
        TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], desktop.control_port())))
            .await
            .unwrap(),
        SocketAddr::from(([127, 0, 0, 1], desktop.control_port())),
        &SessionConfig {
            identity: mobile_id.clone(),
            name: "iPhone-AirPlay-Sim".into(),
            platform: "ios".into(),
            trust: Arc::clone(&trust),
            lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
            tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
            pin: Some(pin),
            pin_created_ms: tetherly_core::Clock::unix_ms(&tetherly_core::ports::SystemClock),
            clock: Arc::new(tetherly_core::ports::SystemClock),
            handshake_timeout: HANDSHAKE_TIMEOUT,
            hello_override: None,
            resume_only: false,
            screen_only: false,
            is_relayed: false,
            caps: Some(vec![
                "screen".into(),
                "screencodecs=h264".into(),
                tetherly_core::REVERSE_MIRROR_CAP.into(),
            ]),
        },
    )
    .await
    .unwrap();
    wait_live(&desktop, Duration::from_secs(5)).await;

    async fn open_push_session(
        sid: &str,
        ctrl_sess: &mut tetherly_net::session::ActiveSession,
        mobile_id: &tetherly_crypto::Identity,
        trust: &Arc<std::sync::Mutex<tetherly_core::MemoryTrustStore>>,
        scr_port: u16,
    ) -> tetherly_net::session::ActiveSession {
        let req = tetherly_core::RemoteSessionRequestFrame {
            session_id: sid.to_string(),
            client_device_id: mobile_id.device_id().to_string(),
            reason: tetherly_core::RemoteSessionReason::UserInitiated,
            timestamp_ms: 1000,
            direction: Some(tetherly_core::RemoteSessionDirection::PushMirror),
            allow_control: Some(false),
            screen_width: Some(1170),
            screen_height: Some(2532),
            keymap_profile: None,
        };
        ctrl_sess
            .send_bounded(req.to_frame().unwrap())
            .await
            .unwrap();
        loop {
            let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
                .await
                .unwrap()
                .unwrap();
            if f.ty == tetherly_core::frame::TYPE_REMOTE_SESSION_RESP {
                let resp = tetherly_core::RemoteSessionRespFrame::from_frame(&f).unwrap();
                assert!(resp.accepted);
                break;
            }
        }
        dial_session(
            TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], scr_port)))
                .await
                .unwrap(),
            SocketAddr::from(([127, 0, 0, 1], scr_port)),
            &SessionConfig {
                identity: mobile_id.clone(),
                name: "iPhone-AirPlay-Sim".into(),
                platform: "ios".into(),
                trust: Arc::clone(trust),
                lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
                tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
                pin: None,
                pin_created_ms: 0,
                clock: Arc::new(tetherly_core::ports::SystemClock),
                handshake_timeout: HANDSHAKE_TIMEOUT,
                hello_override: None,
                resume_only: true,
                screen_only: true,
                is_relayed: false,
                caps: Some(vec![
                    "screen".into(),
                    "screencodecs=h264".into(),
                    tetherly_core::SCREEN_ROLE_SOURCE_CAP.into(),
                    tetherly_core::session_cap(sid),
                ]),
            },
        )
        .await
        .unwrap()
    }

    async fn send_h264(sess: &mut tetherly_net::session::ActiveSession, seq: u64, bytes: Vec<u8>) {
        let rect = tetherly_core::ScreenRect::new(0, 0, 1170, 2532).unwrap();
        let sf = tetherly_core::ScreenFrame {
            seq,
            rect,
            format: tetherly_core::PixelFormat::Rgba8,
            codec_tag: tetherly_core::SCREEN_COMPRESS_H264,
            stride: 0,
            bytes,
        };
        for f in sf.to_frames().unwrap() {
            sess.send_bounded(f).await.unwrap();
        }
    }

    let mut scr_sess = open_push_session(
        "rs-m8-2-first",
        &mut ctrl_sess,
        &mobile_id,
        &trust,
        desktop.screen_port(),
    )
    .await;

    // Prime WebCodecs pass-through consumer (simulating initial mirror window attach).
    assert!(desktop
        .wait_screen_h264_chunk(0, Duration::from_millis(10))
        .await
        .is_none());

    // Push 1 IDR followed by 65 P-frames (>60-frame FIFO ring capacity) while viewer
    // stops draining (simulating close before reopen).
    let idr_1 = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, 0, 0, 0, 1, 0x65, 0x88,
    ];
    send_h264(&mut scr_sess, 1, idr_1.clone()).await;
    for seq in 2..=66u64 {
        send_h264(&mut scr_sess, seq, vec![0, 0, 0, 1, 0x41, seq as u8]).await;
    }

    let dl = std::time::Instant::now() + Duration::from_secs(5);
    while desktop.screen_rx_stats().received < 66 && std::time::Instant::now() < dl {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(desktop.screen_rx_stats().received >= 66);

    // Cold viewer attaches with after_gen=0 after >60 frames -> immediately gets cached IDR!
    let cached_chunk = desktop
        .wait_screen_h264_chunk(0, Duration::from_secs(2))
        .await
        .expect("cold viewer must receive cached IDR after ring overflow");
    let cached_flags = u32::from_le_bytes(cached_chunk[24..28].try_into().unwrap());
    assert_eq!(cached_flags & 1, 1, "cached chunk must be marked IDR");
    assert_eq!(&cached_chunk[36..], idr_1.as_slice());

    // Stop session -> clears viewer frame buffers & IDR cache cleanly before reopen.
    drop(scr_sess);
    desktop.remote_session_stop("m8_2 reopen").await.unwrap();
    assert!(
        desktop
            .wait_screen_h264_chunk(0, Duration::from_millis(40))
            .await
            .is_none(),
        "stopping session must clear cached IDR so reopened viewer sees no stale frames"
    );

    // Reopen second session and verify fresh IDR arrives cleanly.
    let mut scr_sess2 = open_push_session(
        "rs-m8-2-reopen",
        &mut ctrl_sess,
        &mobile_id,
        &trust,
        desktop.screen_port(),
    )
    .await;
    let desk_h264 = desktop.clone_handle();
    let reopen_wait = tokio::spawn(async move {
        desk_h264
            .wait_screen_h264_chunk(0, Duration::from_secs(5))
            .await
    });
    let idr_2 = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E, 0, 0, 0, 1, 0x65, 0x99,
    ];
    send_h264(&mut scr_sess2, 1, idr_2.clone()).await;
    let reopened_chunk = reopen_wait
        .await
        .unwrap()
        .expect("reopened viewer must receive new IDR");
    assert_eq!(&reopened_chunk[36..], idr_2.as_slice());

    let ap_stopped = desktop.airplay_stop_v1().await;
    assert!(!ap_stopped.running);

    desktop.remote_session_stop("m8_2 done").await.unwrap();
    desktop.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn m8_3_relay_blackhole_reconnect() {
    use tetherly_net::relay::{
        relay_dial, relay_register, run_relay_server, RelayChannel, RelayServerConfig,
        RELAY_HANDSHAKE_TIMEOUT,
    };
    use tetherly_node::events::UiEvent;

    // 1. Verify RelayHostControl blackhole read timeout directly.
    let bh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bh_addr = bh_listener.local_addr().unwrap().to_string();
    let bh_srv = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let (sock, _) = bh_listener.accept().await.unwrap();
        let (r, mut w) = sock.into_split();
        let mut lines = BufReader::new(r);
        let mut line = String::new();
        let _ = lines.read_line(&mut line).await;
        w.write_all(b"TRLY1 REGISTERED\n").await.unwrap();
        w.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let mut bh_ctrl = relay_register(&bh_addr, "tdev_m8_3_bh", None, RELAY_HANDSHAKE_TIMEOUT)
        .await
        .unwrap()
        .with_read_timeout(Duration::from_millis(80));
    assert!(matches!(
        bh_ctrl.next_incoming().await,
        Err(NetError::Timeout)
    ));
    bh_srv.abort();

    // 2. Start relay 1 and connect desktop Node.
    let r1_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r1_addr = r1_listener.local_addr().unwrap().to_string();
    let (r1_stop_tx, r1_stop_rx) = tokio::sync::watch::channel(false);
    let r1_task = tokio::spawn(async move {
        let cfg = RelayServerConfig {
            token: Some("m8-3-tok".into()),
            ping_interval: Duration::from_millis(80),
            ..Default::default()
        };
        let _ = run_relay_server(r1_listener, cfg, r1_stop_rx).await;
    });

    let (da, _ga) = temp_dir("m8-3-desktop");
    let mut desktop_cfg = cfg(da, "desktop-relay-bh", None);
    desktop_cfg.relay = tetherly_node::store::RelayConfig {
        enabled: true,
        addr: Some(r1_addr.clone()),
        token: Some("m8-3-tok".into()),
    };
    let desktop = Node::start(desktop_cfg).unwrap();
    let mut ev_rx = desktop.subscribe();
    desktop.spawn_listeners().await.unwrap();
    let desktop_id = desktop.identity().device_id().to_string();

    let dl1 = std::time::Instant::now() + Duration::from_secs(5);
    while !desktop.relay_status_v1().connected && std::time::Instant::now() < dl1 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(desktop.relay_status_v1().connected);

    // Expect live UiEvent::Status for relay connect.
    let mut saw_connect_ev = false;
    let ev_dl = std::time::Instant::now() + Duration::from_secs(2);
    while !saw_connect_ev && std::time::Instant::now() < ev_dl {
        if let Ok(Ok(UiEvent::Status { message })) =
            tokio::time::timeout(Duration::from_millis(100), ev_rx.recv()).await
        {
            if message.contains("relay_status: connected") {
                saw_connect_ev = true;
            }
        }
    }
    assert!(saw_connect_ev, "expected UiEvent::Status on relay connect");

    // 3. Reconfiguring relay address immediately clears connected = false and re-registers on relay 2.
    let r2_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r2_addr = r2_listener.local_addr().unwrap().to_string();
    let (r2_stop_tx, r2_stop_rx) = tokio::sync::watch::channel(false);
    let r2_task = tokio::spawn(async move {
        let cfg = RelayServerConfig {
            token: Some("m8-3-tok".into()),
            ..Default::default()
        };
        let _ = run_relay_server(r2_listener, cfg, r2_stop_rx).await;
    });

    let immediate = desktop
        .set_relay_config(tetherly_api::RelayConfigPatch {
            addr: Some(r2_addr.clone()),
            ..Default::default()
        })
        .unwrap();
    assert!(
        !immediate.connected,
        "set_relay_config must clear connected=false immediately"
    );

    let dl2 = std::time::Instant::now() + Duration::from_secs(5);
    while !desktop.relay_status_v1().connected && std::time::Instant::now() < dl2 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(desktop.relay_status_v1().connected);

    // 4. Shut down relay 2 (simulates drop/outage) -> status flips disconnected with error + UiEvent.
    let _ = r2_stop_tx.send(true);
    let _ = r2_task.await;
    let dl3 = std::time::Instant::now() + Duration::from_secs(5);
    while desktop.relay_status_v1().connected && std::time::Instant::now() < dl3 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let disc = desktop.relay_status_v1();
    assert!(!disc.connected);
    assert!(disc.last_error.is_some());

    // 5. Point to relay 3 -> desktop reconnects and accepts a relayed Control dial cleanly.
    let r3_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r3_addr = r3_listener.local_addr().unwrap().to_string();
    let (r3_stop_tx, r3_stop_rx) = tokio::sync::watch::channel(false);
    let r3_task = tokio::spawn(async move {
        let cfg = RelayServerConfig {
            token: Some("m8-3-tok".into()),
            ..Default::default()
        };
        let _ = run_relay_server(r3_listener, cfg, r3_stop_rx).await;
    });
    desktop
        .set_relay_config(tetherly_api::RelayConfigPatch {
            addr: Some(r3_addr.clone()),
            ..Default::default()
        })
        .unwrap();
    let dl4 = std::time::Instant::now() + Duration::from_secs(5);
    while !desktop.relay_status_v1().connected && std::time::Instant::now() < dl4 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(desktop.relay_status_v1().connected);

    let (dialed_stream, _) = relay_dial(
        &r3_addr,
        &desktop_id,
        RelayChannel::Control,
        Some("m8-3-tok"),
        Duration::from_secs(5),
    )
    .await
    .expect("relay_dial must succeed after relay reconnect");
    drop(dialed_stream);

    desktop.shutdown();
    let _ = r1_stop_tx.send(true);
    let _ = r1_task.await;
    let _ = r3_stop_tx.send(true);
    let _ = r3_task.await;
}

#[tokio::test(flavor = "multi_thread")]
async fn m8_4_relay_reverse_file_transfer_desktop_to_mobile() {
    use tetherly_core::frame::{FileDecision, FileOffer, FILE_REVERSE_PULL_MAGIC, TYPE_FILE_OFFER};
    use tetherly_net::filechan::{read_header_with_timeout, recv_chunks_to_sink, CHUNK};
    use tetherly_net::relay::{
        relay_dial, run_relay_server, RelayChannel, RelayServerConfig, RELAY_HANDSHAKE_TIMEOUT,
    };
    use tetherly_node::runtime::TransferPhase;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // 1. Spin up a local blind TCP relay server.
    let relay_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap().to_string();
    let (relay_stop_tx, relay_stop_rx) = tokio::sync::watch::channel(false);
    let relay_task = tokio::spawn(async move {
        let cfg = RelayServerConfig {
            token: Some("m8-4-secret".into()),
            ..Default::default()
        };
        let _ = run_relay_server(relay_listener, cfg, relay_stop_rx).await;
    });

    // 2. Start desktop Node configured with the relay.
    let (da, _ga) = temp_dir("m8-4-desktop");
    let mut desktop_cfg = cfg(da, "desktop-relay-file", None);
    desktop_cfg.relay = tetherly_node::store::RelayConfig {
        enabled: true,
        addr: Some(relay_addr.clone()),
        token: Some("m8-4-secret".into()),
    };
    let desktop = Node::start(desktop_cfg).unwrap();
    desktop.spawn_listeners().await.unwrap();
    let desktop_id = desktop.identity().device_id().to_string();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !desktop.relay_status_v1().connected && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(desktop.relay_status_v1().connected);

    // 3. Pair mobile peer strictly over RelayChannel::Control (no reachable LAN file_port).
    let pin = tetherly_core::pin::parse_pin("48291035").unwrap();
    desktop.set_pin(pin);
    let mobile_id = tetherly_crypto::Identity::from_secrets([0x84; 32], [0x85; 32]);
    let trust = Arc::new(std::sync::Mutex::new(
        tetherly_core::MemoryTrustStore::default(),
    ));
    let (ctrl_stream, ctrl_peer_addr) = relay_dial(
        &relay_addr,
        &desktop_id,
        RelayChannel::Control,
        Some("m8-4-secret"),
        RELAY_HANDSHAKE_TIMEOUT,
    )
    .await
    .expect("relay control dial");
    let ctrl_cfg = SessionConfig {
        identity: mobile_id.clone(),
        name: "Pixel-File-Relay".into(),
        platform: "android".into(),
        trust: Arc::clone(&trust),
        lockout: Arc::new(std::sync::Mutex::new(tetherly_core::LockoutTable::default())),
        tcp_limiter: Arc::new(std::sync::Mutex::new(tetherly_core::TcpLimiter::default())),
        pin: Some(pin),
        pin_created_ms: tetherly_core::Clock::unix_ms(&tetherly_core::ports::SystemClock),
        clock: Arc::new(tetherly_core::ports::SystemClock),
        handshake_timeout: HANDSHAKE_TIMEOUT,
        hello_override: None,
        resume_only: false,
        screen_only: false,
        is_relayed: false,
        caps: Some(vec!["files".into()]),
    };
    let mut ctrl_sess = dial_session(ctrl_stream, ctrl_peer_addr, &ctrl_cfg)
        .await
        .expect("pair via relay");
    wait_live(&desktop, Duration::from_secs(5)).await;
    let peers = desktop.live_peers();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].path, tetherly_core::PathKind::Relay);

    // 4. Offer a real multi-chunk file from desktop -> mobile.
    let payload: Vec<u8> = (0..150_000).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let expected_sha256 = tetherly_core::hex_sha256(&payload);
    let staging_dir = desktop.send_staging_dir();
    std::fs::create_dir_all(&staging_dir).unwrap();
    let staged_path = staging_dir.join("relay_reverse_test.bin");
    std::fs::write(&staged_path, &payload).unwrap();

    let tid = desktop
        .offer_and_send_file(mobile_id.device_id(), &staged_path, Some("relay_photo.bin"))
        .await
        .expect("offer_and_send_file");

    let offer = loop {
        let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
            .await
            .expect("recv FileOffer timeout")
            .expect("recv FileOffer");
        if f.ty == TYPE_FILE_OFFER {
            break FileOffer::from_payload(&f.payload).unwrap();
        }
    };
    assert_eq!(offer.transfer_id, tid);
    assert_eq!(offer.files.len(), 1);
    assert_eq!(offer.files[0].size, payload.len() as u64);
    assert_eq!(offer.files[0].sha256, expected_sha256);

    // 5. Send FileDecision::accept_reverse_pull(tid, None) and verify desktop stays armed (not Failed).
    ctrl_sess
        .send_bounded(
            FileDecision::accept_reverse_pull(tid.clone(), None)
                .accept_frame()
                .unwrap(),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let armed = desktop.transfer_by_id(&tid).expect("active transfer");
    assert_eq!(
        armed.phase,
        TransferPhase::Transferring,
        "reverse-pull accept must not fail over PathKind::Relay: {:?}",
        armed.error
    );

    // Helper to build a TFLR header.
    let build_tflr = |tok: &[u8; 32], transfer_id: &str, start: u64| -> Vec<u8> {
        let mut buf = Vec::with_capacity(4 + 32 + 2 + transfer_id.len() + 8);
        buf.extend_from_slice(&FILE_REVERSE_PULL_MAGIC);
        buf.extend_from_slice(tok);
        buf.extend_from_slice(&(transfer_id.len() as u16).to_be_bytes());
        buf.extend_from_slice(transfer_id.as_bytes());
        buf.extend_from_slice(&start.to_be_bytes());
        buf
    };

    // 6. Invalid token TFLR probe must fail closed WITHOUT consuming pending_out.
    {
        let (mut bad_stream, _) = relay_dial(
            &relay_addr,
            &desktop_id,
            RelayChannel::File,
            Some("m8-4-secret"),
            RELAY_HANDSHAKE_TIMEOUT,
        )
        .await
        .expect("relay file dial (bad token)");
        bad_stream
            .write_all(&build_tflr(&[0xAB; 32], &tid, 0))
            .await
            .unwrap();
        bad_stream.flush().await.unwrap();
        let mut probe = [0u8; 16];
        let n = tokio::time::timeout(Duration::from_secs(3), bad_stream.read(&mut probe))
            .await
            .expect("bad token response timeout")
            .unwrap_or(0);
        assert_eq!(n, 0, "invalid TFLR token must receive zero bytes and close");
    }
    let still_armed = desktop.transfer_by_id(&tid).expect("still armed");
    assert_eq!(still_armed.phase, TransferPhase::Transferring);

    // 7. Valid TFLR pull over RelayChannel::File streams exact encrypted chunks and completes.
    let valid_token = tetherly_crypto::file_token(ctrl_sess.handshake_hash(), tid.as_bytes());
    let (mut file_stream, _) = relay_dial(
        &relay_addr,
        &desktop_id,
        RelayChannel::File,
        Some("m8-4-secret"),
        RELAY_HANDSHAKE_TIMEOUT,
    )
    .await
    .expect("relay file dial (valid)");
    file_stream
        .write_all(&build_tflr(&valid_token, &tid, 0))
        .await
        .unwrap();
    file_stream.flush().await.unwrap();

    let (hdr_tid, total, start) =
        read_header_with_timeout(&mut file_stream, Duration::from_secs(5))
            .await
            .expect("read TFL2 header");
    assert_eq!(hdr_tid, tid);
    assert_eq!(total, payload.len() as u64);
    assert_eq!(start, 0);

    let mut received = Vec::with_capacity(payload.len());
    let digest = recv_chunks_to_sink(
        &mut file_stream,
        &mut received,
        &valid_token,
        &tid,
        total,
        start,
        tetherly_core::FILE_MAX,
        tetherly_core::IncrementalSha256::new(),
        |_off, _len| Ok(()),
    )
    .await
    .expect("recv_chunks_to_sink");
    assert_eq!(received, payload);
    assert_eq!(tetherly_core::hex_lower(&digest), expected_sha256);

    let comp_dl = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let tr = desktop.transfer_by_id(&tid).expect("transfer_by_id");
        if tr.phase == TransferPhase::Completed {
            assert_eq!(tr.transferred, payload.len() as u64);
            break;
        }
        assert!(
            std::time::Instant::now() < comp_dl,
            "desktop transfer did not reach Completed: {tr:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // 8. Resumed reverse-pull from chunk boundary (start = CHUNK) via TFLR.
    let resume_offset = CHUNK as u64;
    let payload2: Vec<u8> = (0..150_000).map(|i| ((i * 17 + 3) % 251) as u8).collect();
    let expected_sha2 = tetherly_core::hex_sha256(&payload2);
    let staged_path2 = staging_dir.join("relay_reverse_resume.bin");
    std::fs::write(&staged_path2, &payload2).unwrap();
    let tid2 = desktop
        .offer_and_send_file(
            mobile_id.device_id(),
            &staged_path2,
            Some("relay_resume.bin"),
        )
        .await
        .expect("offer_and_send_file resume");
    let _offer2 = loop {
        let f = tokio::time::timeout(Duration::from_secs(5), ctrl_sess.recv_inner())
            .await
            .unwrap()
            .unwrap();
        if f.ty == TYPE_FILE_OFFER {
            let o = FileOffer::from_payload(&f.payload).unwrap();
            if o.transfer_id == tid2 {
                break o;
            }
        }
    };
    ctrl_sess
        .send_bounded(
            FileDecision::accept_reverse_pull(tid2.clone(), Some(resume_offset))
                .accept_frame()
                .unwrap(),
        )
        .await
        .unwrap();

    let token2 = tetherly_crypto::file_token(ctrl_sess.handshake_hash(), tid2.as_bytes());
    let (mut file_stream2, _) = relay_dial(
        &relay_addr,
        &desktop_id,
        RelayChannel::File,
        Some("m8-4-secret"),
        RELAY_HANDSHAKE_TIMEOUT,
    )
    .await
    .expect("relay file dial (resume)");
    file_stream2
        .write_all(&build_tflr(&token2, &tid2, resume_offset))
        .await
        .unwrap();
    file_stream2.flush().await.unwrap();

    let (hdr_tid2, total2, start2) =
        read_header_with_timeout(&mut file_stream2, Duration::from_secs(5))
            .await
            .expect("read resumed TFL2 header");
    assert_eq!(hdr_tid2, tid2);
    assert_eq!(total2, payload2.len() as u64);
    assert_eq!(start2, resume_offset);

    let mut resumed_buf = payload2[..resume_offset as usize].to_vec();
    let mut prefix_hasher = tetherly_core::IncrementalSha256::new();
    prefix_hasher.update(&resumed_buf);
    let digest2 = recv_chunks_to_sink(
        &mut file_stream2,
        &mut resumed_buf,
        &token2,
        &tid2,
        total2,
        start2,
        tetherly_core::FILE_MAX,
        prefix_hasher,
        |_off, _len| Ok(()),
    )
    .await
    .expect("recv resumed chunks");
    assert_eq!(resumed_buf, payload2);
    assert_eq!(tetherly_core::hex_lower(&digest2), expected_sha2);

    let comp_dl2 = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let tr = desktop.transfer_by_id(&tid2).expect("transfer_by_id 2");
        if tr.phase == TransferPhase::Completed {
            assert_eq!(tr.transferred, payload2.len() as u64);
            break;
        }
        assert!(
            std::time::Instant::now() < comp_dl2,
            "resumed desktop transfer did not reach Completed: {tr:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    desktop.shutdown();
    let _ = relay_stop_tx.send(true);
    let _ = relay_task.await;
}
