// SPDX-License-Identifier: Apache-2.0 OR MIT
use super::*;

/// v0.2.89: shelf paths parse to exactly one item / one fetch target.
#[test]
fn shelf_paths_parse_strictly() {
    assert_eq!(shelf_item("/api/v1/shelf/ab12"), Some("ab12".into()));
    assert_eq!(shelf_item("/api/v1/shelf/"), None);
    assert_eq!(shelf_item("/api/v1/shelf/a/b"), None);
    assert_eq!(
        shelf_fetch_action("/api/v1/shelf/tdev_x/ab12/fetch"),
        Some(("tdev_x".into(), "ab12".into()))
    );
    assert_eq!(shelf_fetch_action("/api/v1/shelf/tdev_x/ab12"), None);
    assert_eq!(
        shelf_fetch_action("/api/v1/shelf/tdev_x/ab12/fetch/x"),
        None
    );
    assert_eq!(shelf_fetch_action("/api/v1/shelf//ab12/fetch"), None);
    assert!(allowed("/api/v1/shelf").is_some());
    assert_eq!(allowed("/api/v1/shelf/ab12"), Some(&["DELETE"][..]));
    assert_eq!(allowed("/api/v1/drag/probe"), Some(&["POST"][..]));
    assert_eq!(allowed("/api/v1/drag/native/poll"), Some(&["POST"][..]));
    assert_eq!(allowed("/api/v1/drag/native/result"), Some(&["POST"][..]));
}

/// P3: open-path redaction is tier-gated — only Admin keeps the absolute
/// path, lower tiers see an inbox-relative name.
#[test]
fn inbox_open_path_is_redacted_below_admin() {
    use crate::apitoken::Tier;
    assert_eq!(
        redact_inbox_open_path(Some(Tier::Admin), Some("a.txt"), "/real/inbox/a.txt"),
        "/real/inbox/a.txt"
    );
    assert_eq!(
        redact_inbox_open_path(Some(Tier::Write), Some("a.txt"), "/real/inbox/a.txt"),
        "inbox/a.txt"
    );
    assert_eq!(
        redact_inbox_open_path(Some(Tier::Read), None, "/real/inbox"),
        "inbox"
    );
    assert_eq!(redact_inbox_open_path(None, None, "/real/inbox"), "inbox");
}

/// §157: every CoreError a v1 route can surface maps onto the class its
/// legacy route used — client faults never come back as 500.
#[test]
fn core_error_maps_each_variant_to_its_legacy_class() {
    use tetherly_api::ErrorCode as C;
    let class = |e: CoreError| core_error(e).code;
    assert_eq!(
        class(CoreError::PeerNotFound("x".into())),
        C::NotFound.http_status()
    );
    assert_eq!(class(CoreError::UnknownTransfer), C::NotFound.http_status());
    assert_eq!(
        class(CoreError::File("file not found: x".into())),
        C::NotFound.http_status()
    );
    assert_eq!(
        class(CoreError::UnsafeFileName),
        C::BadRequest.http_status()
    );
    assert_eq!(
        class(CoreError::OpenRefused("no app".into())),
        C::BadRequest.http_status()
    );
    assert_eq!(class(CoreError::InvalidPin), C::BadRequest.http_status());
    assert_eq!(
        class(CoreError::NoConnectedPeer),
        C::Conflict.http_status(),
        "caller-state errors are 409, not 500 (legacy said 400)"
    );
    assert_eq!(class(CoreError::PingTimeout), C::Conflict.http_status());
    assert_eq!(
        class(CoreError::FileTooLarge(9)),
        C::PayloadTooLarge.http_status()
    );
    assert_eq!(class(CoreError::NoConnectedPeer), C::Conflict.http_status());
    assert_eq!(
        class(CoreError::File("disk full".into())),
        C::Internal.http_status(),
        "genuinely unexpected faults stay 500"
    );
    assert_eq!(
        class(CoreError::Json("bad".into())),
        C::Internal.http_status()
    );
}

