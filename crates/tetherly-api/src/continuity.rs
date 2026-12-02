// SPDX-License-Identifier: Apache-2.0 OR MIT
use serde::{Deserialize, Serialize};

// ---- §161: notify / reply / OTP domain ----

/// `POST /notify` request: push a desktop notification text to a peer.
/// Without `peer`, the single connected peer is used (legacy ambiguity rules).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifySendRequest {
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
}

/// `POST /notify` report: the peer the notification was delivered to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifySendReport {
    pub peer: String,
}

/// One notification candidate (legacy `CandidateViewDto` shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyCandidate {
    pub id: String,
    pub source: String,
    pub app_id: String,
    pub app_name: String,
    pub uid: String,
    pub title: String,
    pub has_otp: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub expires_ms: u64,
    pub actions: Vec<String>,
}

/// `GET /notify/candidates` — active candidates (count from the array).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyCandidates {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    pub candidates: Vec<NotifyCandidate>,
}

/// One queued inbound reply (no text — the no-content rule).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyReplyDto {
    pub id: String,
    pub source: String,
    pub app_id: String,
    pub uid: String,
}

/// `GET /notify/replies` — queued inbound replies (count from the array).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyReplies {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    pub replies: Vec<NotifyReplyDto>,
}

/// `POST /notify/otp` report: the extracted OTP for a candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyOtpReport {
    pub id: String,
    pub otp: String,
}

/// Report for copy / insert / reply actions: the action completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyActionReport {
    pub ok: bool,
}

/// `POST /notify/dismissals` request: dismiss by id, by filter, or all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifyDismissRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub all: Option<bool>,
}

/// `POST /notify/dismissals` report: either the single-candidate shape or the
/// batch shape, depending on the request (unlike legacy both fold into one
/// struct; only the relevant fields are populated).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyDismissReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub notified_remote: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub notified_remote_count: Option<u64>,
}

/// `POST /notify/open` report: the URL (or scheme target) that was opened.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyOpenReport {
    pub url: String,
}

/// Request carrying just a candidate id (OTP get / copy / insert / reply
/// take all share this shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifyIdRequest {
    pub id: String,
}

/// `POST /replies` request: the quick reply text typed for a candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifyReplySendRequest {
    pub id: String,
    pub text: String,
}

/// `POST /notify/replies/take` request: hand a queued reply out exactly once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifyReplyTakeRequest {
    pub id: String,
}

/// `POST /notify/replies/take` report: the reply text (only release point).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyReplyTakeReport {
    pub id: String,
    pub uid: String,
    pub app_id: String,
    pub text: String,
}

/// Banner configuration (mirrors `NotifyBannerConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyConfigDto {
    pub banners_enabled: bool,
    pub dnd_mode: NotifyDndMode,
    pub sound_enabled: bool,
    pub mask_otp: bool,
    pub allow_otp_in_dnd: bool,
}

/// DND mode (mirrors the daemon's `DndMode`, snake_case on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum NotifyDndMode {
    Off,
    Silent,
    All,
}

/// `PATCH /notify/config` request: any subset of the banner switches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifyConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub banners_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dnd_mode: Option<NotifyDndMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub sound_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub mask_otp: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub allow_otp_in_dnd: Option<bool>,
}

/// Banner dispatch/suppression counters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyConfigTotals {
    #[cfg_attr(test, ts(type = "number"))]
    pub dispatched: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub suppressed: u64,
}

/// `GET /notify/config` / `PATCH /notify/config` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyConfigReportDto {
    pub config: NotifyConfigDto,
    pub totals: NotifyConfigTotals,
}

/// `POST /notify/test` request: optional title/body override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct NotifyTestRequestDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// `POST /notify/test` report (legacy `ok` folded — always true on 200).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NotifyTestReportDto {
    pub sent: bool,
    pub suppressed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suppression_reason: Option<String>,
    pub message: String,
    pub title: String,
}

// ---- §161: peer message domain ----

/// One direct peer message (legacy `PeerMessage` shape; direction reuses
/// the shared `MessageDirection` enum).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MessageEntry {
    pub id: String,
    pub peer: String,
    pub direction: MessageDirection,
    pub text: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
    pub read: bool,
}

