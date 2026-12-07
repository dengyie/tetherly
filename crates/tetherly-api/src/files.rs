// SPDX-License-Identifier: Apache-2.0 OR MIT
use crate::*;
use serde::{Deserialize, Serialize};

// ---- M2c: transfers / inbox / layout / settings ----

/// Direction of one file transfer relative to this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum TransferDirection {
    Inbound,
    Outbound,
}

/// Lifecycle phase of one file transfer (mirrors the daemon's report).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TransferPhase {
    Transferring,
    Verifying,
    Completed,
    Failed,
}

/// One file transfer, active or terminal (§4.2 `GET /transfers`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Transfer {
    pub transfer_id: String,
    /// Peer device id (contract device id string, not the raw pubkey id).
    pub peer: String,
    pub direction: TransferDirection,
    pub filename: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub total: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub transferred: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub speed_bps: u64,
    pub phase: TransferPhase,
    pub error: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_ms: u64,
}

/// The transfers resource: counts plus the full list (active and terminal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Transfers {
    #[cfg_attr(test, ts(type = "number"))]
    pub active_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub terminal_count: u64,
    pub transfers: Vec<Transfer>,
    /// §145: session aggregate that rode on the legacy /api/state — moved
    /// onto the transfers resource it belongs to.
    pub stats: TransferStats,
}

/// v0.2.89 shared shelf entry: a file registered for peers to pull. Only
/// metadata — the bytes move when a peer fetches it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ShelfItem {
    pub id: String,
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub mtime_ms: u64,
    /// False once the file changed or vanished since it was registered.
    pub available: bool,
}

/// A connected peer's shelf as last announced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ShelfPeer {
    pub device_id: String,
    pub name: String,
    pub items: Vec<ShelfItem>,
}

/// `GET /api/v1/shelf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Shelf {
    pub mine: Vec<ShelfItem>,
    pub peers: Vec<ShelfPeer>,
}

/// `POST /api/v1/shelf`: register local files by absolute path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ShelfAddRequest {
    pub paths: Vec<String>,
}

/// Result of [`ShelfAddRequest`]: per-path failures do not fail the batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ShelfAddReport {
    pub added: Vec<ShelfItem>,
    pub errors: Vec<String>,
}

/// `POST /api/v1/drag/probe`: the Windows drag probe helper's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DragProbeReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub probe_id: u64,
    pub paths: Vec<String>,
}

/// `POST /api/v1/drag/native/poll` (v0.3.0): the Windows drag source asks
/// about its native drag; also the body of `.../native/result` (`outcome`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NativeDragRequest {
    #[cfg_attr(test, ts(type = "number"))]
    pub drag_id: u64,
    /// Result only: `dropped` | `missed` | `esc` | `released` |
    /// `cancelled` | `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// v0.4.1: the helper's spawn nonce (`--session`). A helper whose
    /// session is not the drag's current one was superseded: its poll
    /// reads `cancel` and its result is not counted. Absent = any helper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub session: Option<u64>,
}

/// Reply to `POST /api/v1/drag/native/poll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct NativeDragStatus {
    /// `pending` | `ready` | `cancel` | `failed`.
    pub state: String,
    /// The controller released the button on this screen.
    pub released: bool,
    /// Final payload paths, once every file name is known.
    pub paths: Vec<String>,
}

/// One file waiting in the incoming inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InboxFile {
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub modified_at_secs: u64,
    pub is_safe: bool,
}

/// The inbox resource (§4.2 `GET /inbox`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Inbox {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_bytes: u64,
    pub files: Vec<InboxFile>,
}

/// One edge of the local display and the peer that lives across it.

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct InboxOpenRequest {
    pub name: String,
}

/// §162a: `POST /inbox/{name}/open` report — the revealed file (or the inbox
/// directory when `name` is null) and where it lives on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct InboxOpenReport {
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    pub path: String,
}

// ---- §162b: file domain (offers / send / outbox / storage / resume) ----

