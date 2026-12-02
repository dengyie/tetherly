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