/// `POST /messages` request: send a direct message. Multi-target dispatch
/// (tag/group/device_type/all) reuses the same body; the response then
/// becomes a `MessageDispatchReport` instead of a `MessageSendReport`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MessageSendRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Device form-factor selector (`desktop`/`laptop`/`phone`/`tablet`/
    /// `server`/`cloud`/`other`), matching the daemon's `DeviceType`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub all: Option<bool>,
    pub text: String,
}

/// `POST /messages` single-target report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MessageSendReport {
    pub message: MessageEntry,
}

/// One per-target dispatch outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MessageDispatchItem {
    pub peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST /messages` multi-target report (legacy `selector` label folded into
/// `selector` string form, e.g. `peer:tdev_…` / `tag:lab` / `all_online`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MessageDispatchReport {
    pub selector: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub target_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub success_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub skipped_offline_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub failed_count: u64,
    pub dispatches: Vec<MessageDispatchItem>,
}

/// `GET /messages` query parameters (all optional).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MessageQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub unread_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(type = "boolean | null"))]
    pub mark_read: Option<bool>,
}

/// `GET /messages` report: filtered history (counts from the array where the
/// CLI needs them, but total/unread are engine-side state so they stay).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MessageHistory {
    #[cfg_attr(test, ts(type = "number"))]
    pub total: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub returned: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub unread: u64,
    pub messages: Vec<MessageEntry>,
}

/// `DELETE /messages` request: clear all, or just one peer's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MessageClearRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
}

/// `DELETE /messages` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MessageClearReport {
    pub target: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub cleared_count: u64,
    pub message: String,
}

// ---- §163: clipboard sync domain ----

/// The clipboard auto-sync policy + sync statistics in one flat resource
/// (legacy `ClipboardPolicyReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipPolicyDto {
    /// Sync mode, as the snake_case `ClipSyncMode` string.
    pub mode: String,
    pub sensitive_guard: bool,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// Allowed device form factors, as the `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_payload_bytes: u64,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub auto_clear_timeout_secs: Option<u64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub auto_synced_out_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub auto_synced_in_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub sensitive_blocked_count: u64,
}