/// One pending incoming file offer (§4.2 `GET /offers` item). Field names
/// mirror the legacy `/api/file/offers` DTO so CLI printers need no reshaping.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileOffer {
    pub transfer_id: String,
    pub filename: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub resume_from: u64,
    pub source: String,
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    pub sha256: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub offered_ms: u64,
}

/// The pending-offers resource: count, the auto-accept master state and the
/// offer list (optionally filtered by `id`/`peer` query).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileOffers {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    pub auto_accept_trusted: bool,
    pub offers: Vec<FileOffer>,
}

/// `POST /offers/accept` | `POST /offers/reject` body: one offer by id, or
/// every pending offer from `peer` with `all`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FileDecisionRequest {
    #[cfg_attr(test, ts(optional))]
    pub id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub all: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
}

/// One accept/reject outcome (single decision inside the batch report).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileDecision {
    pub accepted: bool,
    pub action: String,
    pub transfer_id: String,
    pub peer: String,
    pub filename: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub resume_from: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: u64,
}

/// The decision report: single decision when `id` was given, batch counts +
/// per-offer outcomes when `all`/`peer` was given. Both shapes fold here —
/// `decisions` stays empty on the single path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileDecisionReport {
    #[cfg_attr(test, ts(optional))]
    pub accepted: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub action: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub transfer_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub filename: Option<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub total_bytes: Option<u64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub accepted_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub rejected_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_evaluated: u64,
    pub decisions: Vec<FileDecision>,
}

/// One target outcome of a multi-peer file dispatch (`PeerFileSendItem`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileDispatchItem {
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub transfer_id: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub outbox_id: Option<String>,
    pub success: bool,
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
}

/// `POST /transfers` report for a single-peer send: the content-addressed
/// transfer id plus the resolved target (legacy `/api/file/send` shape).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileSendReport {
    pub transfer_id: String,
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub sha256: Option<String>,
}

/// `POST /transfers/multi` report: one file fanned out to a selector
/// (legacy `/api/file/send-multi` shape, same counts as messages dispatch).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileDispatchReport {
    pub selector: String,
    pub filename: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    pub sha256: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub target_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub success_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub skipped_offline_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub failed_count: u64,
    pub dispatches: Vec<FileDispatchItem>,
}

/// One per-file outcome inside a batch send.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileBatchItem {
    #[cfg_attr(test, ts(optional))]
    pub transfer_id: Option<String>,
    pub name: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    #[cfg_attr(test, ts(optional))]
    pub sha256: Option<String>,
    pub status: String,
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
}

/// `POST /transfers/batch` report: many files to one peer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FileBatchReport {
    pub batch_id: String,
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_files: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub successful_files: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub failed_files: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_bytes: u64,
    pub items: Vec<FileBatchItem>,
}

/// One sent-file record in the outbox ring (`OutboxEntry`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OutboxEntryDto {
    pub id: String,
    pub transfer_id: String,
    pub peer: String,
    #[cfg_attr(test, ts(optional))]
    pub peer_alias: Option<String>,
    pub filename: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    pub sha256: String,
    #[cfg_attr(test, ts(optional))]
    pub source_path: Option<String>,
    /// `pending | sent | failed | cancelled` (lowercase).
    pub status: String,
    #[cfg_attr(test, ts(optional))]
    pub error: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_ms: u64,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub completed_ms: Option<u64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub speed_bps: u64,
}

/// The outbox resource: ring total plus the queried (filtered/capped) page.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Outbox {
    #[cfg_attr(test, ts(type = "number"))]
    pub total: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub returned: u64,
    pub entries: Vec<OutboxEntryDto>,
}

/// `DELETE /outbox` report: how many records the purge dropped.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OutboxClearReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub cleared_count: u64,
    #[cfg_attr(test, ts(optional))]
    pub target_peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub target_status: Option<String>,
}