/// §157: path-item helpers percent-decode their segment, so aliases with
/// spaces or UTF-8 are addressable (legacy query-param parity).
#[test]
fn path_item_helpers_decode_percent_escapes() {
    assert_eq!(
        device_item("/api/v1/devices/mac%20book%20pro").as_deref(),
        Some("mac book pro")
    );
    assert_eq!(
        profile_item("/api/v1/profiles/%E6%9C%BA%E6%88%BF").as_deref(),
        Some("机房")
    );
    assert_eq!(
        device_item("/api/v1/devices/a/b"),
        None,
        "multi-segment stays unrouted"
    );
    assert_eq!(
        inbox_open_action("/api/v1/inbox/re%20port.pdf/open").as_deref(),
        Some("re port.pdf")
    );
    assert_eq!(
        inbox_item("/api/v1/inbox/"),
        None,
        "empty name is not an item"
    );
}

#[test]
fn patch_device_sets_and_clears_alias() {
    use crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock;
    use tetherly_core::{DeviceId, TrustedPeer};

    let (node, dir, _) = temp_test_node_manual_clock("v1-patch-alias", 1_000);
    let peer_id = DeviceId::from_id_pk(&[42u8; 32]);
    node.put_trusted_peer_for_test(TrustedPeer {
        device_id: peer_id.clone(),
        id_pk: [42u8; 32],
        n_pk: [43u8; 32],
        alias: peer_id.to_string(),
        paired_at: 1,
        revoked: false,
    });

    // Set UTF-8 Chinese alias -> returned in Device JSON and persisted.
    let res_set = devices_mesh::patch_device(
        &node,
        peer_id.as_str(),
        br#"{"alias":"  \u8054\u901a\u4e91Win  "}"#,
    )
    .expect("patch set alias ok");
    assert_eq!(res_set.code, 200);
    let dev_set: tetherly_api::Device = serde_json::from_slice(&res_set.body).unwrap();
    assert_eq!(dev_set.alias.as_deref(), Some("联通云Win"));
    assert_eq!(node.peer_alias(&peer_id).as_deref(), Some("联通云Win"));

    // Clear alias back to empty -> returns 200 with alias=None.
    let res_clr = devices_mesh::patch_device(&node, peer_id.as_str(), br#"{"alias":""}"#)
        .expect("patch clear alias ok");
    assert_eq!(res_clr.code, 200);
    let dev_clr: tetherly_api::Device = serde_json::from_slice(&res_clr.body).unwrap();
    assert_eq!(dev_clr.alias, None);
    assert_eq!(node.peer_alias(&peer_id), None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn put_topology_layout_and_replace_other_edges_work() {
    use crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock;
    use tetherly_core::{DeviceId, DisplayEdge, TrustedPeer};

    assert_eq!(allowed("/api/v1/topology/layout"), Some(&["PUT"][..]));

    let (node, dir, _) = temp_test_node_manual_clock("v1-put-layout", 2_000);
    let peer_a = DeviceId::from_id_pk(&[11u8; 32]);
    let peer_b = DeviceId::from_id_pk(&[22u8; 32]);
    for (pk, did) in [([11u8; 32], &peer_a), ([22u8; 32], &peer_b)] {
        node.put_trusted_peer_for_test(TrustedPeer {
            device_id: did.clone(),
            id_pk: pk,
            n_pk: [pk[0] + 1; 32],
            alias: String::new(),
            paired_at: 1,
            revoked: false,
        });
    }

    // Put atomic 2-edge layout.
    let body = serde_json::json!({
        "edges": [
            { "edge": "right", "peer": peer_a.as_str(), "peer_edge": "left", "offset": 12 },
            { "edge": "left", "peer": peer_b.as_str(), "peer_edge": "right", "offset": -8 }
        ]
    });
    let res = devices_mesh::put_topology_layout(&node, body.to_string().as_bytes())
        .await
        .expect("put layout ok");
    assert_eq!(res.code, 200);
    let rep: tetherly_api::TopologyLayoutPutReport = serde_json::from_slice(&res.body).unwrap();
    assert!(rep.ok);
    assert_eq!(rep.neighbors_count, 2);
    assert!(rep.conflicts.is_empty());

    let layout = node.topology_layout();
    assert_eq!(
        layout
            .neighbors
            .get(&DisplayEdge::Right)
            .map(|n| n.peer_id.as_str()),
        Some(peer_a.as_str())
    );
    assert_eq!(
        layout
            .neighbors
            .get(&DisplayEdge::Left)
            .map(|n| n.peer_id.as_str()),
        Some(peer_b.as_str())
    );

    // Self-link inside PUT /api/v1/topology/layout is rejected cleanly with 400.
    let self_id = node.health_report().device_id;
    let bad_body = serde_json::json!({
        "edges": [
            { "edge": "top", "peer": self_id }
        ]
    });
    let err_res = devices_mesh::put_topology_layout(&node, bad_body.to_string().as_bytes())
        .await
        .unwrap_err();
    assert_eq!(err_res.code, 400);

    // POST /api/v1/topology/links with replace_other_edges: true replaces both previous edges.
    let link_body = serde_json::json!({
        "edge": "bottom",
        "peer": peer_a.as_str(),
        "peer_edge": "top",
        "replace_other_edges": true
    });
    let link_res = devices_mesh::post_topology_link(&node, link_body.to_string().as_bytes())
        .await
        .expect("post link with replace_other_edges ok");
    assert_eq!(link_res.code, 200);
    let link_rep: tetherly_api::TopologyLinkReport =
        serde_json::from_slice(&link_res.body).unwrap();
    assert_eq!(link_rep.edge, "bottom");
    assert_eq!(link_rep.peer_id, peer_a.as_str());
    assert_eq!(link_rep.peer_edge, "top");

    let after = node.topology_layout();
    assert_eq!(after.neighbors.len(), 1);
    assert_eq!(
        after
            .neighbors
            .get(&DisplayEdge::Bottom)
            .map(|n| n.peer_id.as_str()),
        Some(peer_a.as_str())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn airplay_start_allows_write_tier_without_custom_binary_and_rejects_custom_binary() {
    use crate::apitoken::Tier;
    use crate::runtime::clipboard_policy_tests::temp_test_node_manual_clock;

    let (node, dir, _) = temp_test_node_manual_clock("v1-airplay-tier", 3_000);
    let hub = EventHub::new(0);

    // Write tier with empty/omitted binary_path passes auth (reaches airplay_start_v1, not 403).
    let res_write_default = route(
        "POST",
        "/api/v1/airplay/start",
        None,
        br#"{"service_name":"MyMac"}"#,
        &node,
        &hub,
        Some(Tier::Write),
    )
    .await;
    assert_ne!(
        res_write_default.code, 403,
        "client.token must not be rejected with 403 when binary_path is omitted"
    );

    // Write tier supplying a custom binary_path must be forbidden (403).
    let res_write_custom = route(
        "POST",
        "/api/v1/airplay/start",
        None,
        br#"{"binary_path":"/tmp/custom-uxplay"}"#,
        &node,
        &hub,
        Some(Tier::Write),
    )
    .await;
    assert_eq!(res_write_custom.code, 403);

    // Write tier on /api/v1/airplay/stop succeeds with 200.
    let res_stop = route(
        "POST",
        "/api/v1/airplay/stop",
        None,
        b"{}",
        &node,
        &hub,
        Some(Tier::Write),
    )
    .await;
    assert_eq!(res_stop.code, 200);

    // Admin tier with custom binary_path passes route auth check (falls through to core validation, not 403).
    let res_admin_custom = route(
        "POST",
        "/api/v1/airplay/start",
        None,
        br#"{"binary_path":"/tmp/nonexistent-uxplay"}"#,
        &node,
        &hub,
        Some(Tier::Admin),
    )
    .await;
    assert_ne!(res_admin_custom.code, 403);

    node.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