/// `PATCH /clip/policy` body: sparse policy fields (absent stays; the
/// `clear_filters` sweep wipes all three allow-lists in one call).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct ClipPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub sensitive_guard: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_payload_bytes: Option<u64>,
    /// JSON `0` also clears the countdown (legacy parity).
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub auto_clear_timeout_secs: Option<u64>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /clip/auto-sync/poll` report: one manual poll tick of the
/// policy engine, with the count of peers the sweep dispatched to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipPollReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub dispatched_peers: u64,
    pub policy: ClipPolicyDto,
}

/// Clipboard state snapshot without leaking plaintext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipStatus {
    pub has_text: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
    #[cfg_attr(test, ts(optional))]
    pub hash: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_seq: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub inbound_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub outbound_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub history_count: u64,
    /// False on hosts with no display server (headless Linux).
    pub clipboard_available: bool,
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// One clipboard sync event in the bounded history (no plaintext).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipHistoryEntry {
    #[cfg_attr(test, ts(type = "number"))]
    pub seq: u64,
    pub source: String,
    /// `"inbound"` or `"outbound"`.
    pub direction: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
    pub hash: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `GET /clip/history` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipHistory {
    #[cfg_attr(test, ts(type = "number"))]
    pub total: usize,
    pub entries: Vec<ClipHistoryEntry>,
}

/// `DELETE /clip` report (clear history + optionally the OS clipboard).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipClearReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub cleared_history_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
    pub clipboard_available: bool,
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// `GET /clip` report: the raw clipboard text (the one plaintext readback).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipContent {
    pub has_text: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
    #[cfg_attr(test, ts(optional))]
    pub hash: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
    pub clipboard_available: bool,
    /// Present only when the OS clipboard port is absent.
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

/// `POST /clip/sync` body: explicit text, or empty to push the current
/// local clipboard; `peer` narrows the single-live-peer implication.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct ClipSyncRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
}

/// `POST /clip/sync` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ClipSyncReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes: u64,
    pub hash: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub sent_peers: u64,
}

// ---- §163: audit trail domain ----

/// One structured audit entry, zero-plaintext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AuditEntryDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
    /// `AuditCategory` snake_case string.
    pub category: String,
    /// `AuditSeverity` snake_case string.
    pub severity: String,
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub target: Option<String>,
    pub summary: String,
    pub success: bool,
}

/// `GET /audit` report: the filtered audit trail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AuditTrail {
    #[cfg_attr(test, ts(type = "number"))]
    pub total: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub returned: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub capacity: usize,
    pub entries: Vec<AuditEntryDto>,
}

/// `GET /audit` query body variant (mirror of the query params).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AuditQuery {
    #[cfg_attr(test, ts(optional))]
    pub category: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub severity: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub limit: Option<u64>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub since: Option<u64>,
}

/// `DELETE /audit` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AuditClearReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub cleared_count: u64,
    pub message: String,
}

// ---- §164: remote action domain ----

/// One locally registered quick-action definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocalActionDto {
    pub id: String,
    pub name: String,
    #[cfg_attr(test, ts(optional))]
    pub description: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub icon: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timeout_secs: u32,
    pub enabled: bool,
}

/// `GET /action/local` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocalActions {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: usize,
    pub actions: Vec<LocalActionDto>,
}

/// One peer-advertised action (metadata only, no command details).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RemoteActionDto {
    pub id: String,
    pub name: String,
    #[cfg_attr(test, ts(optional))]
    pub description: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub icon: Option<String>,
}

/// `GET /action/remote` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RemoteActions {
    pub peer: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: usize,
    pub actions: Vec<RemoteActionDto>,
}

/// `POST /action/local` body: register or replace a local action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct LocalActionRequest {
    pub id: String,
    pub name: String,
    #[cfg_attr(test, ts(optional))]
    pub description: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub icon: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
}

/// `POST /action/remote/refresh` body: ask a connected peer to re-advertise.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct RemoteActionRefreshRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
}

/// `POST /action/trigger` body: trigger one remote action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct ActionTriggerRequest {
    pub peer: String,
    pub action_id: String,
}

/// `POST /action/trigger` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActionTriggerReport {
    pub trigger_id: String,
    pub action_id: String,
    pub target_peer: String,
    pub status: String,
}

/// One recorded remote-action execution result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActionHistoryEntry {
    pub trigger_id: String,
    pub action_id: String,
    pub success: bool,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub exit_code: Option<i32>,
    #[cfg_attr(test, ts(optional))]
    pub output_summary: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub error_message: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub duration_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `GET /action/history` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActionHistory {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: usize,
    pub results: Vec<ActionHistoryEntry>,
}

/// The inbound remote-action governance policy as one flat resource
/// (legacy `ActionPolicyReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActionPolicyDto {
    /// Access mode, as the snake_case `ActionAccessMode` string.
    pub mode: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_timeout_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// Allowed device form factors, as the `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
    pub expose_action_list: bool,
}

/// `PATCH /action/policy` body: sparse policy fields (absent stays; the
/// `clear_filters` sweep wipes all three allow-lists in one call).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct ActionPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_timeout_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub expose_action_list: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

// ---- §164: link benchmark domain ----

/// One active benchmark session's live metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveBenchSessionDto {
    pub session_id: String,
    pub peer_id: String,
    /// `BenchRole` lowercase string (`initiator`/`responder`).
    pub role: String,
    /// `BenchDirection` lowercase string (`push`/`pull`).
    pub direction: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub duration_secs: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub chunk_size: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub chunks_processed: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_transferred: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub last_activity_ms: u64,
}

/// The final/last benchmark measurement frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BenchReportDto {
    pub session_id: String,
    /// `BenchDirection` lowercase string (`push`/`pull`).
    pub direction: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub duration_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub bytes_transferred: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub chunks: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub throughput_mbps: f64,
    #[cfg_attr(test, ts(type = "number"))]
    pub avg_chunk_latency_us: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub jitter_us: u64,
    #[cfg_attr(test, ts(optional))]
    pub stopped_early: Option<bool>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `GET /bench` report: engine status + policy + last measurement
