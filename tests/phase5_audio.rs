// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Integration tests for bidirectional `TYPE_SCREEN_AUDIO` over port 45720
//! and `/api/v1/remote/session/audio` HTTP control & counters.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tetherly_core::{MemoryScreenSource, ScreenAudioFrame, ScreenState, AUDIO_CODEC_PCM_S16LE};
use tetherly_node::{Node, NodeConfig, OverlayConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
        "tetherly-p5audio-{tag}-{}-{}-{n}",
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

async fn v1_raw_http(
    port: u16,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let payload = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-Tetherly-Token: {token}\r\n"
    );
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(payload);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http headers");
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .expect("http status");
    (status, raw[split + 4..].to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn m8_5_bidirectional_screen_audio_frames_on_45720() {
    let (da, _ga) = temp_dir("host");
    let (db, _gb) = temp_dir("visitor");
    let src: Arc<dyn tetherly_core::ScreenSource> =
        Arc::new(MemoryScreenSource::new(16, 16).expect("16x16 screen"));
    let host = Node::start(cfg(da, "host", Some(src))).unwrap();
    let visitor = Node::start(cfg(db, "visitor", None)).unwrap();
    host.spawn_listeners().await.unwrap();
    visitor.spawn_listeners().await.unwrap();

    let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
    host.set_pin(pin);
    visitor.set_pin(pin);
    host.dial(visitor.control_addr()).await.unwrap();
    wait_live(&host, Duration::from_secs(20)).await;
    wait_live(&visitor, Duration::from_secs(20)).await;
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

    let ui_port = tetherly_node::uihttp::bind_and_spawn(visitor.clone_handle(), 0)
        .await
        .unwrap();
    let client_token =
        tetherly_node::apitoken::read_client(visitor.data_dir()).expect("client token");

    // Open 45720 screen session and authorize streaming.
    visitor
        .open_screen(host.identity().device_id())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    host.screen_allow();
    visitor.screen_start().await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host.screen_state() != ScreenState::Streaming {
        assert!(
            tokio::time::Instant::now() < deadline,
            "host did not enter Streaming"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 1. Host -> Visitor `TYPE_SCREEN_AUDIO` frame exchange.
    let pcm_sample = vec![0u8; 3840]; // 20 ms 48kHz stereo S16LE
    let sent_h2v = host
        .send_screen_audio_frame(ScreenAudioFrame {
            seq: 1,
            pts_us: 20_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AUDIO_CODEC_PCM_S16LE,
            pcm: pcm_sample.clone(),
        })
        .await
        .unwrap();
    assert!(sent_h2v);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while visitor.remote_session_audio_status().frames_rx < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "visitor did not receive TYPE_SCREEN_AUDIO frame"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(host.remote_session_audio_status().frames_tx >= 1);

    // 2. Visitor -> Host `TYPE_SCREEN_AUDIO` frame exchange (bidirectional).
    let sent_v2h = visitor
        .send_screen_audio_frame(ScreenAudioFrame {
            seq: 2,
            pts_us: 40_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AUDIO_CODEC_PCM_S16LE,
            pcm: pcm_sample.clone(),
        })
        .await
        .unwrap();
    assert!(sent_v2h);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while host.remote_session_audio_status().frames_rx < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "host did not receive reverse TYPE_SCREEN_AUDIO frame"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 3. Verify `GET /api/v1/remote/session/audio` and `PATCH /api/v1/remote/session/audio` mute behavior.
    let (st, body) = v1_raw_http(
        ui_port,
        &client_token,
        "GET",
        "/api/v1/remote/session/audio",
        None,
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let audio_status: tetherly_api::RemoteSessionAudioStatus =
        serde_json::from_slice(&body).unwrap();
    assert!(audio_status.enabled);
    assert!(!audio_status.muted);
    assert!(audio_status.frames_tx >= 1);
    assert!(audio_status.frames_rx >= 1);
    #[cfg(windows)]
    {
        assert!(audio_status.available);
        assert_eq!(audio_status.backend, "wasapi");
    }

    let (st, body) = v1_raw_http(
        ui_port,
        &client_token,
        "PATCH",
        "/api/v1/remote/session/audio",
        Some(r#"{"muted":true}"#),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let patched: tetherly_api::RemoteSessionAudioStatus = serde_json::from_slice(&body).unwrap();
    assert!(patched.muted);

    // While muted on visitor, outbound `send_screen_audio_frame` is suppressed and does not increment `frames_tx`.
    let prev_tx = patched.frames_tx;
    let sent_while_muted = visitor
        .send_screen_audio_frame(ScreenAudioFrame {
            seq: 3,
            pts_us: 60_000,
            sample_rate: 48_000,
            channels: 2,
            codec: AUDIO_CODEC_PCM_S16LE,
            pcm: pcm_sample,
        })
        .await
        .unwrap();
    assert!(!sent_while_muted);
    assert_eq!(visitor.remote_session_audio_status().frames_tx, prev_tx);

    // Unmute via PATCH.
    let (st, body) = v1_raw_http(
        ui_port,
        &client_token,
        "PATCH",
        "/api/v1/remote/session/audio",
        Some(r#"{"muted":false}"#),
    )
    .await;
    assert_eq!(st, 200, "{}", String::from_utf8_lossy(&body));
    let unmuted: tetherly_api::RemoteSessionAudioStatus = serde_json::from_slice(&body).unwrap();
    assert!(!unmuted.muted);

    host.shutdown();
    visitor.shutdown();
}