/// `POST /outbox/{id}/resend` report: the re-offered transfer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OutboxResendReport {
    pub original_id: String,
    pub new_transfer_id: String,
}

/// One resumable transfer marker (memory entry or disk sidecar).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ResumeMarker {
    pub transfer_id: String,
    pub source: String,
    #[cfg_attr(test, ts(optional))]
    pub source_alias: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub offset_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub progress_percent: f64,
    pub chunk_aligned: bool,
    pub part_file_exists: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub part_file_bytes: u64,
}

/// The resume-markers resource: every resumable inbound transfer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ResumeMarkers {
    #[cfg_attr(test, ts(type = "number"))]
    pub count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_partial_bytes: u64,
    pub markers: Vec<ResumeMarker>,
}

/// The storage resource: data/inbox directories and disk consumption.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Storage {
    pub data_dir: String,
    pub inbox_dir: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub inbox_total_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub inbox_file_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub partial_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub partial_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub orphaned_partial_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub orphaned_partial_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub meta_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub resume_markers_count: u64,
}

/// `POST /storage/clean` report: freed space and what got deleted.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct StorageCleanReport {
    #[cfg_attr(test, ts(type = "number"))]
    pub freed_bytes: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub deleted_files_count: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub cleared_resume_entries: u64,
}

/// `POST /storage/clean` body: `orphaned_only` defaults to true when absent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct StorageCleanBody {
    #[cfg_attr(test, ts(optional))]
    pub orphaned_only: Option<bool>,
}

/// `POST /transfers` body: one file to one peer — a `path` on the daemon
/// filesystem or inline `data_base64` (legacy `/api/file/send` shape).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FileSendRequest {
    #[cfg_attr(test, ts(optional))]
    pub path: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub data_base64: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
}

/// `POST /transfers/multi` body: one file fanned out to a target selector
/// (`peer`/`tag`/`group`/`type`/`all` — exactly one axis, legacy parity).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FileSendMultiRequest {
    #[cfg_attr(test, ts(optional))]
    pub path: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub data_base64: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub tag: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub group: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub device_type: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub all: Option<bool>,
}

/// One file inside `POST /transfers/batch`: a daemon `path` or inline bytes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FileBatchEntry {
    #[cfg_attr(test, ts(optional))]
    pub path: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    #[cfg_attr(test, ts(optional))]
    pub data_base64: Option<String>,
}

/// `POST /transfers/batch` body: many files to one peer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct FileBatchRequest {
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub items: Vec<FileBatchEntry>,
}

/// The auto-accept policy resource: master toggle plus scoped allow-lists
/// (mirrors the runtime `AutoAcceptPolicy` field-for-field).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AutoAcceptPolicyDto {
    pub enabled: bool,
    pub allowed_groups: Vec<String>,
    pub allowed_tags: Vec<String>,
    pub allowed_types: Vec<String>,
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub max_file_size: Option<u64>,
    /// Session count of offers accepted automatically (legacy report extra).
    #[cfg_attr(test, ts(type = "number"))]
    pub auto_accepted_count: u64,
}

/// `PATCH /policy/auto-accept` body: policy fields plus the master toggle;
/// omitted fields stay untouched (`Patch` distinguishes JSON `null` from
/// absent — see the profiles-domain `Patch<T>` notes).
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct AutoAcceptPolicyPatch {
    #[cfg_attr(test, ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_groups: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_tags: Option<Vec<String>>,
    #[cfg_attr(test, ts(optional))]
    pub allowed_types: Option<Vec<String>>,
    /// JSON number sets the cap; JSON `null` lifts it; absent leaves it.
    #[cfg_attr(test, ts(optional, type = "number | null"))]
    #[serde(default)]
    pub max_file_size: Patch<u64>,
}

/// `POST /api/v1/transfers/client` (`Tier::Write`): send a user-selected upload
/// or a client-staged file strictly inside `<data_dir>/send/ui/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct ClientTransferRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub data_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub staged_rel: Option<String>,
}