/// (legacy `BenchStatusReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BenchStatus {
    pub active: bool,
    #[cfg_attr(test, ts(optional))]
    pub session: Option<ActiveBenchSessionDto>,
    pub policy: BenchPolicyDto,
    #[cfg_attr(test, ts(optional))]
    pub last_report: Option<BenchReportDto>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /bench/start` and `POST /bench/stop` decision report
/// (legacy `BenchDecisionReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BenchDecision {
    /// `"start"` or `"stop"`.
    pub action: String,
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer_id: Option<String>,
    pub message: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /bench/start` body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct BenchStartRequest {
    pub peer: String,
    /// `push` (default) or `pull`.
    #[serde(default = "default_bench_direction")]
    pub direction: String,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_secs: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub chunk_size: Option<u32>,
}

fn default_bench_direction() -> String {
    "push".to_string()
}

/// The link benchmark governance policy as one flat resource
/// (legacy `BenchPolicyReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BenchPolicyDto {
    pub enabled: bool,
    pub allow_inbound_bench: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_duration_secs: u32,
    /// Soft outbound pacing ceiling (Mbps).
    #[cfg_attr(test, ts(type = "number"))]
    pub max_bandwidth_mbps: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// Allowed device form factors, as the `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /bench/policy` body: sparse policy fields (absent stays; the
/// `clear_filters` sweep wipes all three allow-lists in one call).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct BenchPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_inbound_bench: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_duration_secs: Option<u32>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_bandwidth_mbps: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// Recommended per-channel streaming tiers for one peer link (ADR-073..076).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct StreamingRecommendationDto {
    /// Receiver-side measured throughput the tiers were derived from (Mbps).
    #[cfg_attr(test, ts(type = "number"))]
    pub measured_mbps: f64,
    /// Human-readable tier band (flagship / high / standard / basic / minimal).
    pub tier: String,
    pub display: DisplayTierDto,
    pub camera: CameraTierDto,
    pub audio: AudioTierDto,
    pub mic: MicTierDto,
}

/// Recommended virtual display mode (ADR-073).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DisplayTierDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub width: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub height: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub fps: u32,
}

/// Recommended virtual camera capture profile (ADR-075).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct CameraTierDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub width: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub height: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub fps: u32,
    /// `CameraCodec` string.
    pub codec: String,
}

/// Recommended spatial audio routing profile (ADR-074).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AudioTierDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub sample_rate: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub channels: u32,
    /// `AudioStreamCodec` string.
    pub codec: String,
}

/// Recommended virtual microphone profile (ADR-076).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MicTierDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub sample_rate: u32,
    #[cfg_attr(test, ts(type = "number"))]
    pub channels: u32,
    /// `MicCodec` string.
    pub codec: String,
}

/// `GET /recommendation?peer=` report: one peer's measured link + tiers
/// (legacy `StreamingRecommendationReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RecommendationDto {
    pub peer_id: String,
    pub peer_alias: String,
    /// False when no measurement exists yet (conservative fallback tiers).
    pub has_profile: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub measured_mbps: f64,
    /// `BenchDirection` lowercase string (`push`/`pull`).
    pub direction: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub measured_at_ms: u64,
    pub recommendation: StreamingRecommendationDto,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// One peer's recommendation summary line for the aggregate status view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RecommendationSummaryDto {
    pub peer_id: String,
    pub peer_alias: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub measured_mbps: f64,
    /// `BenchDirection` lowercase string (`push`/`pull`).
    pub direction: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub measured_at_ms: u64,
    pub tier: String,
}

/// `GET /recommendation` report: aggregate across all measured peers
/// (legacy `RecommendationStatusReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RecommendationStatus {
    pub peers: Vec<RecommendationSummaryDto>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

// ---- §165a: battery/power domain ----

/// One battery measurement (local or a peer's broadcast).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BatteryStateDto {
    /// Battery level percentage: 0..=100.
    #[cfg_attr(test, ts(type = "number"))]
    pub battery_level: u8,
    pub is_charging: bool,
    /// `PowerSource` lowercase string (`battery`/`ac`/`wireless`/`unknown`).
    pub power_source: String,
    pub battery_saver: bool,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub health_percent: Option<u8>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `GET /battery/state?peer=` report (legacy `BatteryStatusReport` with the
/// `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BatteryState {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    /// Absent when the target has never broadcast a measurement.
    #[cfg_attr(test, ts(optional))]
    pub state: Option<BatteryStateDto>,
}

/// `PATCH /battery/state` body: sparse local state update.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct BatteryStatePatch {
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub battery_level: Option<u8>,
    #[cfg_attr(test, ts(optional))]
    pub is_charging: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub power_source: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub battery_saver: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub health_percent: Option<u8>,
}

