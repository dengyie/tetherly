// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tetherly_core::NotifyPush;
use tetherly_node::{Node, NodeConfig};
use tracing_subscriber::fmt::MakeWriter;

const OTP: &str = "524681";
const OTP_BODY: &str = "【测试】验证码：524681，您正在登录";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time is after UNIX epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "tetherly-notify-privacy-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create test data directory");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn notify_ingest_logs_never_contain_otp_digits_or_body() {
    let phone_data = TempDir::new();
    let desk_data = TempDir::new();
    let phone =
        Node::start(config(&phone_data, "phone", "android")).expect("start phone test node");
    let desk = Node::start(config(&desk_data, "desk", "windows")).expect("start desktop test node");
    phone.spawn_listeners().await.expect("listen on phone node");
    desk.spawn_listeners()
        .await
        .expect("listen on desktop node");
    let pin = tetherly_core::pin::parse_pin("25170394").expect("valid test PIN");
    phone.set_pin(pin);
    desk.set_pin(pin);
    phone
        .dial(desk.control_addr())
        .await
        .expect("connect paired test nodes");
    wait_live(&phone).await;
    wait_live(&desk).await;

    let capture = Capture::install_trace();
    phone
        .send_notify(
            desk.identity().device_id(),
            NotifyPush {
                uid: "uid-log".into(),
                app_id: "com.example.sms".into(),
                app_name: "信息".into(),
                title: "网易".into(),
                body: OTP_BODY.into(),
                ts: 1,
                actions: vec!["copy".into()],
            },
        )
        .await
        .expect("send notification over the peer session");
    wait_candidate(&desk).await;

    let logs = capture.dump();
    assert!(
        logs.contains("notify ingested"),
        "ingest log was not captured: {logs}"
    );
    assert!(!logs.contains(OTP), "logs leaked OTP digits: {logs}");
    assert!(!logs.contains(OTP_BODY), "logs leaked notify body: {logs}");
    phone.shutdown();
    desk.shutdown();
}

fn config(temp: &TempDir, name: &str, platform: &str) -> NodeConfig {
    NodeConfig {
        data_dir: temp.0.clone(),
        name: name.into(),
        platform: platform.into(),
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
        ..NodeConfig::default()
    }
}

async fn wait_live(node: &Node) {
    let start = tokio::time::Instant::now();
    loop {
        let peers = node.live_peers();
        if !peers.is_empty() && peers.iter().all(|peer| peer.file_port.is_some()) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(45),
            "peer did not come up"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_candidate(node: &Node) {
    let start = tokio::time::Instant::now();
    loop {
        let candidates = node.candidates();
        if candidates.iter().any(|candidate| candidate.has_otp) {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "notification was not ingested"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[derive(Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn install_trace() -> Self {
        let capture = Self(Arc::new(Mutex::new(Vec::new())));
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(capture.clone())
            .with_ansi(false)
            .without_time()
            .try_init()
            .expect("install isolated tracing capture");
        capture
    }

    fn dump(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().expect("capture lock")).into_owned()
    }
}

impl<'a> MakeWriter<'a> for Capture {
    type Writer = GuardWriter;

    fn make_writer(&'a self) -> Self::Writer {
        GuardWriter(self.0.clone())
    }
}

struct GuardWriter(Arc<Mutex<Vec<u8>>>);

impl Write for GuardWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .expect("capture lock")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
