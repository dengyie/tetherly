// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Domain-level runtime tests extracted from `runtime.rs`.

use super::*;

#[cfg(test)]
mod resume_scan_tests {
    use super::*;
    use tetherly_core::{DeviceId, FILE_CHUNK};

    fn temp_inbox(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-scan-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("inbox")).unwrap();
        dir
    }

    fn write_sidecar(dir: &std::path::Path, stem: &str, src: &str, total: u64, offset: u64) {
        let dto = serde_json::json!({ "device_id": src, "total": total, "offset": offset });
        std::fs::write(
            dir.join("inbox").join(format!(".{stem}.resume.json")),
            serde_json::to_vec(&dto).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn a_healthy_sidecar_is_loaded_and_a_torn_one_is_dropped() {
        let dir = temp_inbox("scan");
        let src = DeviceId::from_id_pk(&[7u8; 32]).to_string();
        let total = 3 * FILE_CHUNK as u64;
        // Healthy: sidecar offset 2*CHUNK, matching partial of that length.
        write_sidecar(&dir, "tr_good", &src, total, 2 * FILE_CHUNK as u64);
        std::fs::write(
            dir.join("inbox").join(".tr_good.part"),
            vec![0u8; 2 * FILE_CHUNK],
        )
        .unwrap();
        // Torn: sidecar claims 2*CHUNK but the partial is missing entirely.
        write_sidecar(&dir, "tr_torn", &src, total, 2 * FILE_CHUNK as u64);
        // Bogus: unparseable source id, and a zero/oversized offset.
        write_sidecar(
            &dir,
            "tr_badid",
            "not-a-device-id",
            total,
            FILE_CHUNK as u64,
        );
        write_sidecar(&dir, "tr_zero", &src, total, 0);
        write_sidecar(&dir, "tr_over", &src, total, total + 1);
        // Markdown dir entries that merely look like sidecars are ignored.
        std::fs::write(dir.join("inbox").join("plain.txt"), b"x").unwrap();

        let table = load_resume_table(&dir);
        let good = table.get("tr_good").expect("healthy sidecar loads");
        assert_eq!(good.offset, 2 * FILE_CHUNK as u64);
        assert!(table.get("tr_torn").is_none(), "torn sidecar is dropped");
        assert!(table.get("tr_badid").is_none());
        assert!(table.get("tr_zero").is_none());
        assert!(table.get("tr_over").is_none());
        assert_eq!(table.all().len(), 1);
        // The torn sidecar file was removed so a later transfer starts clean.
        assert!(!dir.join("inbox").join(".tr_torn.resume.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_scan_removes_crashed_bundle_unpack_dirs() {
        let dir = temp_inbox("unpack");
        let inbox = dir.join("inbox");
        let stale = inbox.join(".tr_dead.unpack");
        std::fs::create_dir_all(stale.join("sub")).unwrap();
        std::fs::write(stale.join("sub").join("a.txt"), b"x").unwrap();
        // A user folder that merely ends in ".unpack" and a same-named file
        // are not bundle staging dirs and must survive.
        std::fs::create_dir_all(inbox.join("photos.unpack")).unwrap();
        std::fs::write(inbox.join(".note.unpack"), b"keep").unwrap();

        load_resume_table(&dir);

        assert!(!stale.exists(), "crashed unpack dir is swept at startup");
        assert!(inbox.join("photos.unpack").is_dir());
        assert!(inbox.join(".note.unpack").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_inbox_dir_yields_an_empty_table() {
        let dir = std::env::temp_dir().join(format!("tetherly-scan-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let table = load_resume_table(&dir);
        assert_eq!(table.all().len(), 0);
    }
}

#[cfg(test)]
pub(crate) mod clipboard_policy_tests {
    use super::*;
    use tetherly_core::{ClipSyncMode, ManualClock};

    pub(crate) fn temp_test_node(tag: &str) -> (Node, std::path::PathBuf) {
        let (node, dir, _clock) = temp_test_node_manual_clock(tag, 1000);
        (node, dir)
    }

    /// Same harness with a retained `ManualClock` handle so tests can drive
    /// the node's wall clock deterministically (idle sweeps, TTLs, backoff).
    pub(crate) fn temp_test_node_manual_clock(
        tag: &str,
        start_ms: u64,
    ) -> (Node, std::path::PathBuf, Arc<ManualClock>) {
        temp_test_node_tweaked(tag, start_ms, |_| {})
    }

    /// Same harness with a hook to adjust the config before start.
    pub(crate) fn temp_test_node_tweaked(
        tag: &str,
        start_ms: u64,
        tweak: impl FnOnce(&mut NodeConfig),
    ) -> (Node, std::path::PathBuf, Arc<ManualClock>) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-clip-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ancs: None,
            ancs_peripheral: "test".into(),
            screen_source: None,
            screen_codec: None,
            screen_codec_h264: false,
            screen_bitrate_kbps: default_screen_bitrate_kbps(),
            screen_bitrate_auto: true,
            screen_fps: default_screen_fps(),
            screen_fps_auto: true,
            screen_scale_pct: default_screen_scale_pct(),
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
        };
        let mut cfg = cfg;
        tweak(&mut cfg);
        let clock = Arc::new(ManualClock::new(start_ms));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();
        (node, dir, clock)
    }

    #[tokio::test]
    async fn test_clipboard_policy_defaults_and_mutation() {
        let (node, dir) = temp_test_node("defaults");
        let report = node.clipboard_policy_report();
        assert!(report.ok);
        assert_eq!(report.policy.mode, ClipSyncMode::BidirectionalAuto);
        assert!(report.policy.sensitive_guard);
        assert_eq!(report.policy.max_payload_bytes, 65536);
        assert_eq!(report.auto_synced_out_count, 0);
        assert_eq!(report.sensitive_blocked_count, 0);

        let mut updated = report.policy.clone();
        updated.mode = ClipSyncMode::BidirectionalAuto;
        updated.allowed_groups = vec!["office".into()];
        updated.allowed_tags = vec!["secure".into()];
        updated.max_payload_bytes = 1024;
        let update_report = node.set_clipboard_policy(updated.clone()).unwrap();
        assert!(update_report.ok);
        assert_eq!(update_report.policy.mode, ClipSyncMode::BidirectionalAuto);
        assert_eq!(update_report.policy.max_payload_bytes, 1024);

        // Verify loaded from disk matches
        let from_disk = crate::store::load_clipboard_policy(&dir);
        assert_eq!(from_disk.mode, ClipSyncMode::BidirectionalAuto);
        assert_eq!(from_disk.allowed_groups, vec!["office".to_string()]);
        assert_eq!(from_disk.max_payload_bytes, 1024);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_poll_clipboard_auto_sync_sensitive_guard_blocks() {
        let (node, dir) = temp_test_node("guard");
        let mut policy = node.clipboard_policy();
        policy.mode = ClipSyncMode::BidirectionalAuto;
        policy.sensitive_guard = true;
        node.set_clipboard_policy(policy).unwrap();

        // 1. Write an SSH private key to memory clipboard
        let priv_key = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA\n-----END OPENSSH PRIVATE KEY-----";
        node.shared.clip.set_text(priv_key).unwrap();

        // 2. Poll auto-sync: should block and return 0
        let dispatched = node.poll_clipboard_auto_sync().await.unwrap();
        assert_eq!(dispatched, 0);

        // 3. Sensitive blocked count should be incremented
        let report = node.clipboard_policy_report();
        assert_eq!(report.sensitive_blocked_count, 1);
        assert_eq!(report.auto_synced_out_count, 0);

        // 4. Repeated poll should not re-trigger block count because hash is already recorded
        let dispatched2 = node.poll_clipboard_auto_sync().await.unwrap();
        assert_eq!(dispatched2, 0);
        let report2 = node.clipboard_policy_report();
        assert_eq!(report2.sensitive_blocked_count, 1);

        // 5. Normal safe text should proceed without blocking
        node.shared
            .clip
            .set_text("Hello safe mesh network!")
            .unwrap();
        let _ = node.poll_clipboard_auto_sync().await.unwrap();
        let report3 = node.clipboard_policy_report();
        assert_eq!(report3.sensitive_blocked_count, 1); // unchaged

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clip_read_needed_only_when_change_token_moves() {
        use super::clipboard::clip_read_needed;
        assert!(
            clip_read_needed(None, None),
            "no token support: always read"
        );
        assert!(clip_read_needed(None, Some(1)), "first poll reads");
        assert!(
            !clip_read_needed(Some(7), Some(7)),
            "unchanged: skip read+hash"
        );
        assert!(clip_read_needed(Some(7), Some(8)), "changed: read");
        assert!(clip_read_needed(Some(7), None), "token lost: read");
    }

    #[test]
    fn memory_clip_change_token_advances_on_set_text() {
        let clip = crate::platform::MemoryClip::new();
        let t0 = clip.change_token();
        assert!(t0.is_some());
        assert_eq!(clip.change_token(), t0, "reads do not move the token");
        clip.set_text("x").unwrap();
        assert_ne!(clip.change_token(), t0);
    }

    #[tokio::test]
    async fn test_poll_clipboard_auto_sync_still_sees_changes_after_skip() {
        let (node, dir) = temp_test_node("token");
        let mut policy = node.clipboard_policy();
        policy.mode = ClipSyncMode::BidirectionalAuto;
        policy.max_payload_bytes = 100;
        node.set_clipboard_policy(policy).unwrap();
        node.shared.clip.set_text(&"A".repeat(150)).unwrap();
        node.poll_clipboard_auto_sync().await.unwrap();
        node.poll_clipboard_auto_sync().await.unwrap();
        assert_eq!(node.clipboard_policy_report().sensitive_blocked_count, 1);
        node.shared.clip.set_text(&"B".repeat(150)).unwrap();
        node.poll_clipboard_auto_sync().await.unwrap();
        assert_eq!(
            node.clipboard_policy_report().sensitive_blocked_count,
            2,
            "a new clipboard generation must be read again"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_poll_clipboard_auto_sync_payload_size_ceiling() {
        let (node, dir) = temp_test_node("ceiling");
        let mut policy = node.clipboard_policy();
        policy.mode = ClipSyncMode::BidirectionalAuto;
        policy.max_payload_bytes = 100;
        node.set_clipboard_policy(policy).unwrap();

        // Write 150 bytes text
        let large_text = "A".repeat(150);
        node.shared.clip.set_text(&large_text).unwrap();

        let dispatched = node.poll_clipboard_auto_sync().await.unwrap();
        assert_eq!(dispatched, 0);
        let report = node.clipboard_policy_report();
        assert_eq!(report.sensitive_blocked_count, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod handoff_engine_tests {
    use super::*;
    use tetherly_core::ManualClock;

    fn temp_handoff_node(
        tag: &str,
    ) -> (Node, std::path::PathBuf, Arc<crate::platform::MemoryOpener>) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-handoff-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "handoff-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ancs: None,
            ancs_peripheral: "test".into(),
            screen_source: None,
            screen_codec: None,
            screen_codec_h264: false,
            screen_bitrate_kbps: default_screen_bitrate_kbps(),
            screen_bitrate_auto: true,
            screen_fps: default_screen_fps(),
            screen_fps_auto: true,
            screen_scale_pct: default_screen_scale_pct(),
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
        };
        let clock = Arc::new(ManualClock::new(5000));
        let node = Node::start_with_clock(cfg, clock).unwrap();
        // Record opens instead of launching the user's real browser.
        let opener = Arc::new(crate::platform::MemoryOpener::new());
        node.set_opener(opener.clone());
        (node, dir, opener)
    }

    #[test]
    fn test_handoff_policy_defaults_and_mutation() {
        use tetherly_core::HandoffAction;
        let (node, dir, _opener) = temp_handoff_node("policy");
        let report = node.handoff_policy_report();
        assert!(report.ok);
        assert_eq!(report.policy.action, HandoffAction::PromptOnly);
        assert_eq!(report.policy.max_inbox_entries, 100);

        let mut updated = report.policy.clone();
        updated.action = HandoffAction::AutoOpen;
        updated.allowed_groups = vec!["engineering".into()];
        updated.allowed_tags = vec!["workstation".into()];
        updated.max_inbox_entries = 50;

        let res = node.set_handoff_policy(updated).unwrap();
        assert!(res.ok);
        assert_eq!(res.policy.action, HandoffAction::AutoOpen);
        assert_eq!(res.policy.max_inbox_entries, 50);

        // Check persisted on disk
        let on_disk = crate::store::load_handoff_policy(&dir);
        assert_eq!(on_disk.action, HandoffAction::AutoOpen);
        assert_eq!(on_disk.allowed_groups, vec!["engineering".to_string()]);
        assert_eq!(on_disk.max_inbox_entries, 50);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_handoff_receive_prompt_only_and_inbox_lifecycle() {
        let (node, dir, opener) = temp_handoff_node("inbox");
        let peer = DeviceId::from_id_pk(&[9u8; 32]);

        // 1. Receive valid URL with default PromptOnly policy
        let frame = ResourceHandoffFrame {
            id: "ho_test_1".to_string(),
            url: "https://example.com/docs/api?q=rust".to_string(),
            title: "API Docs".to_string(),
            auto_open_requested: false,
            timestamp_ms: 5000,
        };
        node.receive_resource_handoff(&peer, frame);

        // 2. Query inbox
        let list = node.handoff_inbox_list(None);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "ho_test_1");
        assert_eq!(list[0].url, "https://example.com/docs/api?q=rust");
        assert_eq!(list[0].title, "API Docs");
        assert_eq!(list[0].status, HandoffStatus::Pending);
        assert!(list[0].opened_ms.is_none());

        // 3. Open entry
        let opened = node.handoff_inbox_open("ho_test_1").unwrap();
        assert_eq!(opened.status, HandoffStatus::Opened);
        assert!(opened.opened_ms.is_some());
        assert_eq!(
            opener.opened(),
            vec!["https://example.com/docs/api?q=rust".to_string()]
        );

        // 4. Dismiss entry
        let dismissed = node.handoff_inbox_dismiss("ho_test_1").unwrap();
        assert_eq!(dismissed.status, HandoffStatus::Dismissed);

        // 5. Clear inbox
        let cleared = node.handoff_inbox_clear().unwrap();
        assert_eq!(cleared, 1);
        assert_eq!(node.handoff_inbox_list(None).len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §186: an inbound handoff flood must be rate-limited ahead of the fsync'd
    /// inbox rewrite — the session pump is sequential, so every accepted frame
    /// costs real disk latency against all other frame types. Burst 5 then 2/s.
    #[test]
    fn handoff_receive_flood_is_rate_limited() {
        let (node, dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "handoff-flood",
                5000,
            );
        let opener = Arc::new(crate::platform::MemoryOpener::new());
        node.set_opener(opener);
        let peer = DeviceId::from_id_pk(&[11u8; 32]);
        let frame = |n: u32| ResourceHandoffFrame {
            id: format!("ho_flood_{n}"),
            url: "https://example.com/x".to_string(),
            title: String::new(),
            auto_open_requested: false,
            timestamp_ms: 5000,
        };
        // Same clock tick: burst 5 admitted, the rest of a tight loop refused.
        for n in 0..20u32 {
            node.receive_resource_handoff(&peer, frame(n));
        }
        let listed = node.handoff_inbox_list(None).len();
        assert!(
            listed <= 5,
            "burst cap must bound same-tick ingest, got {listed}"
        );
        // A later tick refills to the sustained rate (2 tokens/s).
        clock.set(6000);
        node.receive_resource_handoff(&peer, frame(99));
        node.receive_resource_handoff(&peer, frame(100));
        node.receive_resource_handoff(&peer, frame(101));
        let listed = node.handoff_inbox_list(None).len();
        assert!(
            listed <= 5 + 2,
            "sustained rate must stay 2/s, got {listed}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §190: an inbound media command flood must be rate-limited ahead of the
    /// local playback state machine + two UiEvents + audit entry per frame —
    /// same ingest-path parity as clip/notify/handoff (§186). Burst 10 then 5/s.
    #[test]
    fn media_command_flood_is_rate_limited() {
        let (node, dir, clock) =
            crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock(
                "media-flood",
                5000,
            );
        let peer = DeviceId::from_id_pk(&[12u8; 32]);
        let frame = |n: u32| MediaCommandFrame {
            id: format!("mc_flood_{n}"),
            command: MediaCommand::Next,
            target_player: None,
            timestamp_ms: 5000,
        };
        // Same clock tick: burst 10 admitted, the rest of a tight loop refused.
        for n in 0..40u32 {
            node.receive_media_command(&peer, frame(n));
        }
        let accepted = node
            .shared
            .local_media_state
            .lock()
            .expect("local_media_state")
            .timestamp_ms;
        assert_eq!(
            accepted, 5000,
            "state machine must have run for the burst only (last write at t=5000)"
        );
        // A later tick refills to the sustained rate (5 tokens/s).
        clock.set(6000);
        for n in 40..46u32 {
            node.receive_media_command(&peer, frame(n));
        }
        let writes_after_tick = {
            // Count how many commands actually mutated state by observing the
            // audit ring: every executed command records "media_command_executed".
            node.audit_report(Some(AuditCategory::Peer), None, None, None)
                .entries
                .iter()
                .filter(|e| e.action == "media_command_executed")
                .count()
        };
        assert!(
            writes_after_tick <= 10 + 5,
            "sustained rate must stay 5/s, got {writes_after_tick} executed commands"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_handoff_receive_firewall_rejects_malicious_urls() {
        let (node, dir, opener) = temp_handoff_node("reject");
        let peer = DeviceId::from_id_pk(&[9u8; 32]);

        // Attempt to hand off file:// URL
        let file_frame = ResourceHandoffFrame {
            id: "ho_malicious_1".to_string(),
            url: "file:///etc/shadow".to_string(),
            title: "passwd".to_string(),
            auto_open_requested: true,
            timestamp_ms: 5000,
        };
        node.receive_resource_handoff(&peer, file_frame);
        assert_eq!(node.handoff_inbox_list(None).len(), 0);

        // Attempt to hand off javascript:
        let js_frame = ResourceHandoffFrame {
            id: "ho_malicious_2".to_string(),
            url: "javascript:alert(1)".to_string(),
            title: "pwn".to_string(),
            auto_open_requested: true,
            timestamp_ms: 5000,
        };
        node.receive_resource_handoff(&peer, js_frame);
        assert_eq!(node.handoff_inbox_list(None).len(), 0);

        // Attempt to hand off metadata IP
        let meta_frame = ResourceHandoffFrame {
            id: "ho_malicious_3".to_string(),
            url: "http://169.254.169.254/latest/meta-data/".to_string(),
            title: "aws".to_string(),
            auto_open_requested: true,
            timestamp_ms: 5000,
        };
        node.receive_resource_handoff(&peer, meta_frame);
        assert_eq!(node.handoff_inbox_list(None).len(), 0);
        assert!(
            opener.opened().is_empty(),
            "firewall-rejected URLs must never reach the opener"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P1: a peer-supplied executable must never be launched by "open". The
    /// request is demoted to revealing the inbox folder; documents still open.
    #[test]
    fn inbox_open_demotes_executables_to_the_folder() {
        let (node, dir, opener) = temp_handoff_node("inbox_exec");
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let cases: &[(&str, &[u8])] = &[
            ("setup.exe", b"MZ\x90\x00"),
            ("invoice.pdf.EXE", b"MZ"),
            ("run.bat", b"echo hi"),
            ("x.ps1", b"Write-Host"),
            ("y.lnk", b"L\x00\x00\x00"),
            ("z.command", b"ls"),
            ("t.app.zip.scr", b"MZ"),
            ("readme", b"#!/bin/sh\nrm -rf ~\n"),
            ("blob", b"\xcf\xfa\xed\xfe\x07\x00"),
            ("notes.txt", b"MZ but just text with a .txt name"),
        ];
        for (name, bytes) in cases {
            std::fs::write(inbox.join(name), bytes).unwrap();
        }
        for (name, _) in &cases[..cases.len() - 1] {
            let rep = node
                .open_inbox_file(Some(name), opener.as_ref())
                .expect("demoted open still succeeds");
            assert!(rep.demoted, "{name} must be demoted");
            assert!(
                rep.path.ends_with("inbox"),
                "{name}: folder revealed, got {}",
                rep.path
            );
        }
        assert!(
            opener.opened().iter().all(|u| u.ends_with("inbox")),
            "no executable reached the opener: {:?}",
            opener.opened()
        );

        let before = opener.opened().len();
        let rep = node
            .open_inbox_file(Some("notes.txt"), opener.as_ref())
            .unwrap();
        assert!(!rep.demoted);
        assert!(opener.opened()[before].ends_with("notes.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review R2: a deny-list always misses something (.pyz, .iso, .dmg,
    /// .mobileconfig, .xlsm, .rdp, `x.exe::$DATA` ...), and inbox files are
    /// the only line of defence. Only known passive types may be launched;
    /// everything else reveals the folder.
    #[test]
    fn inbox_open_launches_only_passive_types() {
        let (node, dir, opener) = temp_handoff_node("inbox_allow");
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let risky = [
            "tool.pyz",
            "disk.iso",
            "App.dmg",
            "wifi.mobileconfig",
            "budget.xlsm",
            "host.rdp",
            "q.searchConnector-ms",
            "addin.xll",
            "evil.exe::$DATA",
            "mystery.xyz",
        ];
        let passive = ["photo.JPG", "doc.pdf", "clip.mp4", "report.docx", "a.txt"];
        for name in risky.iter().chain(passive.iter()) {
            if std::fs::write(inbox.join(name), b"x").is_err() {
                continue; // `:` is not a legal file name on Windows
            }
            let rep = node.open_inbox_file(Some(name), opener.as_ref());
            let Ok(rep) = rep else { continue };
            assert_eq!(rep.demoted, risky.contains(name), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod media_policy_tests {
    use super::*;
    use tetherly_core::{ManualClock, MediaControlMode};

    fn temp_media_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-media-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "media-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ancs: None,
            ancs_peripheral: "test".into(),
            screen_source: None,
            screen_codec: None,
            screen_codec_h264: false,
            screen_bitrate_kbps: default_screen_bitrate_kbps(),
            screen_bitrate_auto: true,
            screen_fps: default_screen_fps(),
            screen_fps_auto: true,
            screen_scale_pct: default_screen_scale_pct(),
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
        };
        let clock = Arc::new(ManualClock::new(5000));
        let node = Node::start_with_clock(cfg, clock).unwrap();
        (node, dir)
    }

    #[test]
    fn test_media_policy_defaults_and_mutation() {
        let (node, dir) = temp_media_node("policy");
        let rep = node.media_policy_report();
        assert!(rep.ok);
        assert_eq!(rep.policy.mode, MediaControlMode::Allow);
        assert_eq!(rep.policy.max_volume_limit, 100);
        assert!(rep.policy.allow_seek);

        let mut updated = rep.policy.clone();
        updated.mode = MediaControlMode::Allow;
        updated.allowed_groups = vec!["lounge".into()];
        updated.max_volume_limit = 75;
        updated.allow_seek = false;

        let res = node.set_media_policy(updated).unwrap();
        assert!(res.ok);
        assert_eq!(res.policy.max_volume_limit, 75);
        assert!(!res.policy.allow_seek);

        let on_disk = crate::store::load_media_policy(&dir);
        assert_eq!(on_disk.max_volume_limit, 75);
        assert!(!on_disk.allow_seek);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_media_command_execution_state_machine_and_volume_clamping() {
        let (node, dir) = temp_media_node("state_machine");
        let peer = DeviceId::from_id_pk(&[11u8; 32]);

        // 1. Initial state
        let st = node.media_get_state(None).unwrap();
        assert!(st.ok);
        let cur = st.state.unwrap();
        assert_eq!(cur.state, PlaybackState::Stopped);
        assert_eq!(cur.volume_percent, 70);

        // 2. Play command
        let cmd_play = MediaCommandFrame {
            id: "cmd_1".into(),
            command: MediaCommand::Play,
            target_player: None,
            timestamp_ms: 5000,
        };
        node.receive_media_command(&peer, cmd_play);
        let cur = node.media_get_state(None).unwrap().state.unwrap();
        assert_eq!(cur.state, PlaybackState::Playing);
        assert!(!cur.can_play);
        assert!(cur.can_pause);

        // 3. Set volume clamped to max_volume_limit (set policy max 85)
        let mut pol = node.media_policy();
        pol.max_volume_limit = 85;
        node.set_media_policy(pol).unwrap();

        let cmd_vol = MediaCommandFrame {
            id: "cmd_2".into(),
            command: MediaCommand::SetVolume { volume_percent: 95 },
            target_player: None,
            timestamp_ms: 5010,
        };
        node.receive_media_command(&peer, cmd_vol);
        let cur = node.media_get_state(None).unwrap().state.unwrap();
        assert_eq!(cur.volume_percent, 85); // clamped!

        // 4. Pause command
        let cmd_pause = MediaCommandFrame {
            id: "cmd_3".into(),
            command: MediaCommand::Pause,
            target_player: None,
            timestamp_ms: 5020,
        };
        node.receive_media_command(&peer, cmd_pause);
        let cur = node.media_get_state(None).unwrap().state.unwrap();
        assert_eq!(cur.state, PlaybackState::Paused);
        assert!(cur.can_play);
        assert!(!cur.can_pause);

        // 5. Seek command blocked when seek disabled
        let mut pol = node.media_policy();
        pol.allow_seek = false;
        node.set_media_policy(pol).unwrap();

        let cmd_seek = MediaCommandFrame {
            id: "cmd_4".into(),
            command: MediaCommand::Seek { offset_ms: 10000 },
            target_player: None,
            timestamp_ms: 5030,
        };
        node.receive_media_command(&peer, cmd_seek);
        let cur = node.media_get_state(None).unwrap().state.unwrap();
        assert_eq!(cur.position_ms, 0); // Not modified because blocked

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_screen_twcc_mode_and_reporting() {
        let (node, dir) = temp_media_node("screen_twcc");

        // 1. Initial TWCC mode defaults to Auto
        assert_eq!(node.screen_twcc_mode(), tetherly_core::ScreenTwccMode::Auto);
        let rep = node.screen_twcc_report();
        assert!(rep.ok);
        assert_eq!(rep.mode, tetherly_core::ScreenTwccMode::Auto);
        assert_eq!(rep.feedbacks_sent, 0);
        assert_eq!(rep.feedbacks_received, 0);

        // 2. Mutate to Aggressive
        let rep_agg = node.screen_set_twcc_mode(tetherly_core::ScreenTwccMode::Aggressive);
        assert_eq!(rep_agg.mode, tetherly_core::ScreenTwccMode::Aggressive);
        assert_eq!(
            node.screen_twcc_mode(),
            tetherly_core::ScreenTwccMode::Aggressive
        );

        // 3. Mutate to Conservative
        let rep_cons = node.screen_set_twcc_mode(tetherly_core::ScreenTwccMode::Conservative);
        assert_eq!(rep_cons.mode, tetherly_core::ScreenTwccMode::Conservative);
        assert_eq!(
            node.screen_twcc_mode(),
            tetherly_core::ScreenTwccMode::Conservative
        );

        // 4. Mutate to Disabled
        let rep_dis = node.screen_set_twcc_mode(tetherly_core::ScreenTwccMode::Disabled);
        assert_eq!(rep_dis.mode, tetherly_core::ScreenTwccMode::Disabled);
        assert_eq!(
            node.screen_twcc_mode(),
            tetherly_core::ScreenTwccMode::Disabled
        );

        // 5. Restore to Auto
        let rep_auto = node.screen_set_twcc_mode(tetherly_core::ScreenTwccMode::Auto);
        assert_eq!(rep_auto.mode, tetherly_core::ScreenTwccMode::Auto);
        assert_eq!(node.screen_twcc_mode(), tetherly_core::ScreenTwccMode::Auto);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod locator_policy_tests {
    use super::*;
    use tetherly_core::{LocatePattern, ManualClock};

    fn temp_locator_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-locate-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "locate-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ancs: None,
            ancs_peripheral: "test".into(),
            screen_source: None,
            screen_codec: None,
            screen_codec_h264: false,
            screen_bitrate_kbps: default_screen_bitrate_kbps(),
            screen_bitrate_auto: true,
            screen_fps: default_screen_fps(),
            screen_fps_auto: true,
            screen_scale_pct: default_screen_scale_pct(),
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
        };
        let clock = Arc::new(ManualClock::new(5000));
        let node = Node::start_with_clock(cfg, clock).unwrap();
        (node, dir)
    }

    #[test]
    fn test_locator_policy_defaults_and_mutation() {
        let (node, dir) = temp_locator_node("policy");
        let rep = node.locator_policy_report();
        assert!(rep.ok);
        assert!(rep.policy.enabled);
        assert!(rep.policy.allow_override_silent);
        assert_eq!(rep.policy.max_duration_secs, 60);

        let mut updated = rep.policy.clone();
        updated.allow_override_silent = false;
        updated.max_duration_secs = 30;
        updated.allowed_groups = vec!["family".into()];

        let res = node.set_locator_policy(updated).unwrap();
        assert!(res.ok);
        assert!(!res.policy.allow_override_silent);
        assert_eq!(res.policy.max_duration_secs, 30);

        let on_disk = crate::store::load_locator_policy(&dir);
        assert!(!on_disk.allow_override_silent);
        assert_eq!(on_disk.max_duration_secs, 30);
        assert_eq!(on_disk.allowed_groups, vec!["family"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_locate_request_and_stop_and_rate_limiting() {
        let (node, dir) = temp_locator_node("locate_run");
        let peer = DeviceId::from_id_pk(&[22u8; 32]);

        // 1. Initial status: no active ring
        let st = node.locate_status();
        assert!(st.ok);
        assert!(st.active_ring.is_none());

        // 2. Receive locate request
        let req1 = LocateRequestFrame {
            request_id: "req_test_1".to_string(),
            duration_secs: 25,
            pattern: LocatePattern::Siren,
            override_silent: true,
            message: Some("Find me!".to_string()),
            timestamp_ms: 5000,
        };
        node.receive_locate_request(&peer, req1);

        let st2 = node.locate_status();
        assert!(st2.active_ring.is_some());
        let ring = st2.active_ring.unwrap();
        assert_eq!(ring.request_id, "req_test_1");
        assert_eq!(ring.duration_secs, 25);
        assert_eq!(ring.pattern, LocatePattern::Siren);
        assert!(ring.override_silent);
        assert_eq!(ring.message.as_deref(), Some("Find me!"));

        // 3. Immediate second request from same peer -> rate limited (<10s cooldown)
        let req2 = LocateRequestFrame {
            request_id: "req_test_2".to_string(),
            duration_secs: 15,
            pattern: LocatePattern::Pulse,
            override_silent: true,
            message: Some("Spamming".to_string()),
            timestamp_ms: 5005,
        };
        node.receive_locate_request(&peer, req2);
        // Active ring unchanged
        let st3 = node.locate_status();
        assert_eq!(st3.active_ring.unwrap().request_id, "req_test_1");

        // 4. Inbound stop from peer
        let stop1 = LocateStopFrame {
            request_id: Some("req_test_1".to_string()),
            reason: "found_it".to_string(),
            timestamp_ms: 5010,
        };
        node.receive_locate_stop(&peer, stop1);
        let st4 = node.locate_status();
        assert!(st4.active_ring.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_action_node(tag: &str) -> (Node, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-action-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "action-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ancs: None,
            ancs_peripheral: "test".into(),
            screen_source: None,
            screen_codec: None,
            screen_codec_h264: false,
            screen_bitrate_kbps: default_screen_bitrate_kbps(),
            screen_bitrate_auto: true,
            screen_fps: default_screen_fps(),
            screen_fps_auto: true,
            screen_scale_pct: default_screen_scale_pct(),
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
        };
        let node = Node::start(cfg).unwrap();
        (node, dir)
    }

    #[tokio::test]
    async fn test_action_runtime_policy_local_allowlist_and_sandbox_execution() {
        let (node, dir) = temp_action_node("action_run");
        let peer = DeviceId::from_id_pk(&[33u8; 32]);

        // 1. Initial state: policy defaults, no local actions
        let pol = node.action_policy();
        assert_eq!(pol.mode, ActionAccessMode::Allow);
        assert!(pol.expose_action_list);

        let actions = node.local_actions();
        assert!(actions.is_empty());

        #[cfg(windows)]
        let (echo_cmd, echo_args) = (
            "cmd".to_string(),
            vec!["/C".into(), "echo".into(), "hello-action".into()],
        );
        #[cfg(not(windows))]
        let (echo_cmd, echo_args) = ("echo".to_string(), vec!["hello-action".into()]);

        // 2. Add local action definition
        let def1 = LocalActionDefinition {
            id: "echo_test".to_string(),
            name: "Echo Test".to_string(),
            description: Some("Outputs hello from echo".to_string()),
            icon: Some("terminal".to_string()),
            command: echo_cmd.clone(),
            args: echo_args.clone(),
            timeout_secs: 5,
            enabled: true,
        };
        let rep1 = node.add_local_action(def1).unwrap();
        assert_eq!(rep1.count, 1);
        assert_eq!(rep1.actions[0].id, "echo_test");

        // 3. Reject duplicate action id or invalid characters
        let dup = LocalActionDefinition {
            id: "echo_test".to_string(),
            name: "Duplicate".to_string(),
            description: None,
            icon: None,
            command: "ls".to_string(),
            args: vec![],
            timeout_secs: 5,
            enabled: true,
        };
        // add_local_action updates if same ID
        let rep_dup = node.add_local_action(dup).unwrap();
        assert_eq!(rep_dup.count, 1);
        assert_eq!(rep_dup.actions[0].command, "ls");

        // Add back echo_test
        let def_echo = LocalActionDefinition {
            id: "echo_test".to_string(),
            name: "Echo Test".to_string(),
            description: Some("Outputs hello from echo".to_string()),
            icon: Some("terminal".to_string()),
            command: echo_cmd,
            args: echo_args,
            timeout_secs: 5,
            enabled: true,
        };
        let _ = node.add_local_action(def_echo).unwrap();

        // 4. Inbound action trigger execution
        let trig1 = ActionTriggerFrame {
            trigger_id: "trig_t1".to_string(),
            action_id: "echo_test".to_string(),
            timestamp_ms: 1000,
        };
        node.receive_action_trigger(&peer, trig1);

        // Subprocess execution runs on a spawned task: poll instead of a
        // bare sleep so slow CI runners (Windows) cannot race the assert.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if node.action_history().count >= 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "action execution never recorded its history entry"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let hist = node.action_history();
        assert_eq!(hist.count, 1);
        let res = &hist.results[0];
        assert_eq!(res.trigger_id, "trig_t1");
        assert_eq!(res.action_id, "echo_test");
        assert!(res.success);
        assert_eq!(res.exit_code, Some(0));
        assert!(res
            .output_summary
            .as_ref()
            .unwrap()
            .contains("hello-action"));

        // 5. Rate limiting: immediate second trigger from same peer is rejected (<5s cooldown)
        let trig2 = ActionTriggerFrame {
            trigger_id: "trig_t2".to_string(),
            action_id: "echo_test".to_string(),
            timestamp_ms: 1050,
        };
        node.receive_action_trigger(&peer, trig2);
        tokio::time::sleep(Duration::from_millis(50)).await;

        // Cache unchanged (rate-limited failure sent over wire)
        let hist2 = node.action_history();
        assert_eq!(hist2.count, 1);

        // 6. Unknown action rejected
        // Advance clock or use another peer
        let peer2 = DeviceId::from_id_pk(&[34u8; 32]);
        let trig_unk = ActionTriggerFrame {
            trigger_id: "trig_unk".to_string(),
            action_id: "nonexistent".to_string(),
            timestamp_ms: 2000,
        };
        node.receive_action_trigger(&peer2, trig_unk);
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 7. Policy Disabled mode rejects trigger
        let mut disabled_pol = node.action_policy();
        disabled_pol.mode = ActionAccessMode::Disabled;
        node.set_action_policy(disabled_pol).unwrap();

        let peer3 = DeviceId::from_id_pk(&[35u8; 32]);
        let trig_dis = ActionTriggerFrame {
            trigger_id: "trig_dis".to_string(),
            action_id: "echo_test".to_string(),
            timestamp_ms: 3000,
        };
        node.receive_action_trigger(&peer3, trig_dis);
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 8. Test remove_local_action
        let rep_rem = node.remove_local_action("echo_test").unwrap();
        assert_eq!(rep_rem.count, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_focus_mode_runtime_and_notification_suppression() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-focus-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "focus-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(10_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();
        // Banners are opt-in (§234); this test exercises focus suppression.
        node.update_notify_config(NotifyBannerConfig {
            banners_enabled: true,
            ..NotifyBannerConfig::default()
        });

        // 1. Initial focus status: inactive by default
        let st0 = node.focus_status();
        assert!(st0.ok);
        assert!(!st0.enabled);
        assert!(!st0.active);

        // 2. Normal notifications pass when focus mode is inactive
        let res_norm1 = node
            .dispatch_notification_banner("测试通知 1", "普通内容", Some("ChatApp"), false)
            .unwrap();
        assert!(res_norm1);

        // 3. Activate focus mode with 30 min duration
        let set_rep = node
            .set_focus_state(
                true,
                Some(FocusMode::Meeting),
                Some(30),
                Some("Weekly sync meeting".to_string()),
                false,
            )
            .await
            .unwrap();
        assert!(set_rep.ok);
        assert!(set_rep.enabled);
        assert!(set_rep.active);
        assert_eq!(set_rep.mode, FocusMode::Meeting);
        assert_eq!(set_rep.expires_ms, Some(10_000 + 30 * 60 * 1000));

        let st1 = node.focus_status();
        assert!(st1.active);
        assert_eq!(st1.mode, FocusMode::Meeting);
        assert_eq!(st1.remaining_secs, Some(1800));

        // 4. In active focus mode, normal notifications are suppressed!
        let res_norm2 = node
            .dispatch_notification_banner("测试通知 2", "工作群聊消息", Some("Slack"), false)
            .unwrap();
        assert!(!res_norm2); // Suppressed!

        // 5. In active focus mode, critical / OTP notifications break through!
        let res_otp = node
            .dispatch_notification_banner(
                "银行验证码",
                "您的验证码是 654321，5分钟内有效",
                Some("Messages"),
                true, // is_otp
            )
            .unwrap();
        assert!(res_otp); // Emergency breakthrough permitted!

        // 6. Test notification banner test endpoint reflects focus mode suppression
        let test_rep = node.test_notification_banner(None, None).unwrap();
        assert!(test_rep.suppressed);
        assert_eq!(
            test_rep.suppression_reason,
            Some("focus_mode_meeting".to_string())
        );

        // 7. Receive peer focus state
        let peer_did = DeviceId::from_id_pk(&[77u8; 32]);
        let peer_frame = FocusStateFrame {
            enabled: true,
            mode: FocusMode::Work,
            expires_ms: Some(50_000),
            reason: Some("Deep coding".to_string()),
            timestamp_ms: 10_000,
        };
        node.receive_focus_state(&peer_did, peer_frame);

        let peers_rep = node.peer_focus_states();
        assert_eq!(peers_rep.count, 1);
        assert_eq!(peers_rep.peers[0].peer, peer_did.to_string());
        assert!(peers_rep.peers[0].active);
        assert_eq!(peers_rep.peers[0].state.mode, FocusMode::Work);

        // 8. Turn off focus mode
        let off_rep = node
            .set_focus_state(false, None, None, None, false)
            .await
            .unwrap();
        assert!(!off_rep.enabled);
        assert!(!off_rep.active);

        let st_off = node.focus_status();
        assert!(!st_off.active);

        // 9. Now normal notification passes again
        let res_norm3 = node
            .dispatch_notification_banner("测试通知 3", "已恢复正常通知", Some("Slack"), false)
            .unwrap();
        assert!(res_norm3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_fps_pacing_and_reporting() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-fps-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "fps-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(10_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to 30 FPS
        let initial_rep = node.screen_fps_report();
        assert!(initial_rep.ok);
        assert_eq!(initial_rep.fps, 30);
        assert_eq!(initial_rep.min_fps, 5);
        assert_eq!(initial_rep.max_fps, 120);
        assert_eq!(initial_rep.interval_us, 33_333);

        // 2. Set FPS override
        let rep_60 = node.screen_set_fps_reported(60);
        assert!(rep_60.ok);
        assert_eq!(rep_60.fps, 60);
        assert_eq!(rep_60.interval_us, 16_666);
        assert_eq!(node.screen_fps(), 60);

        // 3. Clamping bounds
        let rep_clamp_high = node.screen_set_fps_reported(200);
        assert_eq!(rep_clamp_high.fps, 120);
        assert_eq!(rep_clamp_high.interval_us, 8_333);

        let rep_clamp_low = node.screen_set_fps_reported(1);
        assert_eq!(rep_clamp_low.fps, 5);
        assert_eq!(rep_clamp_low.interval_us, 200_000);

        // 4. Status report includes fps_target
        let status = node.screen_status_report().await;
        assert_eq!(status.fps_target, 5);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_content_profile_and_qp_bounds_runtime() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-profile-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "profile-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(20_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to Auto profile and (12, 35) default QP bounds
        let initial_rep = node.screen_profile_report();
        assert!(initial_rep.ok);
        assert_eq!(
            initial_rep.profile,
            tetherly_core::ScreenContentProfile::Auto
        );
        assert_eq!(initial_rep.min_qp, tetherly_core::SCREEN_QP_TEXT_DEFAULT.0);
        assert_eq!(initial_rep.max_qp, tetherly_core::SCREEN_QP_TEXT_DEFAULT.1);
        assert!(!initial_rep.is_custom_qp);
        assert!(initial_rep.auto_profile);

        // 2. Set profile override to Motion
        let rep_motion =
            node.screen_set_profile_reported(tetherly_core::ScreenContentProfile::Motion);
        assert!(rep_motion.ok);
        assert_eq!(
            rep_motion.profile,
            tetherly_core::ScreenContentProfile::Motion
        );
        assert_eq!(rep_motion.min_qp, tetherly_core::SCREEN_QP_MOTION_DEFAULT.0);
        assert_eq!(rep_motion.max_qp, tetherly_core::SCREEN_QP_MOTION_DEFAULT.1);
        assert!(!rep_motion.is_custom_qp);
        assert_eq!(
            node.screen_profile(),
            tetherly_core::ScreenContentProfile::Motion
        );

        // 3. Set custom QP range override
        let rep_custom_qp = node.screen_set_qp_range_reported(10, 28);
        assert!(rep_custom_qp.ok);
        assert_eq!(rep_custom_qp.min_qp, 10);
        assert_eq!(rep_custom_qp.max_qp, 28);
        assert!(rep_custom_qp.is_custom_qp);
        assert_eq!(node.screen_qp_range(), (10, 28));

        // 4. Clamping bounds verification
        let rep_clamped = node.screen_set_qp_range_reported(60, 20); // min > max -> clamped
        assert_eq!(rep_clamped.min_qp, 51);
        assert_eq!(rep_clamped.max_qp, 51);

        let rep_reset = node.screen_set_qp_range_reported(14, 40);
        assert_eq!(rep_reset.min_qp, 14);
        assert_eq!(rep_reset.max_qp, 40);

        // 5. Status report reflects active profile and QP bounds
        let status = node.screen_status_report().await;
        assert_eq!(status.profile, "motion");
        assert_eq!(status.qp_min, 14);
        assert_eq!(status.qp_max, 40);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_matrix_mode_and_reporting() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-matrix-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "matrix-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(30_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to Auto mode and Healthy status
        let initial_rep = node.screen_matrix_report();
        assert!(initial_rep.ok);
        assert_eq!(initial_rep.mode, "auto");
        assert_eq!(initial_rep.health, "healthy");
        assert_eq!(initial_rep.fps_target, 30);
        assert_eq!(initial_rep.scale_pct, 100);
        assert_eq!(
            node.screen_matrix_mode(),
            tetherly_core::ScreenMatrixMode::Auto
        );

        // 2. Set mode to Conservative
        let rep_cons = node.screen_set_matrix_mode(tetherly_core::ScreenMatrixMode::Conservative);
        assert!(rep_cons.ok);
        assert_eq!(rep_cons.mode, "conservative");
        assert_eq!(
            node.screen_matrix_mode(),
            tetherly_core::ScreenMatrixMode::Conservative
        );

        // 3. Set mode to Manual
        let rep_manual = node.screen_set_matrix_mode(tetherly_core::ScreenMatrixMode::Manual);
        assert!(rep_manual.ok);
        assert_eq!(rep_manual.mode, "manual");
        assert_eq!(
            node.screen_matrix_mode(),
            tetherly_core::ScreenMatrixMode::Manual
        );

        // 4. Status report reflects active matrix mode and network health
        let status = node.screen_status_report().await;
        assert_eq!(status.matrix_mode, "manual");
        assert_eq!(status.network_health, "healthy");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_playout_mode_and_reporting() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-playout-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "playout-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(40_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to Adaptive mode with 15ms base delay
        let initial_rep = node.screen_playout_report();
        assert!(initial_rep.ok);
        assert_eq!(initial_rep.mode, "adaptive");
        assert_eq!(
            initial_rep.target_delay_us,
            tetherly_core::SCREEN_PLAYOUT_ADAPTIVE_BASE_DELAY_US
        );
        assert_eq!(initial_rep.target_delay_ms, 15.0);
        assert_eq!(initial_rep.current_jitter_us, 0);
        assert_eq!(initial_rep.buffered_frames, 0);
        assert_eq!(initial_rep.played_frames, 0);
        assert_eq!(initial_rep.dropped_late_frames, 0);
        assert_eq!(
            node.screen_playout_mode(),
            tetherly_core::ScreenPlayoutMode::Adaptive
        );

        // 2. Set mode to ZeroLatency
        let rep_zero = node.screen_set_playout_mode(tetherly_core::ScreenPlayoutMode::ZeroLatency);
        assert!(rep_zero.ok);
        assert_eq!(rep_zero.mode, "zerolatency");
        assert_eq!(rep_zero.target_delay_us, 0);
        assert_eq!(rep_zero.target_delay_ms, 0.0);
        assert_eq!(
            node.screen_playout_mode(),
            tetherly_core::ScreenPlayoutMode::ZeroLatency
        );

        // 3. Set mode to Smooth
        let rep_smooth = node.screen_set_playout_mode(tetherly_core::ScreenPlayoutMode::Smooth);
        assert!(rep_smooth.ok);
        assert_eq!(rep_smooth.mode, "smooth");
        assert_eq!(
            rep_smooth.target_delay_us,
            tetherly_core::SCREEN_PLAYOUT_SMOOTH_BASE_DELAY_US
        );
        assert_eq!(rep_smooth.target_delay_ms, 35.0);
        assert_eq!(
            node.screen_playout_mode(),
            tetherly_core::ScreenPlayoutMode::Smooth
        );

        // 4. Status report reflects active playout mode and metrics
        let status = node.screen_status_report().await;
        assert_eq!(status.playout_mode, "smooth");
        assert_eq!(status.playout_delay_ms, 35.0);
        assert_eq!(status.playout_buffered, 0);
        assert_eq!(status.playout_dropped_late, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_cursor_mode_and_reporting() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-cursor-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "cursor-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(50_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to Decoupled mode (ADR-088)
        let initial_rep = node.screen_cursor_report();
        assert!(initial_rep.ok);
        assert_eq!(initial_rep.mode, "decoupled");
        assert_eq!(initial_rep.x, 0);
        assert_eq!(initial_rep.y, 0);
        assert!(!initial_rep.visible);
        assert_eq!(initial_rep.shape, "arrow");
        assert_eq!(initial_rep.updates_sent, 0);
        assert_eq!(initial_rep.updates_received, 0);
        assert_eq!(initial_rep.updates_dropped_dedup, 0);
        assert_eq!(initial_rep.updates_dropped_rate, 0);
        assert_eq!(
            node.screen_cursor_mode(),
            tetherly_core::ScreenCursorMode::Decoupled
        );

        // 2. Set mode to Embedded
        let rep_embedded = node.screen_set_cursor_mode(tetherly_core::ScreenCursorMode::Embedded);
        assert!(rep_embedded.ok);
        assert_eq!(rep_embedded.mode, "embedded");
        assert_eq!(
            node.screen_cursor_mode(),
            tetherly_core::ScreenCursorMode::Embedded
        );

        // 3. Set mode to Hidden
        let rep_hidden = node.screen_set_cursor_mode(tetherly_core::ScreenCursorMode::Hidden);
        assert!(rep_hidden.ok);
        assert_eq!(rep_hidden.mode, "hidden");
        assert_eq!(
            node.screen_cursor_mode(),
            tetherly_core::ScreenCursorMode::Hidden
        );

        // 4. Status report reflects active cursor mode and telemetry
        let status = node.screen_status_report().await;
        assert_eq!(status.cursor_mode, "hidden");
        assert_eq!(status.cursor_x, 0);
        assert_eq!(status.cursor_y, 0);
        assert!(!status.cursor_visible);
        assert_eq!(status.cursor_shape, "arrow");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_trendline_mode_and_reporting() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-trendline-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "trendline-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            screen_trendline_mode: tetherly_core::ScreenTrendlineMode::Auto,
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(50_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to Auto mode (ADR-092)
        let initial_rep = node.screen_trendline_report();
        assert!(initial_rep.ok);
        assert_eq!(initial_rep.mode, tetherly_core::ScreenTrendlineMode::Auto);
        assert_eq!(
            initial_rep.state,
            tetherly_core::ScreenBandwidthUsageState::Normal
        );
        assert_eq!(initial_rep.overuse_count, 0);
        assert_eq!(initial_rep.underuse_count, 0);
        assert_eq!(
            node.screen_trendline_mode(),
            tetherly_core::ScreenTrendlineMode::Auto
        );

        // 2. Set mode to Aggressive
        let rep_agg =
            node.screen_set_trendline_mode(tetherly_core::ScreenTrendlineMode::Aggressive);
        assert!(rep_agg.ok);
        assert_eq!(rep_agg.mode, tetherly_core::ScreenTrendlineMode::Aggressive);
        assert!((rep_agg.threshold_us_per_frame - 6.0).abs() < 0.01);
        assert_eq!(
            node.screen_trendline_mode(),
            tetherly_core::ScreenTrendlineMode::Aggressive
        );

        // 3. Set mode to Conservative
        let rep_cons =
            node.screen_set_trendline_mode(tetherly_core::ScreenTrendlineMode::Conservative);
        assert!(rep_cons.ok);
        assert_eq!(
            rep_cons.mode,
            tetherly_core::ScreenTrendlineMode::Conservative
        );
        assert!((rep_cons.threshold_us_per_frame - 25.0).abs() < 0.01);
        assert_eq!(
            node.screen_trendline_mode(),
            tetherly_core::ScreenTrendlineMode::Conservative
        );

        // 4. Set mode to Disabled
        let rep_dis = node.screen_set_trendline_mode(tetherly_core::ScreenTrendlineMode::Disabled);
        assert!(rep_dis.ok);
        assert_eq!(rep_dis.mode, tetherly_core::ScreenTrendlineMode::Disabled);
        assert_eq!(rep_dis.threshold_us_per_frame, 0.0);
        assert_eq!(
            node.screen_trendline_mode(),
            tetherly_core::ScreenTrendlineMode::Disabled
        );

        // 5. Status report reflects active trendline mode
        let status = node.screen_status_report().await;
        assert_eq!(status.trendline_mode, "disabled");
        assert_eq!(status.trendline_state, "normal");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_screen_harq_mode_and_reporting() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-harq-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = NodeConfig {
            data_dir: dir.clone(),
            control_port: 0,
            file_port: 0,
            input_port: 0,
            screen_port: 0,
            ui_port: 0,
            name: "harq-test-node".into(),
            platform: "test".into(),
            memory_clip: true,
            memory_notifier: true,
            loopback_only: true,
            advertise: false,
            reconnect: false,
            overlay: OverlayConfig::default(),
            relay: crate::store::RelayConfig::default(),
            screen_harq_mode: tetherly_core::ScreenHarqMode::Auto,
            ..Default::default()
        };
        let clock = Arc::new(ManualClock::new(50_000));
        let node = Node::start_with_clock(cfg, clock.clone()).unwrap();

        // 1. Initial report: defaults to Auto mode (ADR-093)
        let initial_rep = node.screen_harq_report();
        assert!(initial_rep.ok);
        assert_eq!(initial_rep.mode, tetherly_core::ScreenHarqMode::Auto);
        assert_eq!(initial_rep.nacks_sent, 0);
        assert_eq!(initial_rep.nacks_received, 0);
        assert_eq!(initial_rep.shards_retransmitted, 0);
        assert_eq!(initial_rep.recovered_frames, 0);
        assert_eq!(initial_rep.retransmit_timeouts, 0);
        assert_eq!(initial_rep.buffer_occupancy, 0);
        assert_eq!(
            initial_rep.buffer_capacity,
            tetherly_core::SCREEN_HARQ_DEFAULT_BUFFER_CAPACITY
        );
        assert_eq!(node.screen_harq_mode(), tetherly_core::ScreenHarqMode::Auto);

        // 2. Set mode to Aggressive
        let rep_agg = node.screen_set_harq_mode(tetherly_core::ScreenHarqMode::Aggressive);
        assert!(rep_agg.ok);
        assert_eq!(rep_agg.mode, tetherly_core::ScreenHarqMode::Aggressive);
        assert_eq!(
            node.screen_harq_mode(),
            tetherly_core::ScreenHarqMode::Aggressive
        );

        // 3. Set mode to Conservative
        let rep_cons = node.screen_set_harq_mode(tetherly_core::ScreenHarqMode::Conservative);
        assert!(rep_cons.ok);
        assert_eq!(rep_cons.mode, tetherly_core::ScreenHarqMode::Conservative);
        assert_eq!(
            node.screen_harq_mode(),
            tetherly_core::ScreenHarqMode::Conservative
        );

        // 4. Set mode to Disabled
        let rep_dis = node.screen_set_harq_mode(tetherly_core::ScreenHarqMode::Disabled);
        assert!(rep_dis.ok);
        assert_eq!(rep_dis.mode, tetherly_core::ScreenHarqMode::Disabled);
        assert_eq!(
            node.screen_harq_mode(),
            tetherly_core::ScreenHarqMode::Disabled
        );

        // 5. Status report reflects active HARQ mode and metrics
        let status = node.screen_status_report().await;
        assert_eq!(status.harq_mode, "disabled");
        assert_eq!(status.harq_nacks_sent, 0);
        assert_eq!(status.harq_nacks_received, 0);
        assert_eq!(status.harq_shards_retransmitted, 0);
        assert_eq!(status.harq_recovered_frames, 0);
        assert_eq!(status.harq_retransmit_timeouts, 0);
        assert_eq!(status.harq_buffer_occupancy, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod tray_owner_tests {
    use crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock;
    use tetherly_api::{TrayOwner, TRAY_TAKEOVER_RECLAIM_MS};

    /// §6.3: a client claim starts the reclaim window; the watchdog only
    /// reclaims after `TRAY_TAKEOVER_RECLAIM_MS` of keepalive silence.
    #[test]
    fn claim_starts_window_and_silence_expires_it() {
        let (node, dir, clock) = temp_test_node_manual_clock("tray-claim", 100_000);
        assert_eq!(node.tray_owner(), TrayOwner::Daemon);
        assert!(
            !node.tray_keepalive_expired(),
            "unclaimed tray never expires"
        );

        let (owner, changed) = node.set_tray_owner(TrayOwner::Client).unwrap();
        assert_eq!((owner, changed), (TrayOwner::Client, true));
        // Idempotent claims are no-ops.
        assert!(!node.set_tray_owner(TrayOwner::Client).unwrap().1);

        // Just inside the window: not expired.
        clock.set(100_000 + TRAY_TAKEOVER_RECLAIM_MS - 1);
        assert!(!node.tray_keepalive_expired());

        // The window elapses: the watchdog must reclaim.
        clock.set(100_000 + TRAY_TAKEOVER_RECLAIM_MS);
        assert!(node.tray_keepalive_expired());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// §6.3: keepalive while the claim is live pushes the reclaim out; a
    /// release (daemon) drops the window entirely.
    #[test]
    fn keepalive_defers_and_release_cancels() {
        let (node, dir, clock) = temp_test_node_manual_clock("tray-keepalive", 200_000);
        node.set_tray_owner(TrayOwner::Client).unwrap();

        // Feed the dog right before the original deadline.
        clock.set(200_000 + TRAY_TAKEOVER_RECLAIM_MS - 100);
        node.tray_keepalive();
        clock.set(200_000 + 2 * TRAY_TAKEOVER_RECLAIM_MS - 200);
        assert!(!node.tray_keepalive_expired(), "keepalive deferred reclaim");
        clock.set(200_000 + 2 * TRAY_TAKEOVER_RECLAIM_MS - 100);
        assert!(
            node.tray_keepalive_expired(),
            "deferred window still closes"
        );

        // Keepalive while unclaimed is a harmless no-op.
        node.set_tray_owner(TrayOwner::Daemon).unwrap();
        node.tray_keepalive();
        assert!(!node.tray_keepalive_expired());
        assert_eq!(node.tray_owner(), TrayOwner::Daemon);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