/// The battery governance policy as one flat resource
/// (legacy `BatteryPolicyReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct BatteryPolicyDto {
    #[cfg_attr(test, ts(type = "number"))]
    pub low_battery_threshold: u8,
    #[cfg_attr(test, ts(type = "number"))]
    pub critical_battery_threshold: u8,
    pub alert_on_low_battery: bool,
    pub auto_throttle_on_battery_saver: bool,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// Allowed device form factors, as the `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /battery/policy` body: sparse policy fields (absent stays; the
/// `clear_filters` sweep wipes all three allow-lists in one call).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct BatteryPolicyPatch {
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub low_battery_threshold: Option<u8>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub critical_battery_threshold: Option<u8>,
    #[cfg_attr(test, ts(optional))]
    pub alert_on_low_battery: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub auto_throttle_on_battery_saver: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

// ---- §165a: media control domain ----

/// `POST /media/command` body: one playback command, single peer or
/// selector fan-out (`all`/`tag`/`group`/`device_type`).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MediaCommandRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    /// `play`/`pause`/`play_pause`/`stop`/`next`/`prev`/`seek`/`volume`/`toggle_mute`.
    #[cfg_attr(test, ts(optional))]
    pub command: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub volume: Option<u8>,
    /// Seek offset for `seek` (ms; negative rewinds).
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub offset_ms: Option<i64>,
    #[cfg_attr(test, ts(optional))]
    pub target_player: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub tag: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub group: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub device_type: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub all: Option<bool>,
}

/// `POST /media/command` single-peer result (legacy `MediaCommandSendResult`
/// with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaCommandReport {
    pub id: String,
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    /// Normalized `MediaCommand` wire string (e.g. `play`, `seek:-30000`).
    pub command: String,
    #[cfg_attr(test, ts(optional))]
    pub target_player: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// One peer's slice of a selector fan-out dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaDispatchItem {
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub command_id: Option<String>,
    pub success: bool,
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
}

/// `POST /media/command` selector fan-out report (legacy
/// `MultiMediaCommandReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaCommandMultiReport {
    /// Selector wire string (e.g. `all`, `tag:kiosk`, `type:phone`).
    pub selector: String,
    pub command: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub target_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub success_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub skipped_offline_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub failed_count: usize,
    pub dispatches: Vec<MediaDispatchItem>,
}

/// One media playback state snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaStateDto {
    pub player_id: String,
    /// `PlaybackState` lowercase string (`stopped`/`playing`/`paused`).
    pub state: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub position_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub duration_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub volume_percent: u8,
    pub muted: bool,
    pub can_play: bool,
    pub can_pause: bool,
    pub can_go_next: bool,
    pub can_go_previous: bool,
    pub can_seek: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `GET /media/state?peer=` report (legacy `MediaStatusReport` with the
/// `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaState {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    /// Absent when nothing has been broadcast yet.
    #[cfg_attr(test, ts(optional))]
    pub state: Option<MediaStateDto>,
}

/// `PATCH /media/state` body: sparse local playback state update.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MediaStatePatch {
    #[cfg_attr(test, ts(optional))]
    pub player_id: Option<String>,
    /// `PlaybackState` lowercase string.
    #[cfg_attr(test, ts(optional))]
    pub state: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub title: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub artist: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub album: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub position_ms: Option<u64>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_ms: Option<u64>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub volume_percent: Option<u8>,
    #[cfg_attr(test, ts(optional))]
    pub muted: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub can_play: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub can_pause: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub can_go_next: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub can_go_previous: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub can_seek: Option<bool>,
}

/// `PATCH /media/state` report: the sanitized state after the update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaStateUpdateReport {
    pub state: MediaStateDto,
}

/// The media control policy as one flat resource
/// (legacy `MediaPolicyReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct MediaPolicyDto {
    /// `MediaControlMode` snake_case string (`allow`/`prompt_only`/`disabled`).
    pub mode: String,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// Allowed device form factors, as the `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_volume_limit: u8,
    pub allow_seek: bool,
}

/// `PATCH /media/policy` body: sparse policy fields (absent stays; the
/// `clear_filters` sweep wipes all three allow-lists in one call).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MediaPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_volume_limit: Option<u8>,
    #[cfg_attr(test, ts(optional))]
    pub allow_seek: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

// ---- §165b: handoff domain ----

/// One inbound handoff inbox entry (legacy `HandoffInboxEntryDto`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffInboxEntryDto {
    pub id: String,
    pub from_peer: String,
    #[cfg_attr(test, ts(optional))]
    pub from_alias: Option<String>,
    pub url: String,
    pub title: String,
    pub auto_open_requested: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub received_at_ms: u64,
}

/// `GET /handoff/inbox` report (legacy `HandoffInboxReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffInbox {
    pub count: usize,
    pub entries: Vec<HandoffInboxEntryDto>,
}

/// `POST /handoff/send` single-peer result (legacy `HandoffSendResult`
/// with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffSendReport {
    pub id: String,
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    pub url: String,
    pub title: String,
    pub auto_open_requested: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// One peer's slice of a handoff fan-out dispatch (legacy `PeerHandoffSendItem`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffDispatchItem {
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub id: Option<String>,
    pub success: bool,
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
}

/// `POST /handoff/send` selector fan-out report (legacy
/// `MultiHandoffSendReport` with the `ok` envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffSendMultiReport {
    /// Selector wire string (e.g. `all`, `tag:kiosk`, `type:phone`).
    pub selector: String,
    pub url: String,
    pub title: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub target_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub success_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub skipped_offline_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub failed_count: usize,
    pub dispatches: Vec<HandoffDispatchItem>,
}

/// `POST /handoff/inbox/open` + `POST /handoff/inbox/dismiss` report
/// (legacy `HandoffInboxActionReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffInboxActionReport {
    /// `"open"` or `"dismiss"`.
    pub action: String,
    pub id: String,
    pub remaining: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// `POST /handoff/inbox/clear` report (legacy `HandoffInboxClearReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffInboxClearReport {
    pub cleared_count: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The handoff policy as one flat resource (legacy `HandoffPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct HandoffPolicyDto {
    /// Handoff admission action (`HandoffPolicyAction` snake_case string).
    pub action: String,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_inbox_entries: usize,
}

/// `PATCH /handoff/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct HandoffPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub action: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_inbox_entries: Option<usize>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /handoff/send` body: one link, single peer or selector fan-out.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct HandoffSendRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    pub url: String,
    #[cfg_attr(test, ts(optional))]
    pub title: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub auto_open: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub tag: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub group: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub device_type: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub all: Option<bool>,
}

/// `POST /handoff/inbox/open` + `.../dismiss` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct HandoffInboxActionRequest {
    #[cfg_attr(test, ts(optional))]
    pub id: Option<String>,
}

// ---- §165b: focus domain ----

/// One focus-state frame (legacy `FocusStateFrame` with the mode folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FocusStateDto {
    pub enabled: bool,
    /// `FocusMode` snake_case string (`dnd`/`work`/`meeting`/`sleep`).
    pub mode: String,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub expires_ms: Option<u64>,
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// One peer's focus report (legacy `PeerFocusReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct PeerFocusDto {
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    pub state: FocusStateDto,
    pub active: bool,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub remaining_secs: Option<u64>,
}

/// `GET /focus/peers` report (legacy `PeersFocusReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FocusPeers {
    pub count: usize,
    pub peers: Vec<PeerFocusDto>,
}

/// `GET /focus/state` report: local focus state (legacy `LocalFocusReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FocusState {
    pub state: FocusStateDto,
    pub active: bool,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub remaining_secs: Option<u64>,
}

/// `POST /focus/state` report (legacy `FocusSetReport` with the `ok`
/// envelope folded off).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FocusSetReport {
    pub enabled: bool,
    /// `FocusMode` snake_case string.
    pub mode: String,
    pub active: bool,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub expires_ms: Option<u64>,
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub broadcast_count: usize,
    pub message: String,
}

/// `POST /focus/sync` report (legacy `FocusSyncReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FocusSyncReport {
    pub requested: usize,
    pub responded: usize,
    pub peers: Vec<PeerFocusDto>,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The focus / quiet-hours policy as one flat resource (legacy `FocusPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FocusPolicyDto {
    pub enabled: bool,
    /// `FocusMode` snake_case string.
    pub default_mode: String,
    pub mirror_inbound_focus: bool,
    pub allow_emergency_breakthrough: bool,
    pub quiet_hours_enabled: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub quiet_hours_start_minute: u16,
    #[cfg_attr(test, ts(type = "number"))]
    pub quiet_hours_end_minute: u16,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /focus/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FocusPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub default_mode: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub mirror_inbound_focus: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_emergency_breakthrough: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub quiet_hours_enabled: Option<bool>,
    /// `HH:MM` shorthand folded into minutes on apply.
    #[cfg_attr(test, ts(optional))]
    pub quiet_hours_start: Option<String>,
    /// `HH:MM` shorthand folded into minutes on apply.
    #[cfg_attr(test, ts(optional))]
    pub quiet_hours_end: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub quiet_hours_start_minute: Option<u16>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub quiet_hours_end_minute: Option<u16>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /focus/state` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FocusSetRequest {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<String>,
    /// Duration in minutes (`duration`/`duration_minutes` aliases folded).
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_mins: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub broadcast: Option<bool>,
}

// ---- §165b: locate domain ----

/// One active acoustic locate ring (legacy `ActiveLocateRing`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActiveLocateRingDto {
    pub request_id: String,
    pub initiator_peer: String,
    pub initiator_alias: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub duration_secs: u32,
    /// `LocatePattern` snake_case string (`pulse`/`sos`/`chime`).
    pub pattern: String,
    pub override_silent: bool,
    #[cfg_attr(test, ts(optional))]
    pub message: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub expires_at_ms: u64,
}

/// `GET /locate/status` report (legacy `LocateStatusReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocateStatus {
    pub is_ringing: bool,
    #[cfg_attr(test, ts(optional))]
    pub active_ring: Option<ActiveLocateRingDto>,
    pub policy: LocatePolicyDto,
    pub message: String,
}

/// `POST /locate/ring` report (legacy `LocateRingReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocateRingReport {
    pub request_id: String,
    pub target_peer: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub duration_secs: u32,
    /// `LocatePattern` snake_case string.
    pub pattern: String,
    pub override_silent: bool,
    pub message: String,
}

/// `POST /locate/stop` report (legacy `LocateStopReport` folded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocateStopReport {
    #[cfg_attr(test, ts(optional))]
    pub request_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub target_peer: Option<String>,
    pub reason: String,
    pub message: String,
}

/// The locator policy as one flat resource (legacy `LocatorPolicy`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct LocatePolicyDto {
    pub enabled: bool,
    pub allow_override_silent: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_duration_secs: u32,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    /// `DeviceType` snake_case strings.
    pub allowed_types: Vec<String>,
}

/// `PATCH /locate/policy` body: sparse policy fields.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct LocatePolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allow_override_silent: Option<bool>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_duration_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub clear_filters: Option<bool>,
}

/// `POST /locate/ring` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct LocateRingRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_secs: Option<u32>,
    #[cfg_attr(test, ts(optional))]
    pub pattern: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub override_silent: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub message: Option<String>,
}

/// `POST /locate/stop` body.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct LocateStopRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub request_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub reason: Option<String>,
}

// ---- M2e: activity feed ----

/// Direction of a peer direct message relative to this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum MessageDirection {
    Inbound,
    Outbound,
}

/// Lifecycle status of a resource handoff entry (mirrors the daemon's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum HandoffStatus {
    Pending,
    Opened,
    Dismissed,
    Rejected,
}

/// One notification candidate (ANCS banner, possibly carrying an OTP).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActivityCandidate {
    pub id: String,
    pub source: String,
    pub app_id: String,
    pub app_name: String,
    pub uid: String,
    pub title: String,
    pub has_otp: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub expires_ms: u64,
    pub actions: Vec<String>,
}

/// One quick reply waiting to be picked up (no text — the no-content rule).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActivityReply {
    pub id: String,
    pub source: String,
    pub app_id: String,
    pub uid: String,
}

/// One peer direct message (text included; both directions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActivityMessage {
    pub id: String,
    pub peer: String,
    pub direction: MessageDirection,
    pub text: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
    pub read: bool,
}

/// One resource handoff entry (URL handed over from a peer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ActivityHandoff {
    pub id: String,
    pub sender_id: String,
    pub sender_alias: String,
    pub url: String,
    pub title: String,
    pub status: HandoffStatus,
    #[cfg_attr(test, ts(type = "number"))]
    pub received_ms: u64,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub opened_ms: Option<u64>,
}

/// The activity resource (§4.2 `GET /activity`): the four pending/recent
/// feeds the SPA activity page renders, in one full-state event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Activity {
    pub candidates: Vec<ActivityCandidate>,
    pub replies: Vec<ActivityReply>,
    pub messages: Vec<ActivityMessage>,
    pub handoffs: Vec<ActivityHandoff>,
}
