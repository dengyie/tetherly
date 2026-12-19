// SPDX-License-Identifier: Apache-2.0 OR MIT
//! File offers, transfers and auto-accept policy.

use super::*;
use crate::events::UiEvent;
use crate::store::{AutoAcceptPolicy, TargetSelector};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use tetherly_core::frame::{FileDone, FileOffer, IncrementalSha256, FILE_REVERSE_PULL_MAGIC};
use tetherly_core::{CoreError, DeviceId};
use tetherly_net::filechan::{
    read_header_with_timeout as read_file_header, FILE_CONNECT_TIMEOUT, FILE_HEADER_TIMEOUT,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

/// Test-only default chunk idle window (ms) for [`Node::shared.test_chunk_idle_ms`].
/// Stored per-node on [`Shared`] instead of a process-global static so
/// concurrent tests never perturb each other's deadlines.
#[cfg(test)]
pub(super) const TEST_CHUNK_IDLE_INERT_MS: u64 = 31_536_000_000;
/// How long a dedupe-satisfied transfer id still answers an older sender's
/// header-only data channel quietly.
const DEDUPED_TTL_MS: u64 = 10 * 60 * 1000;
/// Maximum wait for an accepted inbound transfer's authenticated first frame before failing cleanly.
pub(crate) const INBOUND_ACCEPT_ARRIVAL_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);
/// Maximum lifetime for an unaccepted outbound offer in `pending_out` (10 minutes).
const PENDING_OUT_TTL_MS: u64 = 600 * 1000;
/// Maximum number of concurrent unaccepted outbound offers in `pending_out`.
const PENDING_OUT_MAX_ENTRIES: usize = 64;
/// Maximum total in-memory byte buffers held across `pending_out` (256 MiB).
const PENDING_OUT_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Bound concurrent whole-file hash reads; the permit follows the blocking job
/// because dropping its awaiting HTTP handler cannot stop `spawn_blocking`.
const MAX_CONCURRENT_FILE_HASH_JOBS: usize = 4;

fn file_hash_semaphore() -> &'static std::sync::Arc<tokio::sync::Semaphore> {
    static SEM: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    SEM.get_or_init(|| {
        std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_FILE_HASH_JOBS))
    })
}

async fn run_blocking_file_hash_with_semaphore<F, T>(
    semaphore: std::sync::Arc<tokio::sync::Semaphore>,
    f: F,
) -> Result<T, CoreError>
where
    F: FnOnce() -> std::io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    let permit = semaphore
        .acquire_owned()
        .await
        .map_err(|_| CoreError::File("file hash semaphore closed".into()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await
    .map_err(|e| CoreError::File(format!("hash task panicked: {e}")))?
    .map_err(CoreError::from)
}

async fn run_blocking_file_hash<F, T>(f: F) -> Result<T, CoreError>
where
    F: FnOnce() -> std::io::Result<T> + Send + 'static,
    T: Send + 'static,
{
    run_blocking_file_hash_with_semaphore(file_hash_semaphore().clone(), f).await
}

fn outbound_mem_bytes(entry: &OutboundFile) -> u64 {
    match &entry.source {
        OutboundSource::Bytes(b) => b.len() as u64,
        OutboundSource::Path(_) | OutboundSource::Dir(_) => 0,
    }
}

fn is_io_disk_full(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    if matches!(err.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)) {
        return true;
    }
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(39 | 112)) {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("no space left") || msg.contains("storage full") || msg.contains("disk is full")
}

fn is_non_resumable_receive_error(err: &tetherly_net::NetError) -> bool {
    match err {
        tetherly_net::NetError::TooLarge => true,
        tetherly_net::NetError::Core(CoreError::UnsafeFileName) => true,
        tetherly_net::NetError::Io(io_err) => is_io_disk_full(io_err),
        _ => false,
    }
}

/// Single target dispatch outcome for multi-peer file offer fan-out.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeerFileSendItem {
    pub peer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbox_id: Option<String>,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Comprehensive aggregated report for single-hash multi-peer file offer dispatch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MultiFileSendReport {
    pub ok: bool,
    pub selector: TargetSelector,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
    pub target_count: usize,
    pub success_count: usize,
    pub skipped_offline_count: usize,
    pub failed_count: usize,
    pub dispatches: Vec<PeerFileSendItem>,
}

/// Detailed status and configuration report for granular file auto-accept policy.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AutoAcceptPolicyReport {
    pub ok: bool,
    pub policy: AutoAcceptPolicy,
    pub auto_accepted_count: u64,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferDirection {
    Inbound,
    Outbound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransferPhase {
    Transferring,
    Verifying,
    Completed,
    Failed,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct ActiveTransfer {
    pub transfer_id: String,
    pub peer: DeviceId,
    pub direction: TransferDirection,
    pub filename: String,
    pub total: u64,
    pub transferred: u64,
    pub speed_bps: u64,
    pub phase: TransferPhase,
    pub error: Option<String>,
    pub started_ms: u64,
    pub updated_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_offset: Option<u64>,
    #[serde(default)]
    pub is_resumed: bool,
    /// Per-transfer throttle timestamp (Unix ms) for emitting [`UiEvent::FileProgress`].
    #[serde(skip, default)]
    pub last_progress_emit_ms: u64,
}

/// Comprehensive lightweight report of active and retained file transfers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TransfersReport {
    pub ok: bool,
    pub active_count: usize,
    pub terminal_count: usize,
    pub total_count: usize,
    pub transfers: Vec<ActiveTransfer>,
    pub stats: TransferStats,
}

/// Comprehensive report of pending incoming file transfer offers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FileOffersReport {
    pub ok: bool,
    pub count: usize,
    pub auto_accept_trusted: bool,
    pub offers: Vec<FileOfferDto>,
}

/// Detailed metadata of a single pending file transfer offer.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FileOfferDto {
    pub transfer_id: String,
    pub filename: String,
    pub total_bytes: u64,
    pub resume_from: u64,
    pub source: String,
    pub peer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_name: Option<String>,
    pub size: u64,
    pub sha256: String,
    pub timestamp_ms: u64,
    pub offered_ms: u64,
}

/// Result of accepting or rejecting a file transfer offer.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FileDecisionReport {
    pub ok: bool,
    pub accepted: bool,
    pub action: String,
    pub transfer_id: String,
    pub peer: String,
    pub filename: String,
    pub total_bytes: u64,
    pub resume_from: u64,
    pub timestamp_ms: u64,
}

/// Result of batch accepting or rejecting file transfer offers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct FileBatchDecisionReport {
    pub ok: bool,
    pub action: String,
    pub accepted_count: usize,
    pub rejected_count: usize,
    pub total_evaluated: usize,
    pub decisions: Vec<FileDecisionReport>,
}

/// Single item within a batch send request.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct BatchSendItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_base64: Option<String>,
}

/// Request payload for batch file sending.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct BatchSendRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<BatchSendItem>,
}

/// Result report for an individual file within a batch send operation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct BatchTransferItemReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    pub name: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Aggregate report returned after submitting a batch of files for sending.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct BatchSendReport {
    pub ok: bool,
    pub batch_id: String,
    pub peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_alias: Option<String>,
    pub total_files: usize,
    pub successful_files: usize,
    pub failed_files: usize,
    pub total_bytes: u64,
    pub items: Vec<BatchTransferItemReport>,
}

/// Status and configuration of auto-accept policy for trusted peers.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct AutoAcceptReport {
    pub ok: bool,
    pub enabled: bool,
    pub auto_accepted_count: u64,
}

/// Session aggregate transfer metrics across all inbound and outbound files.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct TransferStats {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub completed_count: u64,
    pub failed_count: u64,
}

/// Resolve and validate a file-send source against the daemon's staging root.
///
/// The daemon may run as SYSTEM/root while its loopback HTTP clients run as an
/// ordinary user; keeping the source under a daemon-owned directory prevents a
/// token holder from turning the daemon into an arbitrary local-file reader.
/// Both the lexical `ParentDir` check and canonical containment check are
/// intentional: the first keeps the request contract unambiguous, while the
/// second closes symlink escapes. The returned path is canonical so all later
/// hashing, streaming, and outbox persistence use the same object.
pub(super) fn validate_send_source_path(
    data_dir: &std::path::Path,
    requested: &std::path::Path,
) -> Result<std::path::PathBuf, CoreError> {
    if requested
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(CoreError::UnsafeFileName);
    }

    let root = crate::store::send_staging_dir(data_dir);
    let canonical_root = crate::store::ensure_private_dir(&root)
        .map_err(|_| CoreError::InvalidPayload("send staging directory unavailable".into()))?;
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        root.join(requested)
    };
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| CoreError::InvalidPayload("send source is not readable".into()))?;
    if !canonical.starts_with(&canonical_root) || canonical == canonical_root {
        return Err(CoreError::UnsafeFileName);
    }
    let metadata = std::fs::metadata(&canonical)
        .map_err(|_| CoreError::InvalidPayload("cannot read send source metadata".into()))?;
    if !metadata.is_file() {
        return Err(CoreError::File("send source is not a regular file".into()));
    }
    if metadata.len() > tetherly_core::FILE_MAX {
        return Err(CoreError::FileTooLarge(tetherly_core::FILE_MAX));
    }
    Ok(canonical)
}

/// Stage a local CLI file path into `<data_dir>/send/drag/<rand>/<safe_name>`
/// (hard-linking when on the same volume, copying otherwise) when `requested`
/// is an existing regular file outside `<data_dir>/send/`. Paths already inside
/// `<data_dir>/send/` (including relative staging paths) pass through untouched.
pub fn stage_cli_send_path(
    data_dir: &std::path::Path,
    requested: &std::path::Path,
) -> Result<(std::path::PathBuf, Option<String>), String> {
    if validate_send_source_path(data_dir, requested).is_ok() {
        return Ok((requested.to_path_buf(), None));
    }
    if requested
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("file path must not contain '..' components".to_string());
    }
    let sym = std::fs::symlink_metadata(requested)
        .map_err(|e| format!("cannot access {}: {e}", requested.display()))?;
    if sym.file_type().is_symlink() {
        return Err(format!("refusing to stage symlink {}", requested.display()));
    }
    let now_ms = tetherly_core::now_ms();
    let staging = crate::store::send_staging_dir(data_dir);
    let _ = crate::store::ensure_private_dir(&staging);
    let (staged, safe_name) = super::drag_handoff::stage_user_file(&staging, requested, now_ms)?;
    Ok((staged, Some(safe_name)))
}

struct PrefixedStream<S> {
    prefix: [u8; 4],
    pos: usize,
    inner: S,
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.pos < self.prefix.len() {
            let avail = &self.prefix[self.pos..];
            let take = avail.len().min(buf.remaining());
            buf.put_slice(&avail[..take]);
            self.pos += take;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Node {
    /// Validate a path supplied to any privileged file-send operation.
    pub fn validate_send_source_path(
        &self,
        requested: &std::path::Path,
    ) -> Result<std::path::PathBuf, CoreError> {
        validate_send_source_path(&self.shared.cfg.data_dir, requested)
    }

    /// Ensure the daemon-owned source directory exists for local staging tools.
    pub fn send_staging_dir(&self) -> std::path::PathBuf {
        crate::store::send_staging_dir(&self.shared.cfg.data_dir)
    }

    /// Accept either an inbound push file upload (`TFL1`/`TFL2`) or an
    /// authenticated reverse-pull request (`TFLR`) over TCP or `RelayChannel::File`.
    pub async fn accept_file_or_reverse_pull<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        mut stream: S,
        peer_addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        let mut magic = [0u8; 4];
        tokio::time::timeout(FILE_HEADER_TIMEOUT, stream.read_exact(&mut magic))
            .await
            .map_err(|_| tetherly_net::NetError::Timeout)??;
        if magic == FILE_REVERSE_PULL_MAGIC {
            self.handle_reverse_pull(stream, peer_addr).await
        } else {
            let prefixed = PrefixedStream {
                prefix: magic,
                pos: 0,
                inner: stream,
            };
            self.accept_file_stream(prefixed, peer_addr).await
        }
    }

    async fn handle_reverse_pull<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        mut stream: S,
        peer_addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        let (token, tid, start) = tokio::time::timeout(FILE_HEADER_TIMEOUT, async {
            let mut token = [0u8; 32];
            stream.read_exact(&mut token).await?;
            let mut len_buf = [0u8; 2];
            stream.read_exact(&mut len_buf).await?;
            let tid_len = u16::from_be_bytes(len_buf) as usize;
            if tid_len == 0 || tid_len > 128 {
                return Err(tetherly_net::NetError::Handshake);
            }
            let mut tid_bytes = vec![0u8; tid_len];
            stream.read_exact(&mut tid_bytes).await?;
            let tid =
                String::from_utf8(tid_bytes).map_err(|_| tetherly_net::NetError::Handshake)?;
            let mut start_buf = [0u8; 8];
            stream.read_exact(&mut start_buf).await?;
            let start = u64::from_be_bytes(start_buf);
            Ok::<_, tetherly_net::NetError>((token, tid, start))
        })
        .await
        .map_err(|_| tetherly_net::NetError::Timeout)??;

        // Peek peer without removing from `pending_out` so an unauthenticated
        // probe cannot pop a legitimate pending offer.
        let peer_id = {
            let pending = self.shared.pending_out.lock().expect("pending");
            match pending.get(&tid) {
                Some(entry) => entry.peer.clone(),
                None => {
                    warn!(transfer = %tid, %peer_addr, "reverse pull for unknown transfer");
                    return Err(tetherly_net::NetError::File("unknown transfer".into()));
                }
            }
        };
        let expected_token = match self.file_token_for(&peer_id, &tid) {
            Some(tok) => tok,
            None => {
                warn!(transfer = %tid, peer = %peer_id, %peer_addr, "reverse pull for offline peer");
                return Err(tetherly_net::NetError::File("peer offline".into()));
            }
        };
        let mut diff = 0u8;
        for (a, b) in token.iter().zip(expected_token.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            warn!(transfer = %tid, peer = %peer_id, %peer_addr, "reverse pull token mismatch");
            return Err(tetherly_net::NetError::Handshake);
        }

        let (outbound, mut cancel_rx) = {
            let mut cancels = self.shared.transfer_cancels.lock().expect("cancels");
            let mut pending = self.shared.pending_out.lock().expect("pending");
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");

            if transfers
                .get(&tid)
                .is_some_and(|t| t.phase == TransferPhase::Failed)
            {
                pending.remove(&tid);
                return Err(tetherly_net::NetError::File("cancelled by user".into()));
            }
            let Some(outbound) = pending.remove(&tid) else {
                return Err(tetherly_net::NetError::File(
                    "transfer no longer pending".into(),
                ));
            };
            if outbound.peer != peer_id {
                return Err(tetherly_net::NetError::Handshake);
            }
            if start > outbound.size
                || (start > 0 && start % tetherly_net::filechan::CHUNK as u64 != 0)
            {
                warn!(
                    transfer = %tid,
                    start,
                    size = outbound.size,
                    "reverse pull invalid resume offset"
                );
                drop(transfers);
                drop(pending);
                drop(cancels);
                self.set_transfer_phase(
                    &tid,
                    TransferPhase::Failed,
                    Some("invalid resume offset".into()),
                );
                return Err(tetherly_net::NetError::Handshake);
            }
            let now = self.shared.clock.unix_ms();
            if let Some(t) = transfers.get_mut(&tid) {
                t.transferred = start;
                if start > 0 {
                    t.resume_offset = Some(start);
                    t.is_resumed = true;
                }
                t.phase = TransferPhase::Transferring;
                t.updated_ms = now;
            }
            let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
            cancels.insert(tid.clone(), cancel_tx);
            (outbound, cancel_rx)
        };

        let send_fut =
            self.send_outbound_over_stream(&mut stream, &tid, outbound, start, &expected_token);
        let res = tokio::select! {
            _ = &mut cancel_rx => {
                info!(transfer = %tid, "reverse-pull outbound transfer cancelled by user");
                self.shared.transfer_cancels.lock().expect("cancels").remove(&tid);
                self.set_transfer_phase(
                    &tid,
                    TransferPhase::Failed,
                    Some("cancelled by user".into()),
                );
                return Err(tetherly_net::NetError::File("cancelled by user".into()));
            }
            r = send_fut => {
                self.shared.transfer_cancels.lock().expect("cancels").remove(&tid);
                r
            }
        };

        match res {
            Ok(()) => {
                self.set_transfer_phase(&tid, TransferPhase::Completed, None);
                Ok(())
            }
            Err(e) => {
                warn!(%e, transfer = %tid, "reverse-pull file data send failed");
                self.set_transfer_phase(&tid, TransferPhase::Failed, Some(e.to_string()));
                Err(e)
            }
        }
    }

    pub async fn accept_file(
        &self,
        stream: TcpStream,
        addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        self.accept_file_stream(stream, addr).await
    }

    async fn accept_file_stream<S>(
        &self,
        mut stream: S,
        _addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        // Header is unauthenticated (id/total/start). It only names the
        // transfer; the token (HKDF over the Noise handshake + transfer_id)
        // gates every chunk, so a forged id simply fails to decrypt.
        let (transfer_id, total, start) =
            read_file_header(&mut stream, FILE_HEADER_TIMEOUT).await?;
        if total > 0 && start == total && self.is_deduplicated(&transfer_id) {
            // v0.3.1: an older sender answers a dedupe accept (resume at
            // `total`) by connecting and writing only the header.
            debug!(transfer = %transfer_id, "deduplicated transfer: header-only data channel");
            return Ok(());
        }
        let (accepted, source, size, resume_hint, name, mut expected, is_bundle, trailer) = {
            let hubs = self.shared.hubs.lock().expect("hubs");
            let t = hubs
                .files
                .get(&transfer_id)
                .ok_or(tetherly_net::NetError::File("unknown".into()))?;
            (
                t.status == tetherly_core::TransferStatus::Accepted,
                t.source.clone(),
                t.files.iter().map(|f| f.size).sum::<u64>(),
                t.resume_from.unwrap_or(0),
                t.files
                    .first()
                    .map(|f| f.name.clone())
                    .unwrap_or_else(|| "file.bin".into()),
                t.files
                    .first()
                    .map(|f| f.sha256.clone())
                    .unwrap_or_default(),
                t.files.first().and_then(|f| f.bundle.as_deref())
                    == Some(tetherly_core::BUNDLE_DIR_TAR),
                t.files.first().is_some_and(|f| f.sha256_trailer),
            )
        };
        if !accepted {
            return Err(tetherly_net::NetError::File("not accepted".into()));
        }
        if total != size || start != resume_hint {
            return Err(tetherly_net::NetError::Handshake);
        }
        // The offer's size is authoritative (already capped by the hub), but the
        // channel header is unauthenticated, so re-assert the cap here and hand
        // the channel the real bound instead of `u64::MAX`: the whole body is
        // buffered in memory below, so an unbounded `total` would be an
        // unbounded allocation.
        if total > tetherly_core::FILE_MAX {
            return Err(tetherly_net::NetError::TooLarge);
        }
        let token = self
            .file_token_for(&source, &transfer_id)
            .ok_or(tetherly_net::NetError::File("no session token".into()))?;
        if start > total || (start < total && start % tetherly_net::filechan::CHUNK as u64 != 0) {
            return Err(tetherly_net::NetError::Handshake);
        }
        if self.transfer_by_id(&transfer_id).is_some_and(|t| {
            t.phase == TransferPhase::Failed || t.phase == TransferPhase::Completed
        }) {
            return Err(tetherly_net::NetError::File(
                "transfer already finished".into(),
            ));
        }
        if self
            .shared
            .in_flight_inbound
            .lock()
            .expect("in_flight_inbound")
            .contains(&transfer_id)
        {
            return Err(tetherly_net::NetError::File(
                "inbound transfer already in flight".into(),
            ));
        }

        // Authenticate the first encrypted frame (chunk at `start` or trailer)
        // BEFORE hashing `.part` prefix, registering `transfer_cancels`, mutating
        // `active_transfers` (including to Failed), or opening/truncating `.part`.
        #[cfg(test)]
        let pre_auth_timeout =
            tetherly_net::filechan::FILE_CHUNK_TIMEOUT.min(std::time::Duration::from_millis(
                self.shared.test_chunk_idle_ms.load(Ordering::Relaxed),
            ));
        #[cfg(not(test))]
        let pre_auth_timeout = tetherly_net::filechan::FILE_CHUNK_TIMEOUT;

        let mut pre_read_trailer = false;
        let first_chunk = if total > start {
            Some(
                tetherly_net::filechan::recv_first_chunk(
                    &mut stream,
                    &token,
                    &transfer_id,
                    total,
                    start,
                    tetherly_core::FILE_MAX,
                    pre_auth_timeout,
                )
                .await?,
            )
        } else if trailer {
            let sealed = tetherly_net::filechan::recv_digest_trailer_with_timeout(
                &mut stream,
                &token,
                &transfer_id,
                pre_auth_timeout,
            )
            .await?;
            expected = tetherly_core::hex_lower(&sealed);
            pre_read_trailer = true;
            None
        } else {
            None
        };

        // RAII guard ensures duplicate streams for the same transfer_id cannot
        // abort the active transfer's `cancel_tx` or truncate `.part`.
        struct InFlightInboundGuard<'a> {
            set: &'a std::sync::Mutex<std::collections::HashSet<String>>,
            transfer_id: String,
        }
        impl Drop for InFlightInboundGuard<'_> {
            fn drop(&mut self) {
                self.set
                    .lock()
                    .expect("in_flight_inbound")
                    .remove(&self.transfer_id);
            }
        }
        let _in_flight_guard = {
            let mut active = self
                .shared
                .in_flight_inbound
                .lock()
                .expect("in_flight_inbound");
            if !active.insert(transfer_id.clone()) {
                return Err(tetherly_net::NetError::File(
                    "inbound transfer already in flight".into(),
                ));
            }
            InFlightInboundGuard {
                set: &self.shared.in_flight_inbound,
                transfer_id: transfer_id.clone(),
            }
        };

        let dest_dir = self.shared.cfg.data_dir.join("inbox");
        tokio::fs::create_dir_all(&dest_dir).await?;
        let part = dest_dir.join(format!(".{}.part", transfer_id));

        let mut hasher = tetherly_core::IncrementalSha256::new();
        // If resuming, verify that the on-disk partial exists and matches start,
        // feeding the prefix [0..start] into the incremental hasher. The prefix
        // read runs off-thread (a multi-GiB re-read would pin a runtime worker);
        // it returns the seeded hasher so the async receive loop continues the
        // same digest without needing state merging.
        if start > 0 {
            let meta = match tokio::fs::metadata(&part).await {
                Ok(m) => m,
                Err(e) => {
                    self.clear_resume(&transfer_id);
                    return Err(tetherly_net::NetError::Io(e));
                }
            };
            let aligned = meta.len() - (meta.len() % tetherly_core::FILE_CHUNK as u64);
            if aligned < start {
                self.clear_resume(&transfer_id);
                return Err(tetherly_net::NetError::Handshake);
            }
            let prefix_part = part.clone();
            let prefix_len = start;
            let prefix_res = tokio::task::spawn_blocking(
                move || -> Result<IncrementalSha256, std::io::Error> {
                    let mut hasher = IncrementalSha256::new();
                    use std::io::Read;
                    let mut f = std::fs::File::open(&prefix_part)?;
                    let mut buf = [0u8; tetherly_core::FILE_CHUNK];
                    let mut read_total = 0u64;
                    while read_total < prefix_len {
                        let want = ((prefix_len - read_total) as usize).min(buf.len());
                        f.read_exact(&mut buf[..want])?;
                        hasher.update(&buf[..want]);
                        read_total += want as u64;
                    }
                    Ok(hasher)
                },
            )
            .await
            .map_err(|e| tetherly_net::NetError::File(format!("hash task panicked: {e}")))?;
            match prefix_res {
                Ok(seeded) => {
                    hasher = seeded;
                }
                Err(e) => {
                    self.clear_resume(&transfer_id);
                    return Err(tetherly_net::NetError::Io(e));
                }
            }
        }
        let mut written = start;
        let now = self.shared.clock.unix_ms();
        let mut cancel_rx = {
            let mut cancels = self.shared.transfer_cancels.lock().expect("cancels");
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");
            if let Some(t) = transfers.get_mut(&transfer_id) {
                if t.phase == TransferPhase::Failed {
                    return Err(tetherly_net::NetError::File("cancelled by user".into()));
                }
                t.transferred = start;
                if start > 0 {
                    t.resume_offset = Some(start);
                    t.is_resumed = true;
                }
                t.phase = TransferPhase::Transferring;
                t.updated_ms = now;
            } else {
                transfers.insert(
                    transfer_id.clone(),
                    ActiveTransfer {
                        transfer_id: transfer_id.clone(),
                        peer: source.clone(),
                        direction: TransferDirection::Inbound,
                        filename: name.clone(),
                        total,
                        transferred: start,
                        speed_bps: 0,
                        phase: TransferPhase::Transferring,
                        error: None,
                        started_ms: now,
                        updated_ms: now,
                        resume_offset: if start > 0 { Some(start) } else { None },
                        is_resumed: start > 0,
                        last_progress_emit_ms: 0,
                    },
                );
            }
            let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
            cancels.insert(transfer_id.clone(), cancel_tx);
            cancel_rx
        };
        // Open, truncate, and fsync the `.part` file off the Tokio worker thread.
        let mut part_file = {
            let part_open = part.clone();
            let std_file_res =
                tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
                    let f = std::fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(false)
                        .open(&part_open)?;
                    f.set_len(start)?;
                    f.sync_all()?;
                    Ok(f)
                })
                .await
                .map_err(|e| tetherly_net::NetError::File(format!("part open task failed: {e}")))?;
            let std_file = match std_file_res {
                Ok(f) => f,
                Err(e) => {
                    if is_io_disk_full(&e) {
                        let _ = std::fs::remove_file(&part);
                        self.clear_resume(&transfer_id);
                        self.set_transfer_phase(
                            &transfer_id,
                            TransferPhase::Failed,
                            Some(format!("file part setup failed: {e}")),
                        );
                        self.send_terminal_file_reject(&source, &transfer_id).await;
                    }
                    return Err(e.into());
                }
            };
            tokio::fs::File::from_std(std_file)
        };
        use tokio::io::AsyncSeekExt;
        part_file.seek(std::io::SeekFrom::Start(start)).await?;

        let node = self.clone_handle();
        let tid = transfer_id.clone();
        // v0.4.1: a streamed folder's digest follows its data, sealed under
        // the same session key; it becomes the value the data must match.
        enum RecvSelect {
            Cancelled,
            Finished(Result<[u8; 32], tetherly_net::NetError>),
        }
        let select_res = {
            let expected_ref = &mut expected;
            let recv_fut = async {
                if let Some(chunk) = first_chunk {
                    let chunk_len = chunk.len();
                    hasher.update(&chunk);
                    tokio::time::timeout(
                        tetherly_net::filechan::FILE_CHUNK_TIMEOUT,
                        part_file.write_all(&chunk),
                    )
                    .await
                    .map_err(|_| tetherly_net::NetError::Timeout)??;
                    written = start + chunk_len as u64;
                    node.update_transfer_progress(&tid, written);
                    node.shared.telemetry.record_file_rx(chunk_len as u64);
                }
                let digest = if written < total {
                    tetherly_net::filechan::recv_chunks_to_sink(
                        &mut stream,
                        &mut part_file,
                        &token,
                        &transfer_id,
                        total,
                        written,
                        tetherly_core::FILE_MAX,
                        hasher,
                        |chan_offset, chunk_len| {
                            written = chan_offset + chunk_len as u64;
                            node.update_transfer_progress(&tid, written);
                            node.shared.telemetry.record_file_rx(chunk_len as u64);
                            Ok(())
                        },
                    )
                    .await?
                } else {
                    tokio::time::timeout(
                        tetherly_net::filechan::FILE_CHUNK_TIMEOUT,
                        part_file.flush(),
                    )
                    .await
                    .map_err(|_| tetherly_net::NetError::Timeout)??;
                    hasher.finalize_bytes()
                };
                if trailer && !pre_read_trailer {
                    let sealed = tetherly_net::filechan::recv_digest_trailer(
                        &mut stream,
                        &token,
                        &transfer_id,
                    )
                    .await?;
                    *expected_ref = tetherly_core::hex_lower(&sealed);
                }
                Ok::<_, tetherly_net::NetError>(digest)
            };
            // Test-only: bound the receive window so stalled-peer integration tests
            // drive the real error path below in milliseconds. The value maps to
            // the same `NetError::Timeout` filechan's per-chunk deadline produces,
            // so this build shares the production failure handling verbatim.
            #[cfg(test)]
            let recv_fut = {
                let cap = std::time::Duration::from_millis(
                    self.shared.test_chunk_idle_ms.load(Ordering::Relaxed),
                );
                async move {
                    match tokio::time::timeout(cap, recv_fut).await {
                        Ok(inner) => inner,
                        Err(_elapsed) => Err(tetherly_net::NetError::Timeout),
                    }
                }
            };

            tokio::select! {
                _ = &mut cancel_rx => {
                    self.shared.transfer_cancels.lock().expect("cancels").remove(&transfer_id);
                    RecvSelect::Cancelled
                }
                r = recv_fut => {
                    self.shared.transfer_cancels.lock().expect("cancels").remove(&transfer_id);
                    RecvSelect::Finished(r)
                }
            }
        };

        let digest = match select_res {
            RecvSelect::Cancelled => {
                // Close `part_file` explicitly before unlinking `.part` (required on Windows)
                // and never record a resume marker for user-cancelled transfers.
                drop(part_file);
                self.clear_resume(&transfer_id);
                let _ = std::fs::remove_file(&part);
                self.set_transfer_phase(
                    &transfer_id,
                    TransferPhase::Failed,
                    Some("cancelled by user".into()),
                );
                return Err(tetherly_net::NetError::File("cancelled by user".into()));
            }
            RecvSelect::Finished(Err(e)) => {
                if is_non_resumable_receive_error(&e) {
                    drop(part_file);
                    let _ = std::fs::remove_file(&part);
                    self.clear_resume(&transfer_id);
                    self.set_transfer_phase(
                        &transfer_id,
                        TransferPhase::Failed,
                        Some(e.to_string()),
                    );
                    self.send_terminal_file_reject(&source, &transfer_id).await;
                    return Err(e);
                }
                let safe_written = flush_and_clamp_part_offset(part_file, &part, written).await;
                // Persist a chunk-aligned resume marker (in memory + sidecar) so the
                // next offer resumes instead of restarting.
                self.note_resume(&source, &transfer_id, total, safe_written);
                self.set_transfer_phase(&transfer_id, TransferPhase::Failed, Some(e.to_string()));
                return Err(e);
            }
            RecvSelect::Finished(Ok(digest)) => digest,
        };
        // Drop part_file so the file handle is released before remove or rename.
        drop(part_file);

        self.set_transfer_phase(&transfer_id, TransferPhase::Verifying, None);

        let computed_digest = tetherly_core::hex_lower(&digest);
        if computed_digest != expected {
            let _ = std::fs::remove_file(&part);
            self.clear_resume(&transfer_id);
            self.set_transfer_phase(
                &transfer_id,
                TransferPhase::Failed,
                Some("sha256 mismatch".into()),
            );
            self.send_terminal_file_reject(&source, &transfer_id).await;
            return Err(tetherly_net::NetError::File("sha256".into()));
        }

        // v0.3.3: a bundled folder unpacks into a real folder, installed at
        // the native drag's published path or as a fresh inbox folder. Every
        // unpacked file gets the origin mark before the folder is installed.
        if is_bundle {
            let unpack = dest_dir.join(format!(".{transfer_id}.unpack"));
            let native = self.native_drag_path(&transfer_id);
            let (tar, inbox, folder, src_peer) = (
                part.clone(),
                dest_dir.clone(),
                super::bundle::folder_name(&name),
                source.as_str().to_string(),
            );
            let installed = tokio::task::spawn_blocking(
                move || -> std::io::Result<(std::path::PathBuf, usize)> {
                    let _ = std::fs::remove_dir_all(&unpack);
                    let result = (|| {
                        let unpacked = super::bundle::unpack_into(&tar, &unpack)?;
                        // Delete `.part` immediately after unpack succeeds and before moving the
                        // destination folder into `inbox` so observers never race on leftover `.part`.
                        let _ = std::fs::remove_file(&tar);
                        for f in &unpacked.files {
                            super::shell_reveal::mark_received_file(f, &src_peer);
                        }
                        let installed = match native {
                            Some(fixed) => {
                                if let Some(parent) = fixed.parent() {
                                    std::fs::create_dir_all(parent)?;
                                }
                                if fixed.is_dir() {
                                    if std::fs::remove_dir(&fixed).is_ok() {
                                        std::fs::rename(&unpack, &fixed)?;
                                    } else {
                                        // Empty placeholder dir held open by Explorer/indexer on Windows:
                                        // move unpacked children directly inside `fixed`.
                                        for entry in std::fs::read_dir(&unpack)? {
                                            let entry = entry?;
                                            let dst = fixed.join(entry.file_name());
                                            std::fs::rename(entry.path(), &dst)?;
                                        }
                                        let _ = std::fs::remove_dir_all(&unpack);
                                    }
                                } else {
                                    std::fs::rename(&unpack, &fixed)?;
                                }
                                fixed
                            }
                            None => super::bundle::move_dir_into(&unpack, &inbox, &folder)?,
                        };
                        Ok((installed, unpacked.skipped))
                    })();
                    if result.is_err() {
                        let _ = std::fs::remove_dir_all(&unpack);
                    }
                    let _ = std::fs::remove_file(&tar);
                    result
                },
            )
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))
            .and_then(|r| r);
            let path = match installed {
                Ok((p, 0)) => p,
                Ok((p, skipped)) => {
                    warn!(transfer = %transfer_id, skipped, path = %p.display(), "folder delivered incomplete");
                    self.emit(UiEvent::Status {
                        message: format!(
                            "文件夹 {} 有 {skipped} 项未能解出（详见日志）",
                            super::bundle::folder_name(&name)
                        ),
                    });
                    p
                }
                Err(e) => {
                    self.clear_resume(&transfer_id);
                    self.set_transfer_phase(
                        &transfer_id,
                        TransferPhase::Failed,
                        Some(format!("folder unpack failed: {e}")),
                    );
                    self.send_terminal_file_reject(&source, &transfer_id).await;
                    return Err(e.into());
                }
            };
            return self
                .finish_received(&transfer_id, &source, computed_digest, path, name)
                .await;
        }
        if let Err(e) = tetherly_core::sanitize_file_name(&name) {
            let _ = std::fs::remove_file(&part);
            self.clear_resume(&transfer_id);
            self.set_transfer_phase(
                &transfer_id,
                TransferPhase::Failed,
                Some(format!("unsafe filename: {e}")),
            );
            self.send_terminal_file_reject(&source, &transfer_id).await;
            return Err(e.into());
        }
        // Origin mark (Zone.Identifier / com.apple.quarantine) so Office
        // Protected View, SmartScreen and Gatekeeper treat it as downloaded.
        // Applied to the `.part` before the rename (both survive a same-volume
        // rename) so the file never appears in the inbox unmarked, and the
        // completion below is not delayed behind it.
        super::shell_reveal::mark_received_file(&part, source.as_str());
        // Never replace an existing inbox file: `reserve_inbox_target` picks
        // "name (n).ext" by hard-linking (fails on an existing name), so
        // concurrent receives into one name cannot overwrite each other.
        // v0.3.0: a native drag's payload goes to the path its drag source
        // already published (same volume as the inbox, so a rename).
        let install_res = match self.native_drag_path(&transfer_id) {
            Some(fixed) => install_into_drag_placeholder(&part, &fixed).map(|()| fixed),
            None => reserve_inbox_target(&part, &dest_dir, &name).and_then(|path| {
                std::fs::remove_file(&part)?;
                Ok(path)
            }),
        };
        let path = match install_res {
            Ok(p) => p,
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                self.clear_resume(&transfer_id);
                self.set_transfer_phase(
                    &transfer_id,
                    TransferPhase::Failed,
                    Some(format!("file install failed: {e}")),
                );
                self.send_terminal_file_reject(&source, &transfer_id).await;
                return Err(e.into());
            }
        };
        // v0.3.1: index the delivered content so a later offer of the same
        // bytes is satisfied locally (native drag payloads are retained,
        // since their directory is swept).
        {
            let data_dir = self.shared.cfg.data_dir.clone();
            let digest = computed_digest.clone();
            let delivered = path.clone();
            let native = self.native_drag_path(&transfer_id).is_some();
            tokio::task::spawn_blocking(move || {
                if native {
                    super::dedupe::retain(&data_dir, &digest, &delivered);
                } else {
                    super::dedupe::record(&data_dir, &digest, &delivered);
                }
            });
        }
        self.finish_received(&transfer_id, &source, computed_digest, path, name)
            .await
    }

    async fn send_terminal_file_reject(&self, source: &DeviceId, transfer_id: &str) {
        let reject = tetherly_core::FileDecision {
            transfer_id: transfer_id.to_string(),
            resume_from: None,
            reverse_pull: false,
        };
        if let Ok(frame) = reject.reject_frame() {
            let _ = self.send_to(source, frame).await;
        }
    }

    fn spawn_inbound_accept_watchdog(
        &self,
        transfer_id: String,
        source: DeviceId,
        resume_from: u64,
        accept_seq: u64,
    ) {
        #[cfg(test)]
        let arrival_timeout = std::time::Duration::from_millis(
            self.shared
                .test_inbound_accept_timeout_ms
                .load(Ordering::Relaxed),
        );
        #[cfg(not(test))]
        let arrival_timeout = INBOUND_ACCEPT_ARRIVAL_TIMEOUT;

        let node = self.clone_handle();
        let mut stop = self.shared.shutdown.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                _ = super::wait_for_shutdown(&mut stop) => return,
                _ = tokio::time::sleep(arrival_timeout) => {}
            }
            if *stop.borrow() {
                return;
            }
            let should_fail = {
                let in_flight = node
                    .shared
                    .in_flight_inbound
                    .lock()
                    .expect("in_flight_inbound");
                if in_flight.contains(&transfer_id) {
                    false
                } else {
                    let mut seqs = node
                        .shared
                        .inbound_accept_seqs
                        .lock()
                        .expect("inbound_accept_seqs");
                    if seqs.get(&transfer_id) != Some(&accept_seq) {
                        false
                    } else {
                        let transfers = node.shared.active_transfers.lock().expect("transfers");
                        let unstarted = transfers.get(&transfer_id).is_some_and(|t| {
                            t.direction == TransferDirection::Inbound
                                && t.phase == TransferPhase::Transferring
                                && t.transferred == resume_from
                        });
                        drop(transfers);
                        let still_accepted = if unstarted {
                            let hubs = node.shared.hubs.lock().expect("hubs");
                            hubs.files.get(&transfer_id).is_some_and(|t| {
                                t.status == tetherly_core::TransferStatus::Accepted
                            })
                        } else {
                            false
                        };
                        seqs.remove(&transfer_id);
                        still_accepted
                    }
                }
            };
            if !should_fail {
                return;
            }
            warn!(
                transfer = %transfer_id,
                peer = %source,
                "accepted inbound transfer received no data channel before timeout"
            );
            // Keep `hubs.files` as Accepted (not Rejected) so a subsequent
            // content-addressed re-offer/resume can reopen it via FileHub::offer_resumable.
            node.set_transfer_phase(
                &transfer_id,
                TransferPhase::Failed,
                Some("inbound file data timeout".into()),
            );
            node.send_terminal_file_reject(&source, &transfer_id).await;
        });
    }

    /// Completion of a verified receive installed at `path`: done frame,
    /// phase, settle (MOTW + reveal / native drag) and the banner.
    async fn finish_received(
        &self,
        transfer_id: &str,
        source: &DeviceId,
        computed_digest: String,
        path: std::path::PathBuf,
        name: String,
    ) -> Result<(), tetherly_net::NetError> {
        let transfer_id = transfer_id.to_string();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(name);
        self.clear_resume(&transfer_id);
        let done = FileDone {
            transfer_id: transfer_id.clone(),
            sha256: computed_digest,
        };
        {
            let mut hubs = self.shared.hubs.lock().expect("hubs");
            let _ = hubs.files.mark_done(&done);
        }
        let _ = self.send_to(source, done.to_frame()?).await;
        self.set_transfer_phase(&transfer_id, TransferPhase::Completed, None);
        self.emit(UiEvent::FileDone {
            transfer_id: transfer_id.clone(),
        });
        // Settle any drag session that originated this inbound transfer:
        // applies MOTW and reveals the file in the native file manager.
        self.settle_drag_for_transfer(&transfer_id, &path);
        let banner_title = "已接收文件";
        let banner_body = format!("文件 {name} 接收完成");
        let _ = self.dispatch_notification_banner(
            banner_title,
            &banner_body,
            Some("Tetherly File"),
            false,
        );
        Ok(())
    }

    /// Accepts an incoming file transfer, records the active transfer, dispatches
    /// the accept frame to the peer, and returns a structured decision report.
    pub async fn user_accept_file_reported(
        &self,
        transfer_id: &str,
    ) -> Result<FileDecisionReport, CoreError> {
        if let Some(report) = self.accept_file_from_local_copy(transfer_id).await? {
            return Ok(report);
        }
        let now = self.shared.clock.unix_ms();
        let (decision, source, name, total, resume_from) = {
            let mut hubs = self.shared.hubs.lock().expect("hubs");
            let decision = hubs.files.accept(transfer_id, now)?;
            let t = hubs
                .files
                .get(transfer_id)
                .ok_or(CoreError::UnknownTransfer)?;
            (
                decision,
                t.source.clone(),
                t.files
                    .first()
                    .map(|f| f.name.clone())
                    .unwrap_or_else(|| "file.bin".into()),
                t.files.iter().map(|f| f.size).sum::<u64>(),
                t.resume_from.unwrap_or(0),
            )
        };
        {
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");
            transfers.insert(
                transfer_id.to_string(),
                ActiveTransfer {
                    transfer_id: transfer_id.to_string(),
                    peer: source.clone(),
                    direction: TransferDirection::Inbound,
                    filename: name.clone(),
                    total,
                    transferred: resume_from,
                    speed_bps: 0,
                    phase: TransferPhase::Transferring,
                    error: None,
                    started_ms: now,
                    updated_ms: now,
                    resume_offset: if resume_from > 0 {
                        Some(resume_from)
                    } else {
                        None
                    },
                    is_resumed: resume_from > 0,
                    last_progress_emit_ms: 0,
                },
            );
        }
        let accept_seq = self
            .shared
            .next_inbound_accept_seq
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        {
            self.shared
                .inbound_accept_seqs
                .lock()
                .expect("inbound_accept_seqs")
                .insert(transfer_id.to_string(), accept_seq);
        }
        // Token is derived from the live session handshake hash. If the
        // control queue is full or the peer disappeared, undo both state
        // mutations so the offer remains retryable and no phantom active
        // transfer survives.
        let frame = decision.accept_frame()?;
        if let Err(e) = self.send_to(&source, frame).await {
            {
                let mut seqs = self
                    .shared
                    .inbound_accept_seqs
                    .lock()
                    .expect("inbound_accept_seqs");
                if seqs.get(transfer_id) == Some(&accept_seq) {
                    seqs.remove(transfer_id);
                }
            }
            {
                let mut hubs = self.shared.hubs.lock().expect("hubs");
                let _ = hubs.files.rollback_accept(transfer_id);
            }
            self.shared
                .active_transfers
                .lock()
                .expect("transfers")
                .remove(transfer_id);
            return Err(e);
        }
        self.spawn_inbound_accept_watchdog(
            transfer_id.to_string(),
            source.clone(),
            resume_from,
            accept_seq,
        );
        Ok(FileDecisionReport {
            ok: true,
            accepted: true,
            action: "accepted".to_string(),
            transfer_id: transfer_id.to_string(),
            peer: source.to_string(),
            filename: name,
            total_bytes: total,
            resume_from,
            timestamp_ms: now,
        })
    }

    /// v0.3.1 dedupe: when this node already holds the offered content
    /// (same sha256 and size), accept at `resume_from = total` so nothing is
    /// sent, and deliver the existing bytes (hard link, no copy). `None` when
    /// there is no local copy and the normal accept should run.
    async fn accept_file_from_local_copy(
        &self,
        transfer_id: &str,
    ) -> Result<Option<FileDecisionReport>, CoreError> {
        let (source, name, sha, total) = {
            let hubs = self.shared.hubs.lock().expect("hubs");
            let t = hubs
                .files
                .get(transfer_id)
                .ok_or(CoreError::UnknownTransfer)?;
            if t.status != tetherly_core::TransferStatus::Offered || t.files.len() != 1 {
                return Ok(None);
            }
            let f = &t.files[0];
            if f.bundle.is_some() {
                // A bundle is unpacked on receipt; nothing local to reuse.
                return Ok(None);
            }
            (t.source.clone(), f.name.clone(), f.sha256.clone(), f.size)
        };
        if total == 0 {
            return Ok(None);
        }
        let data_dir = self.shared.cfg.data_dir.clone();
        let lookup_sha = sha.clone();
        let done_sha = sha.clone();
        let existing = tokio::task::spawn_blocking(move || {
            super::dedupe::lookup(&data_dir, &lookup_sha, total)
        })
        .await
        .ok()
        .flatten();
        let Some(existing) = existing else {
            return Ok(None);
        };
        // Where the content is delivered: a native drag's published path, the
        // existing inbox file itself, or (for a cached drag payload) a new
        // inbox entry linked to it.
        let data_dir = self.shared.cfg.data_dir.clone();
        let inbox = super::dedupe::inbox_dir(&data_dir);
        let native = self.native_drag_path(transfer_id);
        let delivered = {
            let existing = existing.clone();
            let name = name.clone();
            tokio::task::spawn_blocking(move || -> std::io::Result<std::path::PathBuf> {
                match native {
                    Some(fixed) => {
                        if fixed
                            .metadata()
                            .map(|m| m.is_file() && m.len() == 0)
                            .unwrap_or(false)
                        {
                            let _ = std::fs::remove_file(&fixed);
                        }
                        super::dedupe::link_or_copy(&existing, &fixed)?;
                        Ok(fixed)
                    }
                    None if super::dedupe::is_cached(&data_dir, &existing) => {
                        std::fs::create_dir_all(&inbox)?;
                        let dst = reserve_inbox_target(&existing, &inbox, &name)?;
                        super::dedupe::record(&data_dir, &sha, &dst);
                        Ok(dst)
                    }
                    None => Ok(existing),
                }
            })
            .await
        };
        let path = match delivered {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                warn!(transfer = %transfer_id, error = %e, "dedupe delivery failed; receiving normally");
                return Ok(None);
            }
            Err(e) => {
                warn!(transfer = %transfer_id, error = %e, "dedupe task failed; receiving normally");
                return Ok(None);
            }
        };
        let decision = {
            let mut hubs = self.shared.hubs.lock().expect("hubs");
            match hubs
                .files
                .accept_existing(transfer_id, self.shared.clock.unix_ms())
            {
                Ok(d) => d,
                Err(e) => {
                    drop(hubs);
                    // Expired or already decided: the normal accept reports it.
                    debug!(transfer = %transfer_id, error = %e, "dedupe accept refused");
                    return Ok(None);
                }
            }
        };
        let now = self.shared.clock.unix_ms();
        self.shared
            .active_transfers
            .lock()
            .expect("transfers")
            .insert(
                transfer_id.to_string(),
                ActiveTransfer {
                    transfer_id: transfer_id.to_string(),
                    peer: source.clone(),
                    direction: TransferDirection::Inbound,
                    filename: name.clone(),
                    total,
                    transferred: total,
                    speed_bps: 0,
                    phase: TransferPhase::Verifying,
                    error: None,
                    started_ms: now,
                    updated_ms: now,
                    resume_offset: None,
                    is_resumed: false,
                    last_progress_emit_ms: 0,
                },
            );
        self.shared
            .deduplicated
            .lock()
            .expect("deduplicated")
            .insert(transfer_id.to_string(), now);
        let frame = decision.accept_frame()?;
        if let Err(e) = self.send_to(&source, frame).await {
            {
                let mut hubs = self.shared.hubs.lock().expect("hubs");
                let _ = hubs.files.rollback_accept(transfer_id);
            }
            self.shared
                .active_transfers
                .lock()
                .expect("transfers")
                .remove(transfer_id);
            self.shared
                .deduplicated
                .lock()
                .expect("deduplicated")
                .remove(transfer_id);
            return Err(e);
        }
        info!(
            transfer = %transfer_id,
            path = %path.display(),
            bytes = total,
            "offer matches a local file; transfer skipped"
        );
        self.clear_resume(transfer_id);
        let _ = std::fs::remove_file(
            super::dedupe::inbox_dir(&self.shared.cfg.data_dir)
                .join(format!(".{transfer_id}.part")),
        );
        {
            let mut hubs = self.shared.hubs.lock().expect("hubs");
            let _ = hubs.files.mark_done(&FileDone {
                transfer_id: transfer_id.to_string(),
                sha256: done_sha,
            });
        }
        self.set_transfer_phase(transfer_id, TransferPhase::Completed, None);
        self.emit(UiEvent::FileDone {
            transfer_id: transfer_id.to_string(),
        });
        self.settle_drag_for_transfer(transfer_id, &path);
        let shown = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.clone());
        let _ = self.dispatch_notification_banner(
            "文件已在本地",
            &format!("{shown} 内容一致，已直接使用本地副本"),
            Some("Tetherly File"),
            false,
        );
        Ok(Some(FileDecisionReport {
            ok: true,
            accepted: true,
            action: "deduplicated".to_string(),
            transfer_id: transfer_id.to_string(),
            peer: source.to_string(),
            filename: shown,
            total_bytes: total,
            resume_from: total,
            timestamp_ms: now,
        }))
    }

    /// The transfer was satisfied from a local copy (dedupe).
    pub(crate) fn is_deduplicated(&self, transfer_id: &str) -> bool {
        let now = self.shared.clock.unix_ms();
        let mut map = self.shared.deduplicated.lock().expect("deduplicated");
        map.retain(|_, at| now.saturating_sub(*at) < DEDUPED_TTL_MS);
        map.contains_key(transfer_id)
    }

    pub async fn user_accept_file(&self, transfer_id: &str) -> Result<(), CoreError> {
        self.user_accept_file_reported(transfer_id)
            .await
            .map(|_| ())
    }

    pub fn file_token_for(&self, peer: &DeviceId, transfer_id: &str) -> Option<[u8; 32]> {
        let live = self.shared.live.lock().expect("live");
        live.get(peer)
            .map(|p| tetherly_crypto::file_token(&p.handshake_hash, transfer_id.as_bytes()))
    }

    /// Rejects an incoming file transfer, emits a rejection event, dispatches
    /// the reject frame to the peer, and returns a structured decision report.
    pub async fn user_reject_file_reported(
        &self,
        transfer_id: &str,
    ) -> Result<FileDecisionReport, CoreError> {
        let (decision, source, name, total, resume_from) = {
            let mut hubs = self.shared.hubs.lock().expect("hubs");
            let t = hubs
                .files
                .get(transfer_id)
                .ok_or(CoreError::UnknownTransfer)?;
            let source = t.source.clone();
            let name = t
                .files
                .first()
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "file.bin".into());
            let total = t.files.iter().map(|f| f.size).sum::<u64>();
            let resume_from = t.resume_from.unwrap_or(0);
            let decision = hubs.files.reject(transfer_id)?;
            (decision, source, name, total, resume_from)
        };
        self.set_transfer_phase(
            transfer_id,
            TransferPhase::Failed,
            Some("rejected locally".into()),
        );
        self.emit(UiEvent::FileRejected {
            transfer_id: transfer_id.to_string(),
            source: source.to_string(),
            reason: Some("rejected locally".into()),
        });
        self.send_to(&source, decision.reject_frame()?).await?;
        Ok(FileDecisionReport {
            ok: true,
            accepted: false,
            action: "rejected".to_string(),
            transfer_id: transfer_id.to_string(),
            peer: source.to_string(),
            filename: name,
            total_bytes: total,
            resume_from,
            timestamp_ms: self.shared.clock.unix_ms(),
        })
    }

    pub async fn user_reject_file(&self, transfer_id: &str) -> Result<(), CoreError> {
        self.user_reject_file_reported(transfer_id)
            .await
            .map(|_| ())
    }

    /// Batch accepts pending incoming file offers, optionally filtered by peer.
    pub async fn batch_accept_files(
        &self,
        peer_filter: Option<&str>,
    ) -> Result<FileBatchDecisionReport, CoreError> {
        let target_peer = if let Some(p) = peer_filter {
            match self.resolve_peer(p) {
                Ok(id) => Some(id),
                Err(_) => {
                    return Ok(FileBatchDecisionReport {
                        ok: true,
                        action: "accepted".to_string(),
                        accepted_count: 0,
                        rejected_count: 0,
                        total_evaluated: 0,
                        decisions: Vec::new(),
                    });
                }
            }
        } else {
            None
        };
        let candidates: Vec<String> = {
            let hubs = self.shared.hubs.lock().expect("hubs");
            hubs.files
                .offered()
                .into_iter()
                .filter(|t| match &target_peer {
                    Some(expected) => &t.source == expected,
                    None => true,
                })
                .map(|t| t.transfer_id)
                .collect()
        };
        let mut reports = Vec::with_capacity(candidates.len());
        for tid in &candidates {
            if let Ok(rep) = self.user_accept_file_reported(tid).await {
                reports.push(rep);
            }
        }
        let accepted_count = reports.len();
        Ok(FileBatchDecisionReport {
            ok: true,
            action: "accepted".to_string(),
            accepted_count,
            rejected_count: 0,
            total_evaluated: candidates.len(),
            decisions: reports,
        })
    }

    /// Batch rejects pending incoming file offers, optionally filtered by peer.
    pub async fn batch_reject_files(
        &self,
        peer_filter: Option<&str>,
    ) -> Result<FileBatchDecisionReport, CoreError> {
        let target_peer = if let Some(p) = peer_filter {
            match self.resolve_peer(p) {
                Ok(id) => Some(id),
                Err(_) => {
                    return Ok(FileBatchDecisionReport {
                        ok: true,
                        action: "rejected".to_string(),
                        accepted_count: 0,
                        rejected_count: 0,
                        total_evaluated: 0,
                        decisions: Vec::new(),
                    });
                }
            }
        } else {
            None
        };
        let candidates: Vec<String> = {
            let hubs = self.shared.hubs.lock().expect("hubs");
            hubs.files
                .offered()
                .into_iter()
                .filter(|t| match &target_peer {
                    Some(expected) => &t.source == expected,
                    None => true,
                })
                .map(|t| t.transfer_id)
                .collect()
        };
        let mut reports = Vec::with_capacity(candidates.len());
        for tid in &candidates {
            if let Ok(rep) = self.user_reject_file_reported(tid).await {
                reports.push(rep);
            }
        }
        let rejected_count = reports.len();
        Ok(FileBatchDecisionReport {
            ok: true,
            action: "rejected".to_string(),
            accepted_count: 0,
            rejected_count,
            total_evaluated: candidates.len(),
            decisions: reports,
        })
    }

    /// Queries pending incoming file offers with optional transfer ID or peer filtering.
    pub fn file_offers(
        &self,
        id_filter: Option<&str>,
        peer_filter: Option<&str>,
    ) -> Result<FileOffersReport, CoreError> {
        let target_peer = if let Some(p) = peer_filter {
            match self.resolve_peer(p) {
                Ok(id) => Some(id),
                Err(_) => {
                    return Ok(FileOffersReport {
                        ok: true,
                        count: 0,
                        auto_accept_trusted: self
                            .shared
                            .auto_accept_trusted
                            .load(Ordering::Relaxed),
                        offers: Vec::new(),
                    });
                }
            }
        } else {
            None
        };
        let raw_offers = self.offered_files();
        let mut filtered = Vec::new();
        for t in raw_offers {
            if let Some(expected_id) = id_filter {
                if t.transfer_id != expected_id {
                    continue;
                }
            }
            if let Some(ref expected_peer) = target_peer {
                if &t.source != expected_peer {
                    continue;
                }
            }
            let peer_alias = self.peer_alias(&t.source);
            let disp = self.peer_display_name(&t.source);
            let peer_name = if disp == t.source.as_str() {
                None
            } else {
                Some(disp)
            };
            let total_bytes: u64 = t.files.iter().map(|f| f.size).sum();
            let (name, sha256) = t
                .files
                .first()
                .map(|f| (f.name.clone(), f.sha256.clone()))
                .unwrap_or_default();
            filtered.push(FileOfferDto {
                transfer_id: t.transfer_id,
                filename: name,
                total_bytes,
                resume_from: t.resume_from.unwrap_or(0),
                source: t.source.to_string(),
                peer: t.source.to_string(),
                peer_alias,
                peer_name,
                size: total_bytes,
                sha256,
                timestamp_ms: t.offered_ms,
                offered_ms: t.offered_ms,
            });
        }
        if id_filter.is_some() && filtered.is_empty() {
            return Err(CoreError::UnknownTransfer);
        }
        Ok(FileOffersReport {
            ok: true,
            count: filtered.len(),
            auto_accept_trusted: self.shared.auto_accept_trusted.load(Ordering::Relaxed),
            offers: filtered,
        })
    }

    /// Status and configuration of auto-accept policy for trusted peers.
    pub fn auto_accept_status(&self) -> AutoAcceptReport {
        AutoAcceptReport {
            ok: true,
            enabled: self.shared.auto_accept_trusted.load(Ordering::Relaxed),
            auto_accepted_count: self.shared.auto_accepted_count.load(Ordering::Relaxed),
        }
    }

    /// Read the current granular auto-accept policy.
    pub fn auto_accept_policy(&self) -> AutoAcceptPolicy {
        self.shared
            .auto_accept_policy
            .lock()
            .expect("auto_accept_policy")
            .clone()
    }

    /// Comprehensive status and configuration report for granular file auto-accept policy.
    pub fn auto_accept_policy_report(&self) -> AutoAcceptPolicyReport {
        AutoAcceptPolicyReport {
            ok: true,
            policy: self.auto_accept_policy(),
            auto_accepted_count: self.shared.auto_accepted_count.load(Ordering::Relaxed),
            message: "auto-accept policy report".to_string(),
        }
    }

    /// Update the granular auto-accept policy and persist to disk atomically.
    pub fn set_auto_accept_policy(
        &self,
        policy: AutoAcceptPolicy,
    ) -> Result<AutoAcceptPolicyReport, CoreError> {
        let now = self.shared.clock.unix_ms();
        crate::store::save_auto_accept_policy(&self.shared.cfg.data_dir, &policy)
            .map_err(|e| CoreError::File(format!("failed to save auto_accept.json: {e}")))?;
        self.shared
            .auto_accept_trusted
            .store(policy.enabled, Ordering::Relaxed);
        *self
            .shared
            .auto_accept_policy
            .lock()
            .expect("auto_accept_policy") = policy.clone();

        self.emit(UiEvent::auto_accept_policy_changed(
            policy.enabled,
            policy.allowed_groups.clone(),
            policy.allowed_tags.clone(),
            policy
                .allowed_types
                .iter()
                .map(|t| t.as_str().to_string())
                .collect(),
            policy.max_file_size,
            now,
        ));

        self.record_audit(
            AuditCategory::File,
            AuditSeverity::Info,
            "auto_accept_policy_changed",
            None::<String>,
            format!(
                "Updated file auto-accept policy: enabled={}, groups={:?}, tags={:?}, types={:?}, max_size={:?}",
                policy.enabled,
                policy.allowed_groups,
                policy.allowed_tags,
                policy.allowed_types,
                policy.max_file_size
            ),
            true,
        );

        Ok(AutoAcceptPolicyReport {
            ok: true,
            policy,
            auto_accepted_count: self.shared.auto_accepted_count.load(Ordering::Relaxed),
            message: "auto-accept policy updated successfully".to_string(),
        })
    }

    /// Configures the auto-accept policy for trusted peers and emits `UiEvent::FileAutoAcceptChanged`.
    pub fn set_auto_accept(&self, enabled: bool) -> AutoAcceptReport {
        let mut policy = self.auto_accept_policy();
        policy.enabled = enabled;
        let _ = self.set_auto_accept_policy(policy);
        self.emit(UiEvent::FileAutoAcceptChanged { enabled });
        self.auto_accept_status()
    }

    pub async fn offer_and_send_bytes(
        &self,
        peer: &DeviceId,
        name: &str,
        data: &[u8],
        _wait_accept: bool,
    ) -> Result<String, CoreError> {
        // Symmetric with the receiver's cap: never offer bytes the peer is
        // obliged to refuse, and never clone a body we cannot hold.
        if data.len() as u64 > tetherly_core::FILE_MAX {
            return Err(CoreError::FileTooLarge(tetherly_core::FILE_MAX));
        }
        // Content-addressed: the same bytes re-offered after an interruption
        // carry the same id, so the receiver's persisted partial can be matched
        // and resumed. Different content -> different id -> fresh transfer.
        let digest = tetherly_core::hex_sha256(data);
        let transfer_id = format!("tr_{}", &digest[..16]);
        let offer = FileOffer {
            transfer_id: transfer_id.clone(),
            files: vec![tetherly_core::FileMeta {
                name: name.into(),
                size: data.len() as u64,
                sha256: digest.clone(),
                bundle: None,
                sha256_trailer: false,
            }],
        };
        self.insert_pending_out(
            transfer_id.clone(),
            OutboundFile {
                peer: peer.clone(),
                name: name.into(),
                source: OutboundSource::Bytes(data.to_vec()),
                size: data.len() as u64,
                created_mono_ms: 0,
            },
        )?;
        let now = self.shared.clock.unix_ms();
        self.shared
            .active_transfers
            .lock()
            .expect("transfers")
            .insert(
                transfer_id.clone(),
                ActiveTransfer {
                    transfer_id: transfer_id.clone(),
                    peer: peer.clone(),
                    direction: TransferDirection::Outbound,
                    filename: name.into(),
                    total: data.len() as u64,
                    transferred: 0,
                    speed_bps: 0,
                    phase: TransferPhase::Transferring,
                    error: None,
                    started_ms: now,
                    updated_ms: now,
                    resume_offset: None,
                    is_resumed: false,
                    last_progress_emit_ms: 0,
                },
            );
        let outbox_id = format!("out_{transfer_id}_{now}");
        let alias = self.peer_alias(peer);
        self.shared
            .outbox_engine
            .lock()
            .expect("outbox_engine")
            .push(OutboxEntry {
                id: outbox_id.clone(),
                transfer_id: transfer_id.clone(),
                peer: peer.to_string(),
                peer_alias: alias,
                filename: name.to_string(),
                size: data.len() as u64,
                sha256: digest,
                source_path: None,
                status: OutboxStatus::InFlight,
                error: None,
                started_ms: now,
                completed_ms: None,
                speed_bps: 0,
            });
        self.emit(UiEvent::outbox_updated(
            outbox_id,
            &transfer_id,
            peer.to_string(),
            name,
            data.len() as u64,
            OutboxStatus::InFlight.as_str(),
            now,
        ));
        let frame = offer.to_frame()?;
        if let Err(e) = self.send_to(peer, frame).await {
            self.shared
                .pending_out
                .lock()
                .expect("pending")
                .remove(&transfer_id);
            self.set_transfer_phase(&transfer_id, TransferPhase::Failed, Some(e.to_string()));
            return Err(e);
        }
        let _ = _wait_accept;
        Ok(transfer_id)
    }

    /// Offer and stream a file directly from a filesystem path. Reads the file
    /// in 64 KiB chunks for incremental SHA-256 calculation and outbound streaming,
    /// avoiding full in-memory buffering (O(1) memory bound).
    pub async fn offer_and_send_file(
        &self,
        peer: &DeviceId,
        path: &std::path::Path,
        name: Option<&str>,
    ) -> Result<String, CoreError> {
        self.offer_and_send_file_as(peer, path, name, None, None)
            .await
    }

    /// [`Self::offer_and_send_file`] with the payload's packing announced
    /// (`FileMeta::bundle`, v0.3.3 folder transfer). `sha256` is the content
    /// digest when the caller produced the file and hashed it on the way
    /// (a packed folder); `None` hashes the file here.
    pub(crate) async fn offer_and_send_file_as(
        &self,
        peer: &DeviceId,
        path: &std::path::Path,
        name: Option<&str>,
        bundle: Option<&str>,
        sha256: Option<String>,
    ) -> Result<String, CoreError> {
        let path = self.validate_send_source_path(path)?;
        let meta = std::fs::metadata(&path)?;
        let size = meta.len();
        let filename = name
            .map(|s| s.to_string())
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "file.bin".to_string());
        let safe_name = tetherly_core::sanitize_file_name(&filename)?;

        // Stream file in 64 KiB chunks to compute SHA-256 with O(1) memory.
        // Off-thread: a whole-file read can stall a tokio worker for seconds
        // on large payloads (up to FILE_MAX), starving every other task on it.
        let digest = match sha256 {
            Some(d) => d,
            None => {
                let hash_path = path.to_path_buf();
                run_blocking_file_hash(move || -> Result<String, std::io::Error> {
                    let mut hasher = tetherly_core::IncrementalSha256::new();
                    use std::io::Read;
                    let mut f = std::fs::File::open(&hash_path)?;
                    let mut buf = [0u8; tetherly_core::FILE_CHUNK];
                    loop {
                        let n = f.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        hasher.update(&buf[..n]);
                    }
                    Ok(hasher.finalize_hex())
                })
                .await?
            }
        };
        let transfer_id = format!("tr_{}", &digest[..16]);
        let meta = tetherly_core::FileMeta {
            name: safe_name,
            size,
            sha256: digest,
            bundle: bundle.map(str::to_string),
            sha256_trailer: false,
        };
        let source_path = path.to_string_lossy().to_string();
        self.register_outbound_offer(
            peer,
            transfer_id,
            meta,
            OutboundSource::Path(path),
            Some(source_path),
        )
        .await
    }

    /// v0.4.1: offer the folder `scan` was taken of as a tar generated while
    /// it is sent — no staged copy, and the first byte goes out as soon as
    /// the peer accepts. Only for peers with [`tetherly_core::FILE_STREAM_CAP`]:
    /// the digest is unknown until the end, so it follows the data as a
    /// sealed trailer. The transfer id derives from the tree's fingerprint,
    /// so re-offering an unchanged folder resumes.
    pub(crate) async fn offer_and_stream_folder(
        &self,
        peer: &DeviceId,
        folder: &str,
        scan: std::sync::Arc<super::bundle::DirScan>,
    ) -> Result<String, CoreError> {
        let safe = tetherly_core::sanitize_file_name(folder)?;
        let name = format!("{safe}{}", super::bundle::TAR_SUFFIX);
        let transfer_id = format!("tr_{}", &scan.fingerprint[..16]);
        let meta = tetherly_core::FileMeta {
            name,
            size: scan.total,
            sha256: tetherly_core::SHA256_TRAILER_PLACEHOLDER.to_string(),
            bundle: Some(tetherly_core::BUNDLE_DIR_TAR.to_string()),
            sha256_trailer: true,
        };
        // No source path: an outbox resend re-offers files, not folders.
        self.register_outbound_offer(peer, transfer_id, meta, OutboundSource::Dir(scan), None)
            .await
    }

    /// Record an outbound offer (pending source, active transfer, outbox
    /// entry) and send it to `peer`.
    async fn register_outbound_offer(
        &self,
        peer: &DeviceId,
        transfer_id: String,
        meta: tetherly_core::FileMeta,
        source: OutboundSource,
        source_path: Option<String>,
    ) -> Result<String, CoreError> {
        let safe_name = meta.name.clone();
        let size = meta.size;
        let digest = meta.sha256.clone();
        let offer = FileOffer {
            transfer_id: transfer_id.clone(),
            files: vec![meta],
        };
        self.insert_pending_out(
            transfer_id.clone(),
            OutboundFile {
                peer: peer.clone(),
                name: safe_name.clone(),
                source,
                size,
                created_mono_ms: 0,
            },
        )?;
        let now = self.shared.clock.unix_ms();
        self.shared
            .active_transfers
            .lock()
            .expect("transfers")
            .insert(
                transfer_id.clone(),
                ActiveTransfer {
                    transfer_id: transfer_id.clone(),
                    peer: peer.clone(),
                    direction: TransferDirection::Outbound,
                    filename: safe_name.clone(),
                    total: size,
                    transferred: 0,
                    speed_bps: 0,
                    phase: TransferPhase::Transferring,
                    error: None,
                    started_ms: now,
                    updated_ms: now,
                    resume_offset: None,
                    is_resumed: false,
                    last_progress_emit_ms: 0,
                },
            );
        let outbox_id = format!("out_{transfer_id}_{now}");
        let alias = self.peer_alias(peer);
        self.shared
            .outbox_engine
            .lock()
            .expect("outbox_engine")
            .push(OutboxEntry {
                id: outbox_id.clone(),
                transfer_id: transfer_id.clone(),
                peer: peer.to_string(),
                peer_alias: alias,
                filename: safe_name.clone(),
                size,
                sha256: digest,
                source_path,
                status: OutboxStatus::InFlight,
                error: None,
                started_ms: now,
                completed_ms: None,
                speed_bps: 0,
            });
        self.emit(UiEvent::outbox_updated(
            outbox_id,
            &transfer_id,
            peer.to_string(),
            &safe_name,
            size,
            OutboxStatus::InFlight.as_str(),
            now,
        ));
        let frame = offer.to_frame()?;
        if let Err(e) = self.send_to(peer, frame).await {
            self.shared
                .pending_out
                .lock()
                .expect("pending")
                .remove(&transfer_id);
            self.set_transfer_phase(&transfer_id, TransferPhase::Failed, Some(e.to_string()));
            return Err(e);
        }
        Ok(transfer_id)
    }

    /// Offer and stream a file to multiple targets matched by a `TargetSelector`.
    /// Performs single-pass file reading and SHA-256 calculation (O(1) memory bound),
    /// generates unique transfer IDs and Outbox entries for each online peer,
    /// sends FileOffer frames concurrently, and produces an aggregated MultiFileSendReport.
    pub async fn offer_and_send_file_multi(
        &self,
        selector: &TargetSelector,
        path: &std::path::Path,
        name: Option<&str>,
    ) -> Result<MultiFileSendReport, CoreError> {
        let path = self.validate_send_source_path(path)?;
        let meta = std::fs::metadata(&path)?;
        let size = meta.len();
        let filename = name
            .map(|s| s.to_string())
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "file.bin".to_string());
        let safe_name = tetherly_core::sanitize_file_name(&filename)?;

        // Single-pass stream in 64 KiB chunks to compute SHA-256 with O(1) memory
        // bound. Off-thread so a large read cannot stall the async runtime.
        let hash_path = path.to_path_buf();
        let digest = run_blocking_file_hash(move || -> Result<String, std::io::Error> {
            let mut hasher = tetherly_core::IncrementalSha256::new();
            use std::io::Read;
            let mut f = std::fs::File::open(&hash_path)?;
            let mut buf = [0u8; tetherly_core::FILE_CHUNK];
            loop {
                let n = f.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(hasher.finalize_hex())
        })
        .await?;

        let targets = self.resolve_dispatch_targets(selector)?;
        let live = self.live_peers();
        let live_map: std::collections::HashSet<DeviceId> =
            live.into_iter().map(|p| p.device_id).collect();

        let now = self.shared.clock.unix_ms();
        static MULTI_TRANSFER_COUNTER: AtomicU64 = AtomicU64::new(1);

        let mut dispatches = Vec::with_capacity(targets.len());
        let mut success_count = 0;
        let mut skipped_offline_count = 0;
        let mut failed_count = 0;

        for peer_id in &targets {
            let peer_str = peer_id.to_string();
            let alias = self.peer_alias(peer_id);

            if !live_map.contains(peer_id) {
                skipped_offline_count += 1;
                dispatches.push(PeerFileSendItem {
                    peer: peer_str,
                    peer_alias: alias,
                    transfer_id: None,
                    outbox_id: None,
                    success: false,
                    error: Some("peer is offline".to_string()),
                });
                continue;
            }

            let seq = MULTI_TRANSFER_COUNTER.fetch_add(1, Ordering::Relaxed);
            let peer_short = &peer_id.as_str()[..8.min(peer_id.as_str().len())];
            let transfer_id = format!("tr_{}_{}_{seq}", &digest[..10], peer_short);
            let offer = FileOffer {
                transfer_id: transfer_id.clone(),
                files: vec![tetherly_core::FileMeta {
                    name: safe_name.clone(),
                    size,
                    sha256: digest.clone(),
                    bundle: None,
                    sha256_trailer: false,
                }],
            };

            self.insert_pending_out(
                transfer_id.clone(),
                OutboundFile {
                    peer: peer_id.clone(),
                    name: safe_name.clone(),
                    source: OutboundSource::Path(path.to_path_buf()),
                    size,
                    created_mono_ms: 0,
                },
            )?;

            self.shared
                .active_transfers
                .lock()
                .expect("transfers")
                .insert(
                    transfer_id.clone(),
                    ActiveTransfer {
                        transfer_id: transfer_id.clone(),
                        peer: peer_id.clone(),
                        direction: TransferDirection::Outbound,
                        filename: safe_name.clone(),
                        total: size,
                        transferred: 0,
                        speed_bps: 0,
                        phase: TransferPhase::Transferring,
                        error: None,
                        started_ms: now,
                        updated_ms: now,
                        resume_offset: None,
                        is_resumed: false,
                        last_progress_emit_ms: 0,
                    },
                );

            let outbox_id = format!("out_{transfer_id}_{now}");
            self.shared
                .outbox_engine
                .lock()
                .expect("outbox_engine")
                .push(OutboxEntry {
                    id: outbox_id.clone(),
                    transfer_id: transfer_id.clone(),
                    peer: peer_str.clone(),
                    peer_alias: alias.clone(),
                    filename: safe_name.clone(),
                    size,
                    sha256: digest.clone(),
                    source_path: Some(path.to_string_lossy().to_string()),
                    status: OutboxStatus::InFlight,
                    error: None,
                    started_ms: now,
                    completed_ms: None,
                    speed_bps: 0,
                });

            self.emit(UiEvent::outbox_updated(
                outbox_id.clone(),
                &transfer_id,
                peer_id.to_string(),
                &safe_name,
                size,
                OutboxStatus::InFlight.as_str(),
                now,
            ));

            let frame_res = offer.to_frame();
            let send_res = match frame_res {
                Ok(frame) => self.send_to(peer_id, frame).await,
                Err(e) => Err(e),
            };

            match send_res {
                Ok(_) => {
                    success_count += 1;
                    dispatches.push(PeerFileSendItem {
                        peer: peer_str,
                        peer_alias: alias,
                        transfer_id: Some(transfer_id),
                        outbox_id: Some(outbox_id),
                        success: true,
                        error: None,
                    });
                }
                Err(e) => {
                    failed_count += 1;
                    let err_str = e.to_string();
                    self.set_transfer_phase(
                        &transfer_id,
                        TransferPhase::Failed,
                        Some(err_str.clone()),
                    );
                    dispatches.push(PeerFileSendItem {
                        peer: peer_str,
                        peer_alias: alias,
                        transfer_id: Some(transfer_id),
                        outbox_id: Some(outbox_id),
                        success: false,
                        error: Some(err_str),
                    });
                }
            }
        }

        self.record_audit(
            AuditCategory::File,
            AuditSeverity::Info,
            "file_multi_sent",
            None::<String>,
            format!(
                "Multicast file '{}' ({size} bytes) via {} (targets: {}, success: {}, skipped: {}, failed: {})",
                safe_name,
                selector.as_label(),
                targets.len(),
                success_count,
                skipped_offline_count,
                failed_count
            ),
            failed_count == 0,
        );

        self.emit(UiEvent::multi_dispatch_completed(
            "file",
            selector.as_label(),
            targets.len(),
            success_count,
            skipped_offline_count,
            failed_count,
            now,
        ));

        Ok(MultiFileSendReport {
            ok: success_count > 0 || (targets.is_empty() && skipped_offline_count == 0),
            selector: selector.clone(),
            filename: safe_name,
            size,
            sha256: digest,
            target_count: targets.len(),
            success_count,
            skipped_offline_count,
            failed_count,
            dispatches,
        })
    }

    pub async fn offer_and_send_bytes_multi(
        &self,
        selector: &TargetSelector,
        name: &str,
        data: &[u8],
    ) -> Result<MultiFileSendReport, CoreError> {
        let size = data.len() as u64;
        if size > tetherly_core::FILE_MAX {
            return Err(CoreError::FileTooLarge(tetherly_core::FILE_MAX));
        }
        let safe_name = tetherly_core::sanitize_file_name(name)?;
        let digest = tetherly_core::hex_sha256(data);

        let targets = self.resolve_dispatch_targets(selector)?;
        let live = self.live_peers();
        let live_map: std::collections::HashSet<DeviceId> =
            live.into_iter().map(|p| p.device_id).collect();

        let now = self.shared.clock.unix_ms();
        static MULTI_BYTES_COUNTER: AtomicU64 = AtomicU64::new(1);

        let mut dispatches = Vec::with_capacity(targets.len());
        let mut success_count = 0;
        let mut skipped_offline_count = 0;
        let mut failed_count = 0;

        for peer_id in &targets {
            let peer_str = peer_id.to_string();
            let alias = self.peer_alias(peer_id);

            if !live_map.contains(peer_id) {
                skipped_offline_count += 1;
                dispatches.push(PeerFileSendItem {
                    peer: peer_str,
                    peer_alias: alias,
                    transfer_id: None,
                    outbox_id: None,
                    success: false,
                    error: Some("peer is offline".to_string()),
                });
                continue;
            }

            let seq = MULTI_BYTES_COUNTER.fetch_add(1, Ordering::Relaxed);
            let peer_short = &peer_id.as_str()[..8.min(peer_id.as_str().len())];
            let transfer_id = format!("tr_{}_{}_{seq}", &digest[..10], peer_short);
            let offer = FileOffer {
                transfer_id: transfer_id.clone(),
                files: vec![tetherly_core::FileMeta {
                    name: safe_name.clone(),
                    size,
                    sha256: digest.clone(),
                    bundle: None,
                    sha256_trailer: false,
                }],
            };

            self.insert_pending_out(
                transfer_id.clone(),
                OutboundFile {
                    peer: peer_id.clone(),
                    name: safe_name.clone(),
                    source: OutboundSource::Bytes(data.to_vec()),
                    size,
                    created_mono_ms: 0,
                },
            )?;

            self.shared
                .active_transfers
                .lock()
                .expect("transfers")
                .insert(
                    transfer_id.clone(),
                    ActiveTransfer {
                        transfer_id: transfer_id.clone(),
                        peer: peer_id.clone(),
                        direction: TransferDirection::Outbound,
                        filename: safe_name.clone(),
                        total: size,
                        transferred: 0,
                        speed_bps: 0,
                        phase: TransferPhase::Transferring,
                        error: None,
                        started_ms: now,
                        updated_ms: now,
                        resume_offset: None,
                        is_resumed: false,
                        last_progress_emit_ms: 0,
                    },
                );

            let outbox_id = format!("out_{transfer_id}_{now}");
            self.shared
                .outbox_engine
                .lock()
                .expect("outbox_engine")
                .push(OutboxEntry {
                    id: outbox_id.clone(),
                    transfer_id: transfer_id.clone(),
                    peer: peer_str.clone(),
                    peer_alias: alias.clone(),
                    filename: safe_name.clone(),
                    size,
                    sha256: digest.clone(),
                    source_path: None,
                    status: OutboxStatus::InFlight,
                    error: None,
                    started_ms: now,
                    completed_ms: None,
                    speed_bps: 0,
                });

            self.emit(UiEvent::outbox_updated(
                outbox_id.clone(),
                &transfer_id,
                peer_id.to_string(),
                &safe_name,
                size,
                OutboxStatus::InFlight.as_str(),
                now,
            ));

            let frame_res = offer.to_frame();
            let send_res = match frame_res {
                Ok(frame) => self.send_to(peer_id, frame).await,
                Err(e) => Err(e),
            };

            match send_res {
                Ok(_) => {
                    success_count += 1;
                    dispatches.push(PeerFileSendItem {
                        peer: peer_str,
                        peer_alias: alias,
                        transfer_id: Some(transfer_id),
                        outbox_id: Some(outbox_id),
                        success: true,
                        error: None,
                    });
                }
                Err(e) => {
                    failed_count += 1;
                    let err_str = e.to_string();
                    self.set_transfer_phase(
                        &transfer_id,
                        TransferPhase::Failed,
                        Some(err_str.clone()),
                    );
                    dispatches.push(PeerFileSendItem {
                        peer: peer_str,
                        peer_alias: alias,
                        transfer_id: Some(transfer_id),
                        outbox_id: Some(outbox_id),
                        success: false,
                        error: Some(err_str),
                    });
                }
            }
        }

        self.record_audit(
            AuditCategory::File,
            AuditSeverity::Info,
            "file_multi_sent",
            None::<String>,
            format!(
                "Multicast in-memory file '{}' ({size} bytes) via {} (targets: {}, success: {}, skipped: {}, failed: {})",
                safe_name,
                selector.as_label(),
                targets.len(),
                success_count,
                skipped_offline_count,
                failed_count
            ),
            failed_count == 0,
        );

        self.emit(UiEvent::multi_dispatch_completed(
            "file",
            selector.as_label(),
            targets.len(),
            success_count,
            skipped_offline_count,
            failed_count,
            now,
        ));

        Ok(MultiFileSendReport {
            ok: success_count > 0 || (targets.is_empty() && skipped_offline_count == 0),
            selector: selector.clone(),
            filename: safe_name,
            size,
            sha256: digest,
            target_count: targets.len(),
            success_count,
            skipped_offline_count,
            failed_count,
            dispatches,
        })
    }

    /// Offer and stream multiple files as a batch operation to a connected peer.
    pub async fn send_files_batch(
        &self,
        peer: &DeviceId,
        paths: &[std::path::PathBuf],
    ) -> Result<BatchSendReport, CoreError> {
        let items: Vec<BatchSendItem> = paths
            .iter()
            .map(|p| BatchSendItem {
                path: Some(p.to_string_lossy().to_string()),
                name: None,
                data_base64: None,
            })
            .collect();
        self.send_batch_items(peer, items).await
    }

    /// Submit a heterogeneous batch of file paths or in-memory base64 buffers to a peer.
    pub async fn send_batch_items(
        &self,
        peer: &DeviceId,
        items: Vec<BatchSendItem>,
    ) -> Result<BatchSendReport, CoreError> {
        let total_files = items.len();
        if total_files == 0 {
            return Err(CoreError::File("batch items list is empty".into()));
        }
        let batch_hex = tetherly_core::hex_sha256(
            format!("{}:{}:{}", peer, self.shared.clock.unix_ms(), total_files).as_bytes(),
        );
        let batch_id = format!("tbt_{}", &batch_hex[..12]);
        let mut reports = Vec::with_capacity(total_files);
        let mut total_bytes: u64 = 0;
        let mut successful_files = 0;
        let mut failed_files = 0;

        for item in items {
            if let Some(ref path_str) = item.path {
                let requested = std::path::Path::new(path_str);
                let p = match self.validate_send_source_path(requested) {
                    Ok(path) => path,
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: item.name.clone().unwrap_or_else(|| "file.bin".into()),
                            size: 0,
                            sha256: None,
                            status: "failed".to_string(),
                            error: Some(e.to_string()),
                        });
                        failed_files += 1;
                        continue;
                    }
                };
                let fname = item.name.clone().unwrap_or_else(|| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file.bin")
                        .to_string()
                });
                let safe_name = match tetherly_core::sanitize_file_name(&fname) {
                    Ok(n) => n,
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: fname,
                            size: 0,
                            sha256: None,
                            status: "failed".to_string(),
                            error: Some(format!("invalid file name: {e}")),
                        });
                        failed_files += 1;
                        continue;
                    }
                };
                if !p.is_file() {
                    reports.push(BatchTransferItemReport {
                        transfer_id: None,
                        name: safe_name,
                        size: 0,
                        sha256: None,
                        status: "failed".to_string(),
                        error: Some("not a regular file or file not found".into()),
                    });
                    failed_files += 1;
                    continue;
                }
                let meta = match std::fs::metadata(&p) {
                    Ok(m) => m,
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: safe_name,
                            size: 0,
                            sha256: None,
                            status: "failed".to_string(),
                            error: Some(format!("cannot read file metadata: {e}")),
                        });
                        failed_files += 1;
                        continue;
                    }
                };
                let size = meta.len();
                if size > tetherly_core::FILE_MAX {
                    reports.push(BatchTransferItemReport {
                        transfer_id: None,
                        name: safe_name,
                        size,
                        sha256: None,
                        status: "failed".to_string(),
                        error: Some("file exceeds FILE_MAX (64 GiB)".into()),
                    });
                    failed_files += 1;
                    continue;
                }
                match self.offer_and_send_file(peer, &p, Some(&safe_name)).await {
                    Ok(transfer_id) => {
                        let sha = transfer_id.strip_prefix("tr_").map(|s| s.to_string());
                        reports.push(BatchTransferItemReport {
                            transfer_id: Some(transfer_id),
                            name: safe_name,
                            size,
                            sha256: sha,
                            status: "sent".to_string(),
                            error: None,
                        });
                        successful_files += 1;
                        total_bytes += size;
                    }
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: safe_name,
                            size,
                            sha256: None,
                            status: "failed".to_string(),
                            error: Some(e.to_string()),
                        });
                        failed_files += 1;
                    }
                }
            } else if let Some(ref b64) = item.data_base64 {
                use base64::Engine;
                let decoded = match base64::engine::general_purpose::STANDARD.decode(b64.as_bytes())
                {
                    Ok(b) => b,
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: item.name.clone().unwrap_or_else(|| "payload.bin".into()),
                            size: 0,
                            sha256: None,
                            status: "failed".to_string(),
                            error: Some(format!("invalid base64: {e}")),
                        });
                        failed_files += 1;
                        continue;
                    }
                };
                let fname = item
                    .name
                    .clone()
                    .unwrap_or_else(|| "upload.bin".to_string());
                let safe_name = match tetherly_core::sanitize_file_name(&fname) {
                    Ok(n) => n,
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: fname,
                            size: 0,
                            sha256: None,
                            status: "failed".to_string(),
                            error: Some(format!("invalid file name: {e}")),
                        });
                        failed_files += 1;
                        continue;
                    }
                };
                let size = decoded.len() as u64;
                if size > tetherly_core::FILE_MAX {
                    reports.push(BatchTransferItemReport {
                        transfer_id: None,
                        name: safe_name,
                        size,
                        sha256: None,
                        status: "failed".to_string(),
                        error: Some("file exceeds FILE_MAX (64 GiB)".into()),
                    });
                    failed_files += 1;
                    continue;
                }
                let digest = tetherly_core::hex_sha256(&decoded);
                match self
                    .offer_and_send_bytes(peer, &safe_name, &decoded, false)
                    .await
                {
                    Ok(transfer_id) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: Some(transfer_id),
                            name: safe_name,
                            size,
                            sha256: Some(digest),
                            status: "sent".to_string(),
                            error: None,
                        });
                        successful_files += 1;
                        total_bytes += size;
                    }
                    Err(e) => {
                        reports.push(BatchTransferItemReport {
                            transfer_id: None,
                            name: safe_name,
                            size,
                            sha256: Some(digest),
                            status: "failed".to_string(),
                            error: Some(e.to_string()),
                        });
                        failed_files += 1;
                    }
                }
            } else {
                reports.push(BatchTransferItemReport {
                    transfer_id: None,
                    name: item.name.clone().unwrap_or_else(|| "unknown".into()),
                    size: 0,
                    sha256: None,
                    status: "failed".to_string(),
                    error: Some("either path or data_base64 must be provided".into()),
                });
                failed_files += 1;
            }
        }

        let peer_alias = self.peer_alias(peer);
        Ok(BatchSendReport {
            ok: successful_files > 0 || total_files == 0,
            batch_id,
            peer: peer.to_string(),
            peer_alias,
            total_files,
            successful_files,
            failed_files,
            total_bytes,
            items: reports,
        })
    }

    pub(super) fn sweep_pending_out(&self) -> usize {
        let now_mono = self.shared.clock.monotonic_ms();
        let expired: Vec<String> = {
            let mut pending = self.shared.pending_out.lock().expect("pending");
            let ids: Vec<String> = pending
                .iter()
                .filter(|(_, e)| now_mono.saturating_sub(e.created_mono_ms) >= PENDING_OUT_TTL_MS)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                pending.remove(id);
            }
            ids
        };
        let count = expired.len();
        for tid in expired {
            self.set_transfer_phase(&tid, TransferPhase::Failed, Some("offer expired".into()));
        }
        count
    }

    fn insert_pending_out(
        &self,
        transfer_id: String,
        entry: OutboundFile,
    ) -> Result<(), CoreError> {
        self.insert_pending_out_with_limits(
            transfer_id,
            entry,
            PENDING_OUT_MAX_ENTRIES,
            PENDING_OUT_MAX_BYTES,
        )
    }

    fn insert_pending_out_with_limits(
        &self,
        transfer_id: String,
        mut entry: OutboundFile,
        max_entries: usize,
        max_bytes: u64,
    ) -> Result<(), CoreError> {
        let new_mem_bytes = outbound_mem_bytes(&entry);
        if new_mem_bytes > max_bytes {
            return Err(CoreError::FileTooLarge(max_bytes));
        }
        let now_mono = self.shared.clock.monotonic_ms();
        entry.created_mono_ms = now_mono;
        let evicted: Vec<(String, &'static str)> = {
            let mut pending = self.shared.pending_out.lock().expect("pending");
            let mut out = Vec::new();
            let expired_ids: Vec<String> = pending
                .iter()
                .filter(|(_, e)| now_mono.saturating_sub(e.created_mono_ms) >= PENDING_OUT_TTL_MS)
                .map(|(id, _)| id.clone())
                .collect();
            for id in expired_ids {
                pending.remove(&id);
                out.push((id, "offer expired"));
            }
            // Replacing an existing entry should not double-count its bytes/slot.
            pending.remove(&transfer_id);
            let mut mem_bytes: u64 = pending.values().map(outbound_mem_bytes).sum();
            while !pending.is_empty()
                && (pending.len() >= max_entries
                    || (new_mem_bytes > 0 && mem_bytes.saturating_add(new_mem_bytes) > max_bytes))
            {
                let oldest = pending
                    .iter()
                    .min_by(|(id_a, a), (id_b, b)| {
                        a.created_mono_ms
                            .cmp(&b.created_mono_ms)
                            .then_with(|| id_a.cmp(id_b))
                    })
                    .map(|(id, e)| (id.clone(), outbound_mem_bytes(e)));
                let Some((oldest_id, oldest_bytes)) = oldest else {
                    break;
                };
                pending.remove(&oldest_id);
                mem_bytes = mem_bytes.saturating_sub(oldest_bytes);
                out.push((oldest_id, "offer evicted due to pending queue limit"));
            }
            pending.insert(transfer_id, entry);
            out
        };
        for (tid, reason) in evicted {
            self.set_transfer_phase(&tid, TransferPhase::Failed, Some(reason.into()));
        }
        Ok(())
    }

    pub(super) async fn on_peer_accepted_file(&self, decision: &tetherly_core::FileDecision) {
        let transfer_id = decision.transfer_id.as_str();
        let (outbound, cancel_rx) = {
            let mut cancels = self.shared.transfer_cancels.lock().expect("cancels");
            let mut pending = self.shared.pending_out.lock().expect("pending");
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");

            let Some(t) = transfers.get_mut(transfer_id) else {
                return;
            };
            if t.phase == TransferPhase::Failed {
                // User cancelled before acceptance frame arrived
                pending.remove(transfer_id);
                return;
            }
            let Some(outbound) = pending.get(transfer_id) else {
                return;
            };

            let start = decision.resume_from.unwrap_or(0);
            if start > outbound.size {
                warn!(transfer = %transfer_id, "resume offset beyond local data; aborting");
                pending.remove(transfer_id);
                drop(transfers);
                drop(pending);
                drop(cancels);
                self.set_transfer_phase(
                    transfer_id,
                    TransferPhase::Failed,
                    Some("invalid resume offset".into()),
                );
                return;
            }

            let now = self.shared.clock.unix_ms();
            // A streamed folder still sends its digest trailer.
            let streamed = matches!(outbound.source, OutboundSource::Dir(_));
            if start == outbound.size && start > 0 && !streamed {
                // v0.3.1: the receiver already holds this content (dedupe);
                // nothing to send.
                pending.remove(transfer_id);
                t.transferred = start;
                t.phase = TransferPhase::Transferring;
                t.updated_ms = now;
                drop(transfers);
                drop(pending);
                drop(cancels);
                info!(transfer = %transfer_id, bytes = start, "peer already has this file; nothing sent");
                self.set_transfer_phase(transfer_id, TransferPhase::Completed, None);
                return;
            }
            if start > 0 && start % tetherly_net::filechan::CHUNK as u64 != 0 {
                warn!(transfer = %transfer_id, start, "unaligned resume offset; aborting");
                pending.remove(transfer_id);
                drop(transfers);
                drop(pending);
                drop(cancels);
                self.set_transfer_phase(
                    transfer_id,
                    TransferPhase::Failed,
                    Some("invalid resume offset".into()),
                );
                return;
            }
            if decision.reverse_pull {
                // Peer behind NAT/relay will pull chunks directly via `TFLR`
                // on `RelayChannel::File` or TCP `file_port`; keep `pending_out`
                // armed until the peer pulls or TTL/cancel clears it.
                t.transferred = start;
                if start > 0 {
                    t.resume_offset = Some(start);
                    t.is_resumed = true;
                }
                t.phase = TransferPhase::Transferring;
                t.updated_ms = now;
                debug!(transfer = %transfer_id, start, "outbound transfer armed for reverse pull");
                return;
            }

            let outbound = pending.remove(transfer_id).expect("checked above");
            t.transferred = start;
            if start > 0 {
                t.resume_offset = Some(start);
                t.is_resumed = true;
            }
            t.phase = TransferPhase::Transferring;
            t.updated_ms = now;

            let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
            cancels.insert(transfer_id.to_string(), cancel_tx);
            (outbound, cancel_rx)
        };
        let (file_port, token) = {
            let live = self.shared.live.lock().expect("live");
            let Some(peer) = live.get(&outbound.peer) else {
                warn!(transfer = %transfer_id, "accepted file but peer gone");
                self.set_transfer_phase(
                    transfer_id,
                    TransferPhase::Failed,
                    Some("peer gone".into()),
                );
                return;
            };
            let token = tetherly_crypto::file_token(&peer.handshake_hash, transfer_id.as_bytes());
            (peer.file_port.unwrap_or(self.file_port()), token)
        };
        let start = decision.resume_from.unwrap_or(0);
        let mut cancel_rx = cancel_rx;
        let node = self.clone_handle();
        let tid = transfer_id.to_string();
        tokio::spawn(async move {
            let send_fut = async {
                // Prime streamed folder tar readers BEFORE opening the data
                // channel so resuming a large directory does not burn the 3s
                // `FILE_HEADER_TIMEOUT` while re-hashing the `[0..start]` prefix.
                let primed_dir = match &outbound.source {
                    OutboundSource::Dir(scan) => {
                        let (mut reader, generator) =
                            super::bundle::spawn_dir_stream(scan.clone(), start);
                        reader.prime().await;
                        Some((reader, generator, scan.total))
                    }
                    _ => None,
                };
                let (mut stream, _) = node
                    .dial_channel_stream(
                        &outbound.peer,
                        tetherly_net::relay::RelayChannel::File,
                        file_port,
                    )
                    .await?;
                match primed_dir {
                    Some((reader, generator, total)) => {
                        node.send_dir_with_reader(
                            &mut stream,
                            &token,
                            &tid,
                            total,
                            start,
                            reader,
                            generator,
                        )
                        .await
                    }
                    None => {
                        node.send_outbound_over_stream(&mut stream, &tid, outbound, start, &token)
                            .await
                    }
                }
            };

            let res = tokio::select! {
                _ = &mut cancel_rx => {
                    info!(transfer = %tid, "outbound transfer cancelled by user");
                    node.shared.transfer_cancels.lock().expect("cancels").remove(&tid);
                    node.set_transfer_phase(
                        &tid,
                        TransferPhase::Failed,
                        Some("cancelled by user".into()),
                    );
                    return;
                }
                r = send_fut => {
                    node.shared.transfer_cancels.lock().expect("cancels").remove(&tid);
                    r
                }
            };

            match res {
                Ok(()) => {
                    node.set_transfer_phase(&tid, TransferPhase::Completed, None);
                }
                Err(ref e) => {
                    warn!(%e, transfer = %tid, "file data send failed");
                    node.set_transfer_phase(&tid, TransferPhase::Failed, Some(e.to_string()));
                }
            }
        });
    }

    async fn send_outbound_over_stream<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        stream: &mut S,
        transfer_id: &str,
        outbound: OutboundFile,
        start: u64,
        token: &[u8; 32],
    ) -> Result<(), tetherly_net::NetError> {
        match outbound.source {
            OutboundSource::Path(p) => {
                let mut f = tokio::fs::File::open(&p).await?;
                if start > 0 {
                    use tokio::io::AsyncSeekExt;
                    if let Err(e) = f.seek(std::io::SeekFrom::Start(start)).await {
                        warn!(%e, transfer = %transfer_id, "failed to seek in source file");
                        return Err(tetherly_net::NetError::Io(e));
                    }
                }
                let node_prog = self.clone_handle();
                let tid_prog = transfer_id.to_string();
                let mut file_reader = tokio::io::BufReader::with_capacity(256 * 1024, f);
                tetherly_net::filechan::send_stream_from_with_progress(
                    &mut file_reader,
                    stream,
                    token,
                    transfer_id,
                    outbound.size,
                    start,
                    move |offset, len| {
                        node_prog.update_transfer_progress(&tid_prog, offset + len as u64);
                        node_prog.shared.telemetry.record_file_tx(len as u64);
                        Ok(())
                    },
                )
                .await
            }
            OutboundSource::Bytes(ref b) => {
                let res = tetherly_net::filechan::send_chunks_from(
                    stream,
                    token,
                    transfer_id,
                    outbound.size,
                    start,
                    &b[start as usize..],
                )
                .await;
                if res.is_ok() {
                    self.update_transfer_progress(transfer_id, outbound.size);
                    self.shared
                        .telemetry
                        .record_file_tx(outbound.size.saturating_sub(start));
                }
                res
            }
            OutboundSource::Dir(scan) => {
                self.send_dir_over_stream(stream, token, transfer_id, scan, start)
                    .await
            }
        }
    }

    async fn send_dir_over_stream<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        stream: &mut S,
        token: &[u8; 32],
        transfer_id: &str,
        scan: std::sync::Arc<super::bundle::DirScan>,
        start: u64,
    ) -> Result<(), tetherly_net::NetError> {
        let total = scan.total;
        let (mut reader, generator) = super::bundle::spawn_dir_stream(scan, start);
        reader.prime().await;
        self.send_dir_with_reader(stream, token, transfer_id, total, start, reader, generator)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_dir_with_reader<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        stream: &mut S,
        token: &[u8; 32],
        transfer_id: &str,
        total: u64,
        start: u64,
        mut reader: super::bundle::ChunkReader,
        generator: tokio::task::JoinHandle<std::io::Result<[u8; 32]>>,
    ) -> Result<(), tetherly_net::NetError> {
        use tetherly_net::NetError;
        let node_prog = self.clone_handle();
        let tid_prog = transfer_id.to_string();
        let sent = tetherly_net::filechan::send_stream_from_with_progress(
            &mut reader,
            stream,
            token,
            transfer_id,
            total,
            start,
            move |offset, len| {
                node_prog.update_transfer_progress(&tid_prog, offset + len as u64);
                node_prog.shared.telemetry.record_file_tx(len as u64);
                Ok(())
            },
        )
        .await;
        // Stops the generator if the channel failed first.
        drop(reader);
        let generated = generator
            .await
            .map_err(|e| std::io::Error::other(format!("folder stream task failed: {e}")))
            .and_then(|r| r);
        match (sent, generated) {
            (Ok(()), Ok(digest)) => {
                tetherly_net::filechan::send_digest_trailer(stream, token, transfer_id, &digest)
                    .await?;
                stream.flush().await?;
                Ok(())
            }
            // The channel failed and the generator merely saw its reader go.
            (Err(e), Err(g)) if g.kind() == std::io::ErrorKind::BrokenPipe => Err(e),
            (Err(e), Ok(_)) => Err(e),
            // The generator failed (a file changed, unreadable): that is the
            // cause; any channel error is its consequence (early EOF).
            (_, Err(g)) => Err(NetError::File(g.to_string())),
        }
    }

    /// v0.4.1: send the folder tar of `scan` from `start` as it is
    /// generated, then the digest trailer. The generator runs ahead on a
    /// blocking thread; on a resume it re-hashes the prefix before the data
    /// channel opens. A folder changed since the scan aborts without a
    /// trailer, so the receiver never accepts it.
    #[cfg_attr(not(test), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    async fn send_dir_stream(
        &self,
        peer_addr: SocketAddr,
        file_port: u16,
        token: &[u8; 32],
        transfer_id: &str,
        scan: std::sync::Arc<super::bundle::DirScan>,
        start: u64,
    ) -> Result<(), tetherly_net::NetError> {
        use tetherly_net::NetError;
        let dest = SocketAddr::new(peer_addr.ip(), file_port);
        let mut stream = tokio::time::timeout(FILE_CONNECT_TIMEOUT, TcpStream::connect(dest))
            .await
            .map_err(|_| NetError::Timeout)??;
        self.send_dir_over_stream(&mut stream, token, transfer_id, scan, start)
            .await
    }

    /// Send file bytes from `start` (the resume offset) to the end of `data`,
    /// where `data` holds the whole file and `total` is its length on the wire.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_file_data(
        &self,
        peer_addr: SocketAddr,
        file_port: u16,
        token: &[u8; 32],
        transfer_id: &str,
        total: u64,
        start: u64,
        data: &[u8],
    ) -> Result<(), tetherly_net::NetError> {
        let dest = SocketAddr::new(peer_addr.ip(), file_port);
        let mut stream = tokio::time::timeout(FILE_CONNECT_TIMEOUT, TcpStream::connect(dest))
            .await
            .map_err(|_| tetherly_net::NetError::Timeout)??;
        let res = tetherly_net::filechan::send_chunks_from(
            &mut stream,
            token,
            transfer_id,
            total,
            start,
            &data[start as usize..],
        )
        .await;
        if res.is_ok() {
            self.update_transfer_progress(transfer_id, total);
            self.shared
                .telemetry
                .record_file_tx(total.saturating_sub(start));
        }
        res
    }

    pub fn offered_files(&self) -> Vec<tetherly_core::IncomingTransfer> {
        self.shared.hubs.lock().expect("hubs").files.offered()
    }

    pub fn update_transfer_progress(&self, transfer_id: &str, transferred: u64) {
        let now = self.shared.clock.unix_ms();
        let mut emit_progress: Option<u64> = None;
        {
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");
            if let Some(t) = transfers.get_mut(transfer_id) {
                if t.phase == TransferPhase::Failed {
                    return;
                }
                let delta_bytes = transferred.saturating_sub(t.transferred);
                let delta_ms = now.saturating_sub(t.updated_ms);
                if delta_ms > 0 && delta_bytes > 0 {
                    let inst_speed = (delta_bytes * 1000) / delta_ms;
                    t.speed_bps = if t.speed_bps == 0 {
                        inst_speed
                    } else {
                        (t.speed_bps * 7 + inst_speed * 3) / 10
                    };
                }
                t.transferred = transferred;
                t.updated_ms = now;
                if transferred > 0
                    && transferred < t.total
                    && (t.last_progress_emit_ms == 0
                        || now.saturating_sub(t.last_progress_emit_ms) >= 250)
                {
                    t.last_progress_emit_ms = now.max(1);
                    emit_progress = Some(t.total);
                }
            }
        }
        if let Some(total) = emit_progress {
            self.emit(UiEvent::FileProgress {
                transfer_id: transfer_id.to_string(),
                transferred,
                total,
            });
        }
    }

    pub(super) fn prune_terminal_transfers_locked(transfers: &mut HashMap<String, ActiveTransfer>) {
        let mut terminal: Vec<(String, u64)> = transfers
            .iter()
            .filter(|(_, t)| {
                t.phase == TransferPhase::Completed || t.phase == TransferPhase::Failed
            })
            .map(|(id, t)| (id.clone(), t.updated_ms))
            .collect();
        if terminal.len() > MAX_TERMINAL_TRANSFERS {
            terminal.sort_by_key(|(_, ts)| *ts);
            let excess = terminal.len() - MAX_TERMINAL_TRANSFERS;
            for (id, _) in terminal.into_iter().take(excess) {
                transfers.remove(&id);
            }
        }
    }

    pub fn set_transfer_phase(
        &self,
        transfer_id: &str,
        phase: TransferPhase,
        error: Option<String>,
    ) {
        let now = self.shared.clock.unix_ms();
        let terminal = phase == TransferPhase::Completed || phase == TransferPhase::Failed;
        let outbox_info = {
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");
            if let Some(t) = transfers.get_mut(transfer_id) {
                if t.phase == TransferPhase::Failed && phase != TransferPhase::Failed {
                    return;
                }
                let was_in_flight =
                    t.phase == TransferPhase::Transferring || t.phase == TransferPhase::Verifying;
                if was_in_flight {
                    let mut stats = self.shared.transfer_stats.lock().expect("transfer_stats");
                    match phase {
                        TransferPhase::Completed => {
                            match t.direction {
                                TransferDirection::Outbound => {
                                    stats.bytes_sent = stats.bytes_sent.saturating_add(t.total);
                                }
                                TransferDirection::Inbound => {
                                    stats.bytes_received =
                                        stats.bytes_received.saturating_add(t.total);
                                }
                            }
                            stats.completed_count = stats.completed_count.saturating_add(1);
                        }
                        TransferPhase::Failed => {
                            stats.failed_count = stats.failed_count.saturating_add(1);
                        }
                        _ => {}
                    }
                }
                let speed = if phase == TransferPhase::Completed || phase == TransferPhase::Failed {
                    let dur = now.saturating_sub(t.started_ms);
                    if dur > 0 && t.transferred > 0 {
                        (t.transferred * 1000) / dur
                    } else {
                        0
                    }
                } else {
                    t.speed_bps
                };
                if phase == TransferPhase::Completed || phase == TransferPhase::Failed {
                    t.speed_bps = 0;
                }
                t.phase = phase;
                t.error = error.clone();
                t.updated_ms = now;

                let is_outbound = t.direction == TransferDirection::Outbound;
                let peer_str = t.peer.to_string();
                let filename = t.filename.clone();
                let size = t.total;

                if t.phase == TransferPhase::Completed || t.phase == TransferPhase::Failed {
                    Self::prune_terminal_transfers_locked(&mut transfers);
                }

                if is_outbound {
                    Some((peer_str, filename, size, speed))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if terminal {
            self.shared
                .pending_out
                .lock()
                .expect("pending")
                .remove(transfer_id);
            self.shared
                .transfer_cancels
                .lock()
                .expect("cancels")
                .remove(transfer_id);
            self.shared
                .inbound_accept_seqs
                .lock()
                .expect("inbound_accept_seqs")
                .remove(transfer_id);
        }

        if let Some((peer_str, filename, size, speed)) = outbox_info {
            let outbox_status = match phase {
                TransferPhase::Completed => Some(OutboxStatus::Completed),
                TransferPhase::Failed => {
                    if error.as_deref() == Some("rejected by peer") {
                        Some(OutboxStatus::Rejected)
                    } else if error.as_deref() == Some("cancelled by user") {
                        Some(OutboxStatus::Cancelled)
                    } else {
                        Some(OutboxStatus::Failed)
                    }
                }
                _ => None,
            };
            if let Some(status) = outbox_status {
                let outbox_id = format!("out_{}", transfer_id);
                {
                    let mut outbox = self.shared.outbox_engine.lock().expect("outbox_engine");
                    outbox.update_status(
                        transfer_id,
                        status,
                        error.clone(),
                        Some(now),
                        Some(speed),
                    );
                }
                self.emit(UiEvent::outbox_updated(
                    outbox_id,
                    transfer_id,
                    peer_str,
                    filename,
                    size,
                    status.as_str(),
                    now,
                ));
            }
        }
    }

    pub fn active_transfers(&self) -> Vec<ActiveTransfer> {
        let transfers = self.shared.active_transfers.lock().expect("transfers");
        let mut list: Vec<ActiveTransfer> = transfers.values().cloned().collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.started_ms));
        list
    }

    pub fn transfer_by_id(&self, id: &str) -> Option<ActiveTransfer> {
        let transfers = self.shared.active_transfers.lock().expect("transfers");
        transfers.get(id).cloned()
    }

    pub fn transfers_report(&self) -> TransfersReport {
        let transfers = self.active_transfers();
        let stats = self.transfer_stats();
        let active_count = transfers
            .iter()
            .filter(|t| {
                t.phase == TransferPhase::Transferring || t.phase == TransferPhase::Verifying
            })
            .count();
        let terminal_count = transfers.len().saturating_sub(active_count);
        TransfersReport {
            ok: true,
            active_count,
            terminal_count,
            total_count: transfers.len(),
            transfers,
            stats,
        }
    }

    pub fn transfer_stats(&self) -> TransferStats {
        self.shared
            .transfer_stats
            .lock()
            .expect("transfer_stats")
            .clone()
    }

    pub fn clear_terminal_transfers(&self) -> usize {
        let mut transfers = self.shared.active_transfers.lock().expect("transfers");
        let to_remove: Vec<String> = transfers
            .iter()
            .filter(|(_, t)| {
                t.phase == TransferPhase::Completed || t.phase == TransferPhase::Failed
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in &to_remove {
            transfers.remove(id);
        }
        to_remove.len()
    }

    /// Cancel an active in-flight transfer (inbound or outbound).
    pub async fn cancel_transfer(&self, transfer_id: &str) -> Result<(), CoreError> {
        let (cancel_tx, peer_to_notify, is_outbound, filename, size) = {
            let mut cancels = self.shared.transfer_cancels.lock().expect("cancels");
            let mut pending = self.shared.pending_out.lock().expect("pending");
            let mut transfers = self.shared.active_transfers.lock().expect("transfers");

            let t = transfers
                .get_mut(transfer_id)
                .ok_or(CoreError::UnknownTransfer)?;
            if t.phase != TransferPhase::Transferring && t.phase != TransferPhase::Verifying {
                return Err(CoreError::File("transfer is not active".into()));
            }
            {
                let mut stats = self.shared.transfer_stats.lock().expect("transfer_stats");
                stats.failed_count = stats.failed_count.saturating_add(1);
            }
            t.phase = TransferPhase::Failed;
            t.error = Some("cancelled by user".into());
            t.speed_bps = 0;
            t.updated_ms = self.shared.clock.unix_ms();

            let is_outbound = t.direction == TransferDirection::Outbound;
            let filename = t.filename.clone();
            let size = t.total;
            let peer = t.peer.clone();
            pending.remove(transfer_id);
            Self::prune_terminal_transfers_locked(&mut transfers);
            (
                cancels.remove(transfer_id),
                peer,
                is_outbound,
                filename,
                size,
            )
        };

        if let Some(tx) = cancel_tx {
            let _ = tx.send(());
        }

        let now = self.shared.clock.unix_ms();
        if is_outbound {
            let outbox_id = format!("out_{}", transfer_id);
            {
                let mut outbox = self.shared.outbox_engine.lock().expect("outbox_engine");
                outbox.update_status(
                    transfer_id,
                    OutboxStatus::Cancelled,
                    Some("cancelled by user".into()),
                    Some(now),
                    Some(0),
                );
            }
            self.emit(UiEvent::outbox_updated(
                outbox_id,
                transfer_id,
                peer_to_notify.to_string(),
                filename,
                size,
                OutboxStatus::Cancelled.as_str(),
                now,
            ));
        }

        let reject_decision = tetherly_core::FileDecision {
            transfer_id: transfer_id.to_string(),
            resume_from: None,
            reverse_pull: false,
        };
        if let Ok(frame) = reject_decision.reject_frame() {
            let _ = self.send_to(&peer_to_notify, frame).await;
        }
        if !is_outbound {
            self.clear_resume(transfer_id);
            self.shared
                .inbound_accept_seqs
                .lock()
                .expect("inbound_accept_seqs")
                .remove(transfer_id);
            let part = super::dedupe::inbox_dir(&self.shared.cfg.data_dir)
                .join(format!(".{transfer_id}.part"));
            let _ = std::fs::remove_file(part);
        }

        info!(transfer = %transfer_id, "transfer cancelled by user");
        Ok(())
    }

    // =========================================================================
    // Roaming File Drag & Drop (Engine II - Deskflow+ Semantics)
    // =========================================================================

    pub fn drag_controller(&self) -> &Mutex<DragController> {
        &self.shared.drag_controller
    }

    pub fn drag_target(&self) -> &Mutex<DragTarget> {
        &self.shared.drag_target
    }

    pub fn initiate_drag(
        &self,
        target_peer: &str,
        file_paths: Vec<std::path::PathBuf>,
        norm_x: f32,
        norm_y: f32,
    ) -> Result<
        (
            tetherly_core::drag::DragControlMsg,
            Option<tetherly_core::drag::DragControlMsg>,
        ),
        CoreError,
    > {
        let now = self.shared.clock.unix_ms();
        let mut ctl = self.shared.drag_controller.lock().expect("drag_controller");
        ctl.initiate_cross_border_drag(target_peer, file_paths, norm_x, norm_y, now)
    }

    pub fn update_drag_move(
        &self,
        norm_x: f32,
        norm_y: f32,
    ) -> Option<tetherly_core::drag::DragControlMsg> {
        let mut ctl = self.shared.drag_controller.lock().expect("drag_controller");
        ctl.sync_remote_move(norm_x, norm_y)
    }

    pub fn cancel_drag(
        &self,
        reason: tetherly_core::drag::DragCancelReason,
    ) -> Option<tetherly_core::drag::DragControlMsg> {
        let mut ctl = self.shared.drag_controller.lock().expect("drag_controller");
        ctl.cancel(reason)
    }

    /// Peek at the transfer a drop would commit, without consuming the session.
    pub fn peek_drag_transfer(&self, drag_id: u64) -> Option<OutgoingTransferRequest> {
        let ctl = self.shared.drag_controller.lock().expect("drag_controller");
        ctl.peek_transfer(drag_id)
    }

    pub fn confirm_drop(
        &self,
        drag_id: u64,
        norm_x: f32,
        norm_y: f32,
    ) -> Option<OutgoingTransferRequest> {
        let mut ctl = self.shared.drag_controller.lock().expect("drag_controller");
        ctl.on_drop_confirm(drag_id, norm_x, norm_y)
    }

    /// Roll a committed-but-failed transfer back into an active session.
    pub fn abort_drag_transfer(&self, req: OutgoingTransferRequest) {
        let mut ctl = self.shared.drag_controller.lock().expect("drag_controller");
        ctl.abort_transfer(req);
    }

    pub fn now_ms(&self) -> u64 {
        self.shared.clock.unix_ms()
    }
}

/// Reserve a unique inbox target atomically. The reservation is a hard link
/// to the completed `.part`; unlike `exists()` followed by `rename()`, another
/// concurrent receiver cannot select the same destination between the check
/// and the install. The caller removes the source `.part` after this returns.
fn install_into_drag_placeholder(
    part: &std::path::Path,
    fixed: &std::path::Path,
) -> std::io::Result<()> {
    let mut last_err = None;
    for attempt in 0..6 {
        match std::fs::rename(part, fixed) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(meta) = std::fs::symlink_metadata(fixed) {
            if meta.is_file() && meta.len() == 0 {
                let mut src = std::fs::File::open(part)?;
                let mut dst = std::fs::OpenOptions::new()
                    .write(true)
                    .truncate(true)
                    .open(fixed)?;
                std::io::copy(&mut src, &mut dst)?;
                dst.sync_all()?;
                drop(dst);
                drop(src);
                let _ = std::fs::remove_file(part);
                return Ok(());
            }
        }
    }
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

pub(super) fn reserve_inbox_target(
    part: &std::path::Path,
    dir: &std::path::Path,
    name: &str,
) -> std::io::Result<std::path::PathBuf> {
    #[cfg(windows)]
    let normalized = tetherly_core::normalize_windows_file_name(name);
    #[cfg(windows)]
    let name = normalized.as_str();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    for n in 0u32.. {
        let candidate = if n == 0 {
            dir.join(name)
        } else {
            match ext {
                Some(ext) => dir.join(format!("{stem} ({n}).{ext}")),
                None => dir.join(format!("{stem} ({n})")),
            }
        };
        match std::fs::hard_link(part, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("u32 counter exhausted")
}

async fn flush_and_clamp_part_offset(
    mut part_file: tokio::fs::File,
    part: &std::path::Path,
    written: u64,
) -> u64 {
    use tokio::io::AsyncWriteExt;
    let _ = part_file.flush().await;
    drop(part_file);
    let actual_len = tokio::fs::metadata(part)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    let clamped = actual_len.min(written);
    let chunk = tetherly_core::FILE_CHUNK as u64;
    clamped - (clamped % chunk)
}

#[cfg(test)]
mod part_resume_flush_tests {
    use super::flush_and_clamp_part_offset;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn flush_and_clamp_truncates_offset_to_on_disk_chunk_boundary() {
        let dir = std::env::temp_dir().join(format!(
            "tetherly-part-clamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join(".tr_test.part");
        let chunk = tetherly_core::FILE_CHUNK;

        let mut f = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .await
            .unwrap();
        // Write 1 full chunk + 123 partial bytes, while simulating `written` ahead at 2 chunks.
        f.write_all(&vec![0x5Au8; chunk + 123]).await.unwrap();
        let clamped = flush_and_clamp_part_offset(f, &part, (chunk * 2) as u64).await;
        assert_eq!(clamped, chunk as u64);

        // When on-disk file is larger than reported `written`, `written` caps the offset.
        let mut f2 = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .await
            .unwrap();
        f2.write_all(&vec![0x3Cu8; chunk * 2 + 50]).await.unwrap();
        let clamped2 = flush_and_clamp_part_offset(f2, &part, chunk as u64).await;
        assert_eq!(clamped2, chunk as u64);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod inbox_name_tests {
    use super::reserve_inbox_target;

    /// Two completed partials racing for one name must get distinct targets;
    /// the reservation itself, rather than a preceding exists-check, decides.
    #[test]
    fn received_file_never_overwrites_an_existing_one() {
        let dir = std::env::temp_dir().join(format!("tetherly-uniq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let part_a = dir.join(".a.part");
        let part_b = dir.join(".b.part");
        std::fs::write(&part_a, b"1").unwrap();
        std::fs::write(&part_b, b"2").unwrap();
        let first = reserve_inbox_target(&part_a, &dir, "a.txt").unwrap();
        let second = reserve_inbox_target(&part_b, &dir, "a.txt").unwrap();
        assert_eq!(first, dir.join("a.txt"));
        assert_eq!(second, dir.join("a (1).txt"));
        assert_eq!(std::fs::read(&first).unwrap(), b"1");
        assert_eq!(std::fs::read(&second).unwrap(), b"2");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod send_path_policy_tests {
    use super::validate_send_source_path;
    use crate::store::send_staging_dir;
    use std::path::Path;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tetherly-send-policy-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn accepts_only_regular_files_inside_send_staging() {
        let data = temp_dir("inside");
        let staging = send_staging_dir(&data);
        std::fs::create_dir_all(&staging).unwrap();
        let inside = staging.join("payload.txt");
        std::fs::write(&inside, b"payload").unwrap();
        let outside = data.join("outside.txt");
        std::fs::write(&outside, b"secret").unwrap();

        assert_eq!(
            validate_send_source_path(&data, &inside).unwrap(),
            inside.canonicalize().unwrap()
        );
        assert!(validate_send_source_path(&data, &outside).is_err());
        assert!(validate_send_source_path(&data, Path::new("../outside.txt")).is_err());

        let (staged, staged_name) = super::stage_cli_send_path(&data, &outside).unwrap();
        assert_eq!(staged_name.as_deref(), Some("outside.txt"));
        assert!(validate_send_source_path(&data, &staged).is_ok());

        let (passthrough, pass_name) = super::stage_cli_send_path(&data, &inside).unwrap();
        assert_eq!(passthrough, inside);
        assert_eq!(pass_name, None);
        assert!(super::stage_cli_send_path(&data, Path::new("../outside.txt")).is_err());

        let _ = std::fs::remove_dir_all(data);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_from_send_staging() {
        let data = temp_dir("symlink");
        let staging = send_staging_dir(&data);
        std::fs::create_dir_all(&staging).unwrap();
        let outside = data.join("secret.txt");
        std::fs::write(&outside, b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, staging.join("link.txt")).unwrap();

        assert!(validate_send_source_path(&data, &staging.join("link.txt")).is_err());
        let _ = std::fs::remove_dir_all(data);
    }

    #[tokio::test]
    async fn idle_file_handler_does_not_wait_forever_for_header() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("header-timeout-red");
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer) = listener.accept().await.unwrap();
        use tokio::io::AsyncWriteExt;
        client.write_all(b"TFL").await.unwrap();

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            node.accept_file(server, peer),
        )
        .await
        .expect("file handler must have a bounded header wait");
        assert!(matches!(result, Err(tetherly_net::NetError::Timeout)));
        drop(client);
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// High-level evidence for the inbound stalled-transfer path (remediation
/// residual): a peer that stops mid-transfer must drive the real failure
/// handling — Failed phase with an error, transfer_cancels cleanup, and the
/// `.part`/resume sidecar kept for a later resume — within the chunk idle
/// window, not hang forever.
#[cfg(test)]
mod inbound_stall_tests {
    use super::*;
    use tetherly_core::frame::InnerFrame;
    use tetherly_crypto::{aead_seal, counter_nonce};
    use tetherly_net::codec::write_len_prefixed;
    use tetherly_net::filechan::{token_for, FILE_MAGIC_V2};

    /// One full chunk plus a tail: after chunk 1 the receiver must wait for a
    /// second chunk that never arrives.
    const STALL_TOTAL: usize = tetherly_core::FILE_CHUNK + 10;

    fn stalled_chunk() -> Vec<u8> {
        (0..tetherly_core::FILE_CHUNK)
            .map(|i| (i % 251) as u8)
            .collect()
    }

    #[tokio::test]
    async fn stalled_inbound_transfer_fails_and_keeps_resume_state() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("inbound-stall");
        let peer = DeviceId::from_id_pk(&[77u8; 32]);
        let transfer_id = "tr_stall_1".to_string();
        let total = STALL_TOTAL as u64;
        let handshake: [u8; 32] = [7u8; 32];

        // Live peer registration gives `file_token_for` its handshake hash; the
        // session channel itself stays unused (the peer stalls on the data
        // channel, not the control channel).
        let (tx, _rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        let live = LivePeer {
            device_id: peer.clone(),
            name: "stall-peer".into(),
            platform: "test".into(),
            addr: "127.0.0.1:1".parse().unwrap(),
            handshake_hash: handshake,
            file_port: None,
            input_port: None,
            screen_port: None,
            caps: Vec::new(),
            path: tetherly_core::PathKind::Lan,
            rtt_ms: None,
            last_seen_ms: 0,
        };
        node.register_session(live, tx).await;

        // An accepted offer whose size matches the wire header the peer sends.
        let now = node.shared.clock.unix_ms();
        {
            let mut hubs = node.shared.hubs.lock().expect("hubs");
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    FileOffer {
                        transfer_id: transfer_id.clone(),
                        files: vec![tetherly_core::FileMeta {
                            name: "stall.bin".into(),
                            size: total,
                            sha256: "a".repeat(64),
                            bundle: None,
                            sha256_trailer: false,
                        }],
                    },
                    now,
                    None,
                )
                .unwrap();
            hubs.files.accept(&transfer_id, now).unwrap();
        }

        // Real TCP peer: write the TFL2 header plus exactly one full encrypted
        // chunk, flush, then stall with the connection held open.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer_addr) = listener.accept().await.unwrap();

        let token = token_for(&handshake, &transfer_id);
        let chunk = stalled_chunk();
        let nonce = counter_nonce(1);
        let mut aad = transfer_id.as_bytes().to_vec();
        aad.extend_from_slice(&0u64.to_le_bytes());
        let ct = aead_seal(&token, &nonce, &aad, &chunk).unwrap();
        use tokio::io::AsyncWriteExt;
        client.write_all(&FILE_MAGIC_V2).await.unwrap();
        write_len_prefixed(&mut client, transfer_id.as_bytes())
            .await
            .unwrap();
        write_len_prefixed(&mut client, &total.to_be_bytes())
            .await
            .unwrap();
        write_len_prefixed(&mut client, &0u64.to_be_bytes())
            .await
            .unwrap();
        write_len_prefixed(&mut client, &ct).await.unwrap();
        client.flush().await.unwrap();

        // Test-only: bound the read window per node via `shared.test_chunk_idle_ms`.
        node.shared.test_chunk_idle_ms.store(500, Ordering::Relaxed);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            node.accept_file(server, peer_addr),
        )
        .await
        .expect("stalled transfer must fail within the chunk idle window");
        node.shared
            .test_chunk_idle_ms
            .store(TEST_CHUNK_IDLE_INERT_MS, Ordering::Relaxed);

        // (1) The receive loop surfaced the chunk idle timeout.
        let err = result.unwrap_err();
        assert!(matches!(err, tetherly_net::NetError::Timeout), "{err:?}");

        // (2) The terminal transition cleared the cancel slot for this id.
        assert!(
            !node
                .shared
                .transfer_cancels
                .lock()
                .expect("cancels")
                .contains_key(&transfer_id),
            "cancelled transfer slot must be cleaned on the timeout path"
        );

        // (3) The active transfer is Failed and carries the error.
        let transfer = node
            .transfer_by_id(&transfer_id)
            .expect("failed transfer must be retained for reporting");
        assert_eq!(transfer.phase, TransferPhase::Failed);
        assert_eq!(transfer.direction, TransferDirection::Inbound);
        assert!(
            transfer.error.is_some(),
            "failed transfer must carry an error"
        );
        assert_eq!(node.transfer_stats().failed_count, 1);

        // (4) The chunk-aligned partial and the resume sidecar are kept for a
        // later offer to resume from.
        let part = dir.join("inbox").join(format!(".{transfer_id}.part"));
        let part_bytes = std::fs::read(&part).expect(".part must be kept for resume");
        assert_eq!(part_bytes.len(), tetherly_core::FILE_CHUNK);
        assert_eq!(part_bytes, chunk, "received chunk must be durable in .part");
        let sidecar = dir
            .join("inbox")
            .join(format!(".{transfer_id}.resume.json"));
        let side = serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(&sidecar).expect("resume sidecar must be written alongside the partial"),
        )
        .unwrap();
        assert_eq!(side["offset"], tetherly_core::FILE_CHUNK as u64);
        assert_eq!(side["total"], total);

        drop(client);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// v0.4.1: a folder streamed as it is generated, with its digest as a
/// trailer — the real sender (`send_dir_stream`) against the real receiver
/// (`accept_file`) over loopback TCP.
#[cfg(test)]
mod stream_folder_tests {
    use super::*;
    use crate::runtime::bundle::{pack_dir, scan_dir, DirScan};
    use std::sync::Arc;
    use tetherly_core::InnerFrame;

    struct Rig {
        rx: Node,
        tx: Node,
        dirs: Vec<std::path::PathBuf>,
        peer: DeviceId,
        handshake: [u8; 32],
    }

    async fn rig(tag: &str) -> Rig {
        let (rx, rx_dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node(&format!("{tag}-rx"));
        let (tx, tx_dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node(&format!("{tag}-tx"));
        let peer = DeviceId::from_id_pk(&[61u8; 32]);
        let handshake = [6u8; 32];
        let (chan, _rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        std::mem::forget(_rx);
        rx.register_session(
            LivePeer {
                device_id: peer.clone(),
                name: "stream-peer".into(),
                platform: "test".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: handshake,
                file_port: None,
                input_port: None,
                screen_port: None,
                caps: vec![tetherly_core::FILE_STREAM_CAP.to_string()],
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
            chan,
        )
        .await;
        Rig {
            rx,
            tx,
            dirs: vec![rx_dir, tx_dir],
            peer,
            handshake,
        }
    }

    fn make_folder(root: &std::path::Path) -> std::path::PathBuf {
        let src = root.join("src").join("proj");
        std::fs::create_dir_all(src.join("deep/er")).unwrap();
        std::fs::create_dir_all(src.join("empty")).unwrap();
        let big: Vec<u8> = (0..(3 * tetherly_core::FILE_CHUNK + 777))
            .map(|i| (i % 253) as u8)
            .collect();
        std::fs::write(src.join("deep/er/big.bin"), &big).unwrap();
        std::fs::write(src.join("note.txt"), b"streamed").unwrap();
        src
    }

    /// Register and accept the streamed offer on the receiver.
    fn offer(r: &Rig, scan: &DirScan, resume: Option<u64>) -> String {
        let tid = format!("tr_{}", &scan.fingerprint[..16]);
        let now = r.rx.shared.clock.unix_ms();
        let mut hubs = r.rx.shared.hubs.lock().unwrap();
        hubs.files
            .offer_resumable(
                r.peer.clone(),
                FileOffer {
                    transfer_id: tid.clone(),
                    files: vec![tetherly_core::FileMeta {
                        name: "proj.tar".into(),
                        size: scan.total,
                        sha256: tetherly_core::SHA256_TRAILER_PLACEHOLDER.into(),
                        bundle: Some(tetherly_core::BUNDLE_DIR_TAR.into()),
                        sha256_trailer: true,
                    }],
                },
                now,
                resume,
            )
            .unwrap();
        hubs.files.accept(&tid, now).unwrap();
        tid
    }

    /// Run sender and receiver against each other.
    async fn run(
        r: &Rig,
        tid: &str,
        scan: Arc<DirScan>,
        start: u64,
    ) -> (
        Result<(), tetherly_net::NetError>,
        Result<(), tetherly_net::NetError>,
    ) {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let token = tetherly_crypto::file_token(&r.handshake, tid.as_bytes());
        let send =
            r.tx.send_dir_stream(addr, addr.port(), &token, tid, scan, start);
        let recv = async {
            let (server, peer_addr) = listener.accept().await.unwrap();
            r.rx.accept_file(server, peer_addr).await
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            tokio::join!(send, recv)
        })
        .await
        .expect("streamed transfer must finish")
    }

    fn assert_unpacked(inbox: &std::path::Path, src: &std::path::Path) {
        assert_eq!(
            std::fs::read(inbox.join("proj/deep/er/big.bin")).unwrap(),
            std::fs::read(src.join("deep/er/big.bin")).unwrap()
        );
        assert_eq!(
            std::fs::read(inbox.join("proj/note.txt")).unwrap(),
            b"streamed"
        );
        assert!(inbox.join("proj/empty").is_dir());
        let leftovers: Vec<_> = std::fs::read_dir(inbox)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".part") || n.ends_with(".unpack") || n.ends_with(".tar"))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn streamed_folder_arrives_verified_by_its_trailer() {
        let r = rig("stream-full").await;
        let src = make_folder(&r.dirs[1]);
        let scan = Arc::new(scan_dir(&src).unwrap());
        let tid = offer(&r, &scan, None);
        let (sent, got) = run(&r, &tid, scan, 0).await;
        sent.unwrap();
        got.unwrap();
        assert_unpacked(&r.rx.shared.cfg.data_dir.join("inbox"), &src);
        for d in &r.dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A resumed stream regenerates the tar, skips the prefix the receiver
    /// holds, and the trailer still covers the whole tar.
    #[tokio::test(flavor = "multi_thread")]
    async fn streamed_folder_resumes_from_a_kept_prefix() {
        let r = rig("stream-resume").await;
        let src = make_folder(&r.dirs[1]);
        let scan = Arc::new(scan_dir(&src).unwrap());
        let tid = offer(&r, &scan, Some(2 * tetherly_core::FILE_CHUNK as u64));
        let start =
            r.rx.shared
                .hubs
                .lock()
                .unwrap()
                .files
                .get(&tid)
                .and_then(|t| t.resume_from)
                .unwrap_or(0);
        assert_eq!(start, 2 * tetherly_core::FILE_CHUNK as u64);
        assert_eq!(
            scan_dir(&src).unwrap().fingerprint,
            scan.fingerprint,
            "unchanged folder scan must be deterministic"
        );
        let tar = r.dirs[1].join("full.tar");
        pack_dir(&src, &tar).unwrap();
        let bytes = std::fs::read(&tar).unwrap();
        let inbox = r.rx.shared.cfg.data_dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join(format!(".{tid}.part")), &bytes[..start as usize]).unwrap();

        let (sent, got) = run(&r, &tid, scan, start).await;
        sent.unwrap();
        got.unwrap();
        assert_unpacked(&inbox, &src);
        for d in &r.dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A kept prefix that does not match the regenerated tar fails the
    /// trailer check instead of installing a corrupt folder.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_corrupt_prefix_fails_the_trailer_check() {
        let r = rig("stream-corrupt").await;
        let src = make_folder(&r.dirs[1]);
        let scan = Arc::new(scan_dir(&src).unwrap());
        let start = tetherly_core::FILE_CHUNK as u64;
        let tid = offer(&r, &scan, Some(start));
        let inbox = r.rx.shared.cfg.data_dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(
            inbox.join(format!(".{tid}.part")),
            vec![0xAAu8; start as usize],
        )
        .unwrap();

        let (sent, got) = run(&r, &tid, scan, start).await;
        sent.unwrap();
        assert!(got.is_err(), "corrupt prefix must not verify");
        assert!(!inbox.join("proj").exists());
        let t = r.rx.transfer_by_id(&tid).unwrap();
        assert_eq!(t.phase, TransferPhase::Failed);
        assert_eq!(t.error.as_deref(), Some("sha256 mismatch"));
        for d in &r.dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A folder edited after the scan aborts the stream without a trailer;
    /// the receiver never installs it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_folder_changed_after_the_scan_is_never_installed() {
        let r = rig("stream-changed").await;
        let src = make_folder(&r.dirs[1]);
        let scan = Arc::new(scan_dir(&src).unwrap());
        let tid = offer(&r, &scan, None);
        std::fs::write(src.join("note.txt"), b"edited!!").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(src.join("note.txt"))
            .unwrap()
            .set_modified(later)
            .unwrap();

        let (sent, got) = run(&r, &tid, scan, 0).await;
        match sent {
            Err(tetherly_net::NetError::File(m)) => assert!(m.contains("修改"), "{m}"),
            other => panic!("sender must report the change, got {other:?}"),
        }
        assert!(got.is_err());
        assert!(!r.rx.shared.cfg.data_dir.join("inbox/proj").exists());
        for d in &r.dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// A directory whose metadata drifts between the kept prefix's scan and
    /// the resumed stream aborts on the sender instead of succeeding on send
    /// and failing receiver SHA-256 verification.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dir_changed_after_the_scan_is_never_installed() {
        let r = rig("stream-dir-changed").await;
        let src = make_folder(&r.dirs[1]);
        let scan = Arc::new(scan_dir(&src).unwrap());
        let start = 2 * tetherly_core::FILE_CHUNK as u64;
        let tid = offer(&r, &scan, Some(start));
        let tar = r.dirs[1].join("full.tar");
        pack_dir(&src, &tar).unwrap();
        let bytes = std::fs::read(&tar).unwrap();
        let inbox = r.rx.shared.cfg.data_dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join(format!(".{tid}.part")), &bytes[..start as usize]).unwrap();

        std::fs::write(src.join("deep/er/added.txt"), b"new file").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        crate::runtime::bundle::set_dir_modified(&src.join("deep/er"), later);

        let (sent, got) = run(&r, &tid, scan, start).await;
        match sent {
            Err(tetherly_net::NetError::File(m)) => assert!(m.contains("修改"), "{m}"),
            other => panic!("sender must report the dir change, got {other:?}"),
        }
        assert!(got.is_err());
        assert!(!inbox.join("proj").exists());
        for d in &r.dirs {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

#[cfg(test)]
mod dedupe_tests {
    use super::*;
    use tetherly_core::frame::{FileDecision, TYPE_FILE_ACCEPT};
    use tetherly_core::InnerFrame;

    fn live(peer: &DeviceId) -> LivePeer {
        LivePeer {
            device_id: peer.clone(),
            name: "dedupe-peer".into(),
            platform: "test".into(),
            addr: "127.0.0.1:1".parse().unwrap(),
            handshake_hash: [9u8; 32],
            file_port: None,
            input_port: None,
            screen_port: None,
            caps: Vec::new(),
            path: tetherly_core::PathKind::Lan,
            rtt_ms: None,
            last_seen_ms: 0,
        }
    }

    fn sha(bytes: &[u8]) -> String {
        let mut h = IncrementalSha256::new();
        h.update(bytes);
        h.finalize_hex()
    }

    /// An offer whose content is already in the inbox completes without a
    /// data channel: the accept resumes at `total`, and an older sender's
    /// header-only connect is absorbed quietly.
    #[tokio::test]
    async fn offer_of_local_content_completes_without_transfer() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("dedupe-recv");
        let peer = DeviceId::from_id_pk(&[91u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        node.register_session(live(&peer), tx).await;

        let body = b"same bytes as last time".to_vec();
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let existing = inbox.join("report.pdf");
        std::fs::write(&existing, &body).unwrap();

        let tid = "tr_dedupe_1".to_string();
        let total = body.len() as u64;
        {
            let mut hubs = node.shared.hubs.lock().expect("hubs");
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    FileOffer {
                        transfer_id: tid.clone(),
                        files: vec![tetherly_core::FileMeta {
                            name: "report.pdf".into(),
                            size: total,
                            sha256: sha(&body),
                            bundle: None,
                            sha256_trailer: false,
                        }],
                    },
                    node.shared.clock.unix_ms(),
                    None,
                )
                .unwrap();
        }
        let report = node.user_accept_file_reported(&tid).await.unwrap();
        assert_eq!(report.action, "deduplicated");
        assert_eq!(report.filename, "report.pdf");

        let frame = rx.recv().await.expect("accept frame");
        assert_eq!(frame.ty, TYPE_FILE_ACCEPT);
        let d = FileDecision::from_payload(&frame.payload).unwrap();
        assert_eq!(d.resume_from, Some(total));

        let t = node.transfer_by_id(&tid).unwrap();
        assert_eq!(t.phase, TransferPhase::Completed);
        assert_eq!(t.transferred, total);
        // No second copy in the inbox.
        let visible: Vec<_> = std::fs::read_dir(&inbox)
            .unwrap()
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert_eq!(visible.len(), 1);

        // An older sender still connects and writes the header at `total`.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer_addr) = listener.accept().await.unwrap();
        // Written by hand: `send_chunks_from` debug-asserts a chunk-aligned
        // start, which release builds of older senders do not check.
        use tokio::io::AsyncWriteExt;
        client
            .write_all(&tetherly_net::filechan::FILE_MAGIC_V2)
            .await
            .unwrap();
        for part in [tid.as_bytes(), &total.to_be_bytes(), &total.to_be_bytes()] {
            tetherly_net::codec::write_len_prefixed(&mut client, part)
                .await
                .unwrap();
        }
        client.flush().await.unwrap();
        node.accept_file(server, peer_addr)
            .await
            .expect("header-only channel of a deduplicated transfer is accepted");

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Different content (same name and size) is received normally.
    #[tokio::test]
    async fn offer_of_unknown_content_is_accepted_normally() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("dedupe-miss");
        let peer = DeviceId::from_id_pk(&[92u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        node.register_session(live(&peer), tx).await;
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("a.txt"), b"aaaa").unwrap();
        let tid = "tr_dedupe_2".to_string();
        {
            let mut hubs = node.shared.hubs.lock().expect("hubs");
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    FileOffer {
                        transfer_id: tid.clone(),
                        files: vec![tetherly_core::FileMeta {
                            name: "a.txt".into(),
                            size: 4,
                            sha256: sha(b"bbbb"),
                            bundle: None,
                            sha256_trailer: false,
                        }],
                    },
                    node.shared.clock.unix_ms(),
                    None,
                )
                .unwrap();
        }
        let report = node.user_accept_file_reported(&tid).await.unwrap();
        assert_eq!(report.action, "accepted");
        let d = FileDecision::from_payload(&rx.recv().await.unwrap().payload).unwrap();
        assert_eq!(d.resume_from, None);
        assert!(!node.is_deduplicated(&tid));
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Sender side: an accept resuming at the full size completes the
    /// outbound transfer without opening a data channel.
    #[tokio::test]
    async fn sender_completes_when_peer_already_has_the_file() {
        let (node, dir) = crate::runtime::clipboard_policy_tests::temp_test_node("dedupe-send");
        let peer = DeviceId::from_id_pk(&[93u8; 32]);
        let tid = "tr_dedupe_3".to_string();
        let now = node.shared.clock.unix_ms();
        node.shared.pending_out.lock().unwrap().insert(
            tid.clone(),
            OutboundFile {
                peer: peer.clone(),
                name: "x.bin".into(),
                source: OutboundSource::Bytes(vec![1, 2, 3]),
                size: 3,
                created_mono_ms: node.shared.clock.monotonic_ms(),
            },
        );
        node.shared.active_transfers.lock().unwrap().insert(
            tid.clone(),
            ActiveTransfer {
                transfer_id: tid.clone(),
                peer: peer.clone(),
                direction: TransferDirection::Outbound,
                filename: "x.bin".into(),
                total: 3,
                transferred: 0,
                speed_bps: 0,
                phase: TransferPhase::Transferring,
                error: None,
                started_ms: now,
                updated_ms: now,
                resume_offset: None,
                is_resumed: false,
                last_progress_emit_ms: 0,
            },
        );
        node.on_peer_accepted_file(&FileDecision {
            transfer_id: tid.clone(),
            resume_from: Some(3),
            reverse_pull: false,
        })
        .await;
        let t = node.transfer_by_id(&tid).unwrap();
        assert_eq!(t.phase, TransferPhase::Completed);
        assert_eq!(t.transferred, 3);
        assert!(node.shared.pending_out.lock().unwrap().get(&tid).is_none());
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_out_expires_entries_after_ttl() {
        let (node, dir, clock) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
            "pending-out-ttl",
            10_000,
            |_| {},
        );
        let peer = DeviceId::from_id_pk(&[94u8; 32]);
        node.insert_pending_out(
            "tr_old".into(),
            OutboundFile {
                peer: peer.clone(),
                name: "old.bin".into(),
                source: OutboundSource::Bytes(vec![1; 16]),
                size: 16,
                created_mono_ms: 0,
            },
        )
        .unwrap();
        node.shared.active_transfers.lock().unwrap().insert(
            "tr_old".into(),
            ActiveTransfer {
                transfer_id: "tr_old".into(),
                peer: peer.clone(),
                direction: TransferDirection::Outbound,
                filename: "old.bin".into(),
                total: 16,
                transferred: 0,
                speed_bps: 0,
                phase: TransferPhase::Transferring,
                error: None,
                started_ms: 10_000,
                updated_ms: 10_000,
                resume_offset: None,
                is_resumed: false,
                last_progress_emit_ms: 0,
            },
        );

        // Before TTL expires, entry remains pending.
        clock.advance_mono_ms(PENDING_OUT_TTL_MS - 1);
        assert_eq!(node.sweep_pending_out(), 0);
        assert!(node
            .shared
            .pending_out
            .lock()
            .unwrap()
            .contains_key("tr_old"));

        // Advancing past TTL sweeps the stale offer and fails its transfer.
        clock.advance_mono_ms(1);
        assert_eq!(node.sweep_pending_out(), 1);
        assert!(!node
            .shared
            .pending_out
            .lock()
            .unwrap()
            .contains_key("tr_old"));
        assert_eq!(
            node.transfer_by_id("tr_old").unwrap().phase,
            TransferPhase::Failed
        );

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pending_out_enforces_entry_and_byte_caps() {
        let (node, dir, clock) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
            "pending-out-cap",
            1_000,
            |_| {},
        );
        let peer = DeviceId::from_id_pk(&[95u8; 32]);

        // Entry cap = 3, Byte cap = 100 bytes.
        for i in 0..4u64 {
            clock.advance_mono_ms(10);
            node.insert_pending_out_with_limits(
                format!("tr_cap_{i}"),
                OutboundFile {
                    peer: peer.clone(),
                    name: format!("f{i}.bin"),
                    source: OutboundSource::Bytes(vec![0u8; 10]),
                    size: 10,
                    created_mono_ms: 0,
                },
                3,
                100,
            )
            .unwrap();
        }
        {
            let pending = node.shared.pending_out.lock().unwrap();
            assert_eq!(pending.len(), 3);
            assert!(!pending.contains_key("tr_cap_0"), "oldest entry must evict");
            assert!(pending.contains_key("tr_cap_1"));
            assert!(pending.contains_key("tr_cap_2"));
            assert!(pending.contains_key("tr_cap_3"));
        }

        // Inserting a 95-byte buffer evicts older buffered offers to stay <= 100 bytes.
        clock.advance_mono_ms(10);
        node.insert_pending_out_with_limits(
            "tr_big".into(),
            OutboundFile {
                peer: peer.clone(),
                name: "big.bin".into(),
                source: OutboundSource::Bytes(vec![0u8; 95]),
                size: 95,
                created_mono_ms: 0,
            },
            10,
            100,
        )
        .unwrap();
        {
            let pending = node.shared.pending_out.lock().unwrap();
            let total_mem: u64 = pending.values().map(outbound_mem_bytes).sum();
            assert!(
                total_mem <= 100,
                "total buffered bytes exceeded cap: {total_mem}"
            );
            assert!(pending.contains_key("tr_big"));
        }

        // Single buffer exceeding max_bytes is rejected.
        let err = node
            .insert_pending_out_with_limits(
                "tr_too_big".into(),
                OutboundFile {
                    peer,
                    name: "huge.bin".into(),
                    source: OutboundSource::Bytes(vec![0u8; 101]),
                    size: 101,
                    created_mono_ms: 0,
                },
                10,
                100,
            )
            .unwrap_err();
        assert!(matches!(err, CoreError::FileTooLarge(100)));

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod file_hash_job_tests {
    use super::run_blocking_file_hash_with_semaphore;
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    #[tokio::test]
    async fn hash_permit_lives_until_blocking_job_finishes_after_cancellation() {
        let semaphore = Arc::new(Semaphore::new(1));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(run_blocking_file_hash_with_semaphore(
            semaphore.clone(),
            move || {
                started_tx.send(()).unwrap();
                release_rx
                    .blocking_recv()
                    .map_err(|_| std::io::Error::other("release sender dropped"))?;
                Ok(())
            },
        ));

        tokio::time::timeout(std::time::Duration::from_secs(1), started_rx)
            .await
            .expect("file hash job should start")
            .unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let available_permits = semaphore.available_permits();
        release_tx.send(()).unwrap();
        let permit =
            tokio::time::timeout(std::time::Duration::from_secs(1), semaphore.acquire_owned())
                .await
                .expect("permit should return after the file hash job finishes")
                .unwrap();
        drop(permit);

        assert_eq!(available_permits, 0);
    }
}

#[cfg(test)]
mod file_hardening_tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use tetherly_core::frame::InnerFrame;
    use tetherly_crypto::{aead_seal, counter_nonce};
    use tetherly_net::codec::write_len_prefixed;
    use tetherly_net::filechan::{CHUNK, FILE_MAGIC_V2};
    use tokio::io::AsyncWriteExt;

    async fn setup_resumed_or_fresh_inbound(
        tag: &str,
        transfer_id: &str,
        name: &str,
        payload: &[u8],
        resume_from: Option<u64>,
    ) -> (Node, std::path::PathBuf, DeviceId, [u8; 32]) {
        let (node, dir, _) =
            crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(tag, 50_000, |_| {});
        let peer = DeviceId::from_id_pk(&[77u8; 32]);
        let handshake = [9u8; 32];
        let (tx, _rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        node.register_session(
            crate::runtime::LivePeer {
                device_id: peer.clone(),
                name: "sender".into(),
                platform: "windows".into(),
                addr: "127.0.0.1:1".parse().unwrap(),
                handshake_hash: handshake,
                file_port: None,
                input_port: None,
                screen_port: None,
                caps: Vec::new(),
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
            tx,
        )
        .await;
        let now = node.shared.clock.unix_ms();
        let sha256 = tetherly_core::hex_sha256(payload);
        {
            let mut hubs = node.shared.hubs.lock().expect("hubs");
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    FileOffer {
                        transfer_id: transfer_id.to_string(),
                        files: vec![tetherly_core::FileMeta {
                            name: name.to_string(),
                            size: payload.len() as u64,
                            sha256,
                            bundle: None,
                            sha256_trailer: false,
                        }],
                    },
                    now,
                    resume_from,
                )
                .unwrap();
            hubs.files.accept(transfer_id, now).unwrap();
        }
        let token = tetherly_crypto::file_token(&handshake, transfer_id.as_bytes());
        (node, dir, peer, token)
    }

    fn seal_chunk(token: &[u8; 32], transfer_id: &str, chan_offset: u64, plain: &[u8]) -> Vec<u8> {
        let counter = chan_offset / CHUNK as u64 + 1;
        let nonce = counter_nonce(counter);
        let mut aad = transfer_id.as_bytes().to_vec();
        aad.extend_from_slice(&chan_offset.to_le_bytes());
        aead_seal(token, &nonce, &aad, plain).unwrap()
    }

    async fn write_tfl2_header(
        s: &mut tokio::net::TcpStream,
        transfer_id: &str,
        total: u64,
        start: u64,
    ) {
        s.write_all(&FILE_MAGIC_V2).await.unwrap();
        write_len_prefixed(s, transfer_id.as_bytes()).await.unwrap();
        write_len_prefixed(s, &total.to_be_bytes()).await.unwrap();
        write_len_prefixed(s, &start.to_be_bytes()).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn probe_before_auth_does_not_poison_or_truncate_resumed_transfer() {
        let tid = "tr_probe_resume";
        let mut payload = vec![0x41u8; CHUNK];
        payload.extend_from_slice(&vec![0x5Au8; 512]);
        let start = CHUNK as u64;
        let (node, dir, _peer, token) = setup_resumed_or_fresh_inbound(
            "probe-no-poison",
            tid,
            "resumed.bin",
            &payload,
            Some(start),
        )
        .await;

        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let part = inbox.join(format!(".{tid}.part"));
        std::fs::write(&part, &payload[..CHUNK]).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // 1. Unauthenticated bogus AEAD probe must fail before hashing/opening `.part` or poisoning state.
        let mut bogus_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (srv_bogus, peer_bogus) = listener.accept().await.unwrap();
        write_tfl2_header(&mut bogus_client, tid, payload.len() as u64, start).await;
        write_len_prefixed(&mut bogus_client, b"forged-ciphertext")
            .await
            .unwrap();
        bogus_client.flush().await.unwrap();
        let bogus_err = node.accept_file(srv_bogus, peer_bogus).await.unwrap_err();
        assert!(matches!(bogus_err, tetherly_net::NetError::Crypto(_)));
        assert_eq!(std::fs::read(&part).unwrap(), &payload[..CHUNK]);
        assert!(node.transfer_by_id(tid).is_none());
        assert!(!node.shared.in_flight_inbound.lock().unwrap().contains(tid));

        // 2. Stalled header-only probe before chunk-0 AEAD must NOT mark active_transfers Failed.
        node.shared.test_chunk_idle_ms.store(150, Ordering::Relaxed);
        let mut stalled_c = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (srv_stalled, peer_stalled) = listener.accept().await.unwrap();
        write_tfl2_header(&mut stalled_c, tid, payload.len() as u64, start).await;
        stalled_c.flush().await.unwrap();
        let stall_err = node
            .accept_file(srv_stalled, peer_stalled)
            .await
            .unwrap_err();
        assert!(
            matches!(stall_err, tetherly_net::NetError::Timeout),
            "{stall_err:?}"
        );
        assert_eq!(std::fs::read(&part).unwrap(), &payload[..CHUNK]);
        assert!(node.transfer_by_id(tid).is_none());
        node.shared
            .test_chunk_idle_ms
            .store(TEST_CHUNK_IDLE_INERT_MS, Ordering::Relaxed);

        // 3. Real transfer completes seamlessly from the preserved `.part` prefix.
        let mut real_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (srv_real, peer_real) = listener.accept().await.unwrap();
        write_tfl2_header(&mut real_client, tid, payload.len() as u64, start).await;
        let ct1 = seal_chunk(&token, tid, start, &payload[CHUNK..]);
        write_len_prefixed(&mut real_client, &ct1).await.unwrap();
        real_client.flush().await.unwrap();
        node.accept_file(srv_real, peer_real).await.unwrap();

        assert_eq!(std::fs::read(inbox.join("resumed.bin")).unwrap(), payload);
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Completed
        );
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn duplicate_stream_mid_transfer_does_not_abort_active_transfer() {
        let tid = "tr_dup_mid";
        let mut payload = vec![0x33u8; CHUNK];
        payload.extend_from_slice(&vec![0x77u8; 300]);
        let (node, dir, _peer, token) =
            setup_resumed_or_fresh_inbound(tid, tid, "dup.bin", &payload, None).await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        // Connection A sends authenticated chunk 0 and holds before sending chunk 1.
        let mut client_a = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (srv_a, peer_a) = listener.accept().await.unwrap();
        write_tfl2_header(&mut client_a, tid, payload.len() as u64, 0).await;
        let ct0 = seal_chunk(&token, tid, 0, &payload[..CHUNK]);
        write_len_prefixed(&mut client_a, &ct0).await.unwrap();
        client_a.flush().await.unwrap();

        let node_a = node.clone_handle();
        let task_a = tokio::spawn(async move { node_a.accept_file(srv_a, peer_a).await });

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let ready = node.shared.in_flight_inbound.lock().unwrap().contains(tid)
                && node
                    .shared
                    .transfer_cancels
                    .lock()
                    .unwrap()
                    .contains_key(tid)
                && node
                    .transfer_by_id(tid)
                    .is_some_and(|t| t.phase == TransferPhase::Transferring);
            if ready {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("transfer A never entered active in-flight Transferring state");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        // Connection B arrives mid-transfer (even replaying valid chunk 0 ciphertext):
        // must fail cleanly WITHOUT firing cancel_tx or truncating `.part`.
        let mut client_b = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (srv_b, peer_b) = listener.accept().await.unwrap();
        write_tfl2_header(&mut client_b, tid, payload.len() as u64, 0).await;
        write_len_prefixed(&mut client_b, &ct0).await.unwrap();
        client_b.flush().await.unwrap();
        let err_b = node.accept_file(srv_b, peer_b).await.unwrap_err();
        assert!(
            err_b.to_string().contains("in flight"),
            "expected duplicate in-flight rejection, got: {err_b}"
        );
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Transferring
        );
        assert!(node
            .shared
            .transfer_cancels
            .lock()
            .unwrap()
            .contains_key(tid));

        // Finish Connection A with chunk 1 -> must succeed with intact bytes and release guard.
        let ct1 = seal_chunk(&token, tid, CHUNK as u64, &payload[CHUNK..]);
        write_len_prefixed(&mut client_a, &ct1).await.unwrap();
        client_a.flush().await.unwrap();
        task_a.await.unwrap().unwrap();

        assert_eq!(
            std::fs::read(dir.join("inbox").join("dup.bin")).unwrap(),
            payload
        );
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Completed
        );
        assert!(!node.shared.in_flight_inbound.lock().unwrap().contains(tid));

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn concurrent_transfers_emit_progress_independently() {
        let (node, dir, clock) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
            "prog-independent",
            10_000,
            |_| {},
        );
        let peer = DeviceId::from_id_pk(&[88u8; 32]);
        let mut rx = node.shared.events.subscribe();

        for tid in ["tr_conc_1", "tr_conc_2"] {
            node.shared.active_transfers.lock().unwrap().insert(
                tid.to_string(),
                ActiveTransfer {
                    transfer_id: tid.to_string(),
                    peer: peer.clone(),
                    direction: TransferDirection::Inbound,
                    filename: format!("{tid}.bin"),
                    total: 100_000,
                    transferred: 0,
                    speed_bps: 0,
                    phase: TransferPhase::Transferring,
                    error: None,
                    started_ms: 10_000,
                    updated_ms: 10_000,
                    resume_offset: None,
                    is_resumed: false,
                    last_progress_emit_ms: 0,
                },
            );
        }

        // Two distinct transfers update at the exact same millisecond -> both must emit.
        node.update_transfer_progress("tr_conc_1", 10_000);
        node.update_transfer_progress("tr_conc_2", 20_000);

        let mut emitted = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let UiEvent::FileProgress {
                transfer_id,
                transferred,
                ..
            } = ev
            {
                emitted.push((transfer_id, transferred));
            }
        }
        assert_eq!(
            emitted,
            vec![
                ("tr_conc_1".to_string(), 10_000),
                ("tr_conc_2".to_string(), 20_000)
            ]
        );

        // Same transfer updated within <250 ms is throttled, then emits once >=250 ms passes.
        clock.set_wall_ms(10_100);
        node.update_transfer_progress("tr_conc_1", 30_000);
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));

        clock.set_wall_ms(10_300);
        node.update_transfer_progress("tr_conc_1", 40_000);
        match rx.try_recv().unwrap() {
            UiEvent::FileProgress {
                transfer_id,
                transferred,
                ..
            } => {
                assert_eq!(transfer_id, "tr_conc_1");
                assert_eq!(transferred, 40_000);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancelled_inbound_transfer_removes_part_and_clears_resume() {
        use tokio::io::AsyncWriteExt;
        let tid = "tr_cancel_cleanup";
        let mut payload = vec![0x11u8; CHUNK];
        payload.extend_from_slice(&vec![0x22u8; 512]);
        let (node, dir, _peer, token) =
            setup_resumed_or_fresh_inbound("cancel-clean", tid, "cancel.bin", &payload, None).await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer_addr) = listener.accept().await.unwrap();

        let accept_task = tokio::spawn({
            let node = node.clone_handle();
            async move { node.accept_file(server, peer_addr).await }
        });

        write_tfl2_header(&mut client, tid, payload.len() as u64, 0).await;
        let ct0 = seal_chunk(&token, tid, 0, &payload[..CHUNK]);
        write_len_prefixed(&mut client, &ct0).await.unwrap();
        client.flush().await.unwrap();

        let part = dir.join("inbox").join(format!(".{tid}.part"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while (!part.exists()
            || !node
                .shared
                .transfer_cancels
                .lock()
                .unwrap()
                .contains_key(tid))
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(part.exists());

        node.cancel_transfer(tid).await.unwrap();
        let accept_err = accept_task.await.unwrap().unwrap_err();
        assert!(
            accept_err.to_string().contains("cancelled by user"),
            "unexpected accept_err: {accept_err}"
        );
        assert!(
            !part.exists(),
            ".part file must be removed when inbound transfer is cancelled"
        );
        assert!(
            !dir.join("inbox")
                .join(format!(".{tid}.resume.json"))
                .exists(),
            "resume sidecar must not exist after cancellation"
        );
        assert!(
            node.resume_markers_report()
                .markers
                .iter()
                .all(|m| m.transfer_id != tid),
            "resume table must have no marker for cancelled transfer"
        );

        drop(client);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn missing_or_short_part_clears_resume_marker() {
        use tokio::io::AsyncWriteExt;
        for (case, write_len) in [("missing", None), ("short", Some(CHUNK / 2))] {
            let tid = format!("tr_part_{case}");
            let mut payload = vec![0x33u8; CHUNK];
            payload.extend_from_slice(&vec![0x44u8; 512]);
            let start = CHUNK as u64;
            let (node, dir, peer, token) = setup_resumed_or_fresh_inbound(
                &format!("part-{case}"),
                &tid,
                "badpart.bin",
                &payload,
                Some(start),
            )
            .await;

            node.note_resume(&peer, &tid, payload.len() as u64, start);
            assert!(node
                .resume_markers_report()
                .markers
                .iter()
                .any(|m| m.transfer_id == tid));

            let inbox = dir.join("inbox");
            std::fs::create_dir_all(&inbox).unwrap();
            let part = inbox.join(format!(".{tid}.part"));
            if let Some(len) = write_len {
                std::fs::write(&part, &payload[..len]).unwrap();
            } else {
                let _ = std::fs::remove_file(&part);
            }

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let (server, peer_addr) = listener.accept().await.unwrap();

            write_tfl2_header(&mut client, &tid, payload.len() as u64, start).await;
            let ct1 = seal_chunk(&token, &tid, start, &payload[CHUNK..]);
            write_len_prefixed(&mut client, &ct1).await.unwrap();
            client.flush().await.unwrap();

            let err = node.accept_file(server, peer_addr).await.unwrap_err();
            assert!(
                node.resume_markers_report()
                    .markers
                    .iter()
                    .all(|m| m.transfer_id != tid),
                "case={case} ({err}) must clear stale resume marker"
            );

            drop(client);
            node.shutdown();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn terminal_sha256_mismatch_and_bad_tar_send_file_reject() {
        use tokio::io::AsyncWriteExt;
        // Subtest A: SHA-256 mismatch sends TYPE_FILE_REJECT back to source.
        {
            let tid = "tr_bad_sha";
            let expected_payload = vec![0x61u8; 512];
            let wrong_payload = vec![0x62u8; 512];
            let (node, dir, _peer, token) = setup_resumed_or_fresh_inbound(
                "term-sha-rej",
                tid,
                "badsha.bin",
                &expected_payload,
                None,
            )
            .await;
            let peer = DeviceId::from_id_pk(&[77u8; 32]);
            let (tx, mut peer_rx) = tokio::sync::mpsc::channel::<InnerFrame>(8);
            node.shared.sessions.lock().await.insert(peer, tx);

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let (server, peer_addr) = listener.accept().await.unwrap();

            write_tfl2_header(&mut client, tid, wrong_payload.len() as u64, 0).await;
            let ct = seal_chunk(&token, tid, 0, &wrong_payload);
            write_len_prefixed(&mut client, &ct).await.unwrap();
            client.flush().await.unwrap();

            let err = node.accept_file(server, peer_addr).await.unwrap_err();
            assert!(err.to_string().contains("sha256"));
            let rej = tokio::time::timeout(std::time::Duration::from_secs(2), peer_rx.recv())
                .await
                .expect("reject frame timeout")
                .expect("reject frame");
            assert_eq!(rej.ty, tetherly_core::frame::TYPE_FILE_REJECT);
            let dec = tetherly_core::FileDecision::from_payload(&rej.payload).unwrap();
            assert_eq!(dec.transfer_id, tid);

            drop(client);
            node.shutdown();
            let _ = std::fs::remove_dir_all(dir);
        }

        // Subtest B: Corrupt tar bundle sends TYPE_FILE_REJECT back to source.
        {
            let tid = "tr_bad_tar";
            let garbage = b"not-a-valid-tar-archive-at-all".to_vec();
            let (node, dir, _) = crate::runtime::clipboard_policy_tests::temp_test_node_tweaked(
                "term-tar-rej",
                50_000,
                |_| {},
            );
            let peer = DeviceId::from_id_pk(&[79u8; 32]);
            let handshake = [9u8; 32];
            let (tx, mut peer_rx) = tokio::sync::mpsc::channel::<InnerFrame>(8);
            node.register_session(
                crate::runtime::LivePeer {
                    device_id: peer.clone(),
                    name: "sender".into(),
                    platform: "windows".into(),
                    addr: "127.0.0.1:1".parse().unwrap(),
                    handshake_hash: handshake,
                    file_port: None,
                    input_port: None,
                    screen_port: None,
                    caps: Vec::new(),
                    path: tetherly_core::PathKind::Lan,
                    rtt_ms: None,
                    last_seen_ms: 0,
                },
                tx,
            )
            .await;
            let now = node.shared.clock.unix_ms();
            {
                let mut hubs = node.shared.hubs.lock().unwrap();
                hubs.files
                    .offer_resumable(
                        peer.clone(),
                        FileOffer {
                            transfer_id: tid.into(),
                            files: vec![tetherly_core::FileMeta {
                                name: "corrupt.tar".into(),
                                size: garbage.len() as u64,
                                sha256: tetherly_core::hex_sha256(&garbage),
                                bundle: Some(tetherly_core::BUNDLE_DIR_TAR.into()),
                                sha256_trailer: false,
                            }],
                        },
                        now,
                        None,
                    )
                    .unwrap();
                hubs.files.accept(tid, now).unwrap();
            }
            let token = tetherly_crypto::file_token(&handshake, tid.as_bytes());
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
            let (server, peer_addr) = listener.accept().await.unwrap();

            write_tfl2_header(&mut client, tid, garbage.len() as u64, 0).await;
            let ct = seal_chunk(&token, tid, 0, &garbage);
            write_len_prefixed(&mut client, &ct).await.unwrap();
            client.flush().await.unwrap();

            let err = node.accept_file(server, peer_addr).await.unwrap_err();
            let _ = err;
            let rej = tokio::time::timeout(std::time::Duration::from_secs(2), peer_rx.recv())
                .await
                .expect("reject frame timeout")
                .expect("reject frame");
            assert_eq!(rej.ty, tetherly_core::frame::TYPE_FILE_REJECT);
            let dec = tetherly_core::FileDecision::from_payload(&rej.payload).unwrap();
            assert_eq!(dec.transfer_id, tid);

            drop(client);
            node.shutdown();
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn on_peer_accepted_dir_resume_primes_reader_and_finishes() {
        let (rx, rx_dir) = crate::runtime::clipboard_policy_tests::temp_test_node("dir-accept-rx");
        let (tx, tx_dir) = crate::runtime::clipboard_policy_tests::temp_test_node("dir-accept-tx");
        let peer_rx_id = rx.identity().device_id();
        let peer_tx_id = tx.identity().device_id();
        let handshake = [5u8; 32];

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let file_addr = listener.local_addr().unwrap();
        let rx_clone = rx.clone_handle();
        let accept_srv = tokio::spawn(async move {
            let (sock, paddr) = listener.accept().await.unwrap();
            rx_clone.accept_file_or_reverse_pull(sock, paddr).await
        });

        let (ch_tx, _r_tx) = tokio::sync::mpsc::channel::<InnerFrame>(8);
        let (ch_rx, _r_rx) = tokio::sync::mpsc::channel::<InnerFrame>(8);
        tx.register_session(
            LivePeer {
                device_id: peer_rx_id.clone(),
                name: "rx".into(),
                platform: "test".into(),
                addr: "127.0.0.1:45717".parse().unwrap(),
                handshake_hash: handshake,
                file_port: Some(file_addr.port()),
                input_port: None,
                screen_port: None,
                caps: vec![tetherly_core::FILE_STREAM_CAP.into()],
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
            ch_tx,
        )
        .await;
        rx.register_session(
            LivePeer {
                device_id: peer_tx_id.clone(),
                name: "tx".into(),
                platform: "test".into(),
                addr: "127.0.0.1:45717".parse().unwrap(),
                handshake_hash: handshake,
                file_port: None,
                input_port: None,
                screen_port: None,
                caps: vec![tetherly_core::FILE_STREAM_CAP.into()],
                path: tetherly_core::PathKind::Lan,
                rtt_ms: None,
                last_seen_ms: 0,
            },
            ch_rx,
        )
        .await;

        let src = tx_dir.join("send_folder");
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(
            src.join("nested/payload.bin"),
            vec![0x77u8; 2 * CHUNK + 1234],
        )
        .unwrap();
        let scan = Arc::new(crate::runtime::bundle::scan_dir(&src).unwrap());
        let tar_tmp = tx_dir.join("ref.tar");
        crate::runtime::bundle::pack_dir(&src, &tar_tmp).unwrap();
        let tar_bytes = std::fs::read(&tar_tmp).unwrap();

        let tid = "tr_dir_prime_resume".to_string();
        let start = 2 * CHUNK as u64;
        let rx_inbox = rx_dir.join("inbox");
        std::fs::create_dir_all(&rx_inbox).unwrap();
        std::fs::write(
            rx_inbox.join(format!(".{tid}.part")),
            &tar_bytes[..start as usize],
        )
        .unwrap();

        let now = rx.shared.clock.unix_ms();
        {
            let mut hubs = rx.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(
                    peer_tx_id.clone(),
                    FileOffer {
                        transfer_id: tid.clone(),
                        files: vec![tetherly_core::FileMeta {
                            name: "send_folder.tar".into(),
                            size: scan.total,
                            sha256: tetherly_core::SHA256_TRAILER_PLACEHOLDER.into(),
                            bundle: Some(tetherly_core::BUNDLE_DIR_TAR.into()),
                            sha256_trailer: true,
                        }],
                    },
                    now,
                    Some(start),
                )
                .unwrap();
            hubs.files.accept(&tid, now).unwrap();
        }

        tx.insert_pending_out(
            tid.clone(),
            OutboundFile {
                peer: peer_rx_id.clone(),
                name: "send_folder.tar".into(),
                source: OutboundSource::Dir(scan.clone()),
                size: scan.total,
                created_mono_ms: 0,
            },
        )
        .unwrap();
        tx.shared.active_transfers.lock().unwrap().insert(
            tid.clone(),
            ActiveTransfer {
                transfer_id: tid.clone(),
                peer: peer_rx_id.clone(),
                direction: TransferDirection::Outbound,
                filename: "send_folder.tar".into(),
                total: scan.total,
                transferred: 0,
                speed_bps: 0,
                phase: TransferPhase::Transferring,
                error: None,
                started_ms: now,
                updated_ms: now,
                resume_offset: None,
                is_resumed: false,
                last_progress_emit_ms: 0,
            },
        );

        let decision = tetherly_core::FileDecision {
            transfer_id: tid.clone(),
            resume_from: Some(start),
            reverse_pull: false,
        };
        tx.on_peer_accepted_file(&decision).await;

        accept_srv.await.unwrap().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while tx
            .transfer_by_id(&tid)
            .is_none_or(|t| t.phase != TransferPhase::Completed)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        assert_eq!(
            tx.transfer_by_id(&tid).unwrap().phase,
            TransferPhase::Completed
        );
        assert_eq!(
            std::fs::read(rx_inbox.join("send_folder/nested/payload.bin")).unwrap(),
            std::fs::read(src.join("nested/payload.bin")).unwrap()
        );

        tx.shutdown();
        rx.shutdown();
        let _ = std::fs::remove_dir_all(tx_dir);
        let _ = std::fs::remove_dir_all(rx_dir);
    }

    fn watchdog_live(peer: &DeviceId) -> crate::runtime::LivePeer {
        crate::runtime::LivePeer {
            device_id: peer.clone(),
            name: "watchdog-peer".into(),
            platform: "android".into(),
            addr: "127.0.0.1:1".parse().unwrap(),
            handshake_hash: [9u8; 32],
            file_port: None,
            input_port: None,
            screen_port: None,
            caps: Vec::new(),
            path: tetherly_core::PathKind::Lan,
            rtt_ms: None,
            last_seen_ms: 0,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn accepted_inbound_offer_without_data_channel_fails_on_watchdog_timeout() {
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("accept-watchdog-to");
        node.shared
            .test_inbound_accept_timeout_ms
            .store(80, Ordering::Relaxed);
        let peer = DeviceId::from_id_pk(&[97u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        node.register_session(watchdog_live(&peer), tx).await;

        let tid = "tr_accept_watchdog_timeout".to_string();
        {
            let mut hubs = node.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    FileOffer {
                        transfer_id: tid.clone(),
                        files: vec![tetherly_core::FileMeta {
                            name: "stalled.bin".into(),
                            size: 128,
                            sha256: tetherly_core::hex_sha256(b"never-sent"),
                            bundle: None,
                            sha256_trailer: false,
                        }],
                    },
                    node.shared.clock.unix_ms(),
                    None,
                )
                .unwrap();
        }
        let report = node.user_accept_file_reported(&tid).await.unwrap();
        assert_eq!(report.action, "accepted");
        let accept_frame = rx.recv().await.unwrap();
        assert_eq!(accept_frame.ty, tetherly_core::frame::TYPE_FILE_ACCEPT);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while node
            .transfer_by_id(&tid)
            .is_none_or(|t| t.phase != TransferPhase::Failed)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        let failed = node.transfer_by_id(&tid).unwrap();
        assert_eq!(failed.phase, TransferPhase::Failed);
        assert_eq!(failed.error.as_deref(), Some("inbound file data timeout"));
        let rej_frame = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("watchdog reject frame timeout")
            .expect("watchdog reject frame");
        assert_eq!(rej_frame.ty, tetherly_core::frame::TYPE_FILE_REJECT);

        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn accepted_inbound_offer_completed_before_watchdog_stays_completed() {
        let tid = "tr_accept_watchdog_ok";
        let payload = b"completed-before-watchdog".to_vec();
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("accept-watchdog-ok");
        node.shared
            .test_inbound_accept_timeout_ms
            .store(150, Ordering::Relaxed);
        let peer = DeviceId::from_id_pk(&[98u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(4);
        node.register_session(watchdog_live(&peer), tx).await;
        let token = tetherly_crypto::file_token(&[9u8; 32], tid.as_bytes());
        {
            let mut hubs = node.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    FileOffer {
                        transfer_id: tid.into(),
                        files: vec![tetherly_core::FileMeta {
                            name: "fast.bin".into(),
                            size: payload.len() as u64,
                            sha256: tetherly_core::hex_sha256(&payload),
                            bundle: None,
                            sha256_trailer: false,
                        }],
                    },
                    node.shared.clock.unix_ms(),
                    None,
                )
                .unwrap();
        }

        let report = node.user_accept_file_reported(tid).await.unwrap();
        assert_eq!(report.action, "accepted");
        let _ = rx.recv().await.unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer_addr) = listener.accept().await.unwrap();
        write_tfl2_header(&mut client, tid, payload.len() as u64, 0).await;
        let ct = seal_chunk(&token, tid, 0, &payload);
        write_len_prefixed(&mut client, &ct).await.unwrap();
        client.flush().await.unwrap();
        node.accept_file(server, peer_addr).await.unwrap();

        tokio::time::sleep(std::time::Duration::from_millis(220)).await;
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Completed
        );
        let done_frame = rx.try_recv().expect("expected TYPE_FILE_DONE");
        assert_eq!(done_frame.ty, tetherly_core::frame::TYPE_FILE_DONE);
        assert!(
            rx.try_recv().is_err(),
            "completed transfer must not emit spurious TYPE_FILE_REJECT after watchdog deadline"
        );

        drop(client);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn timed_out_inbound_offer_can_be_reoffered_and_late_stream_rejected() {
        let tid = "tr_accept_reoffer_after_to";
        let payload = b"reoffered-payload-bytes".to_vec();
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("accept-reoffer-after-to");
        node.shared
            .test_inbound_accept_timeout_ms
            .store(70, Ordering::Relaxed);
        let peer = DeviceId::from_id_pk(&[99u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(8);
        node.register_session(watchdog_live(&peer), tx).await;
        let token = tetherly_crypto::file_token(&[9u8; 32], tid.as_bytes());
        let offer = FileOffer {
            transfer_id: tid.into(),
            files: vec![tetherly_core::FileMeta {
                name: "retry.bin".into(),
                size: payload.len() as u64,
                sha256: tetherly_core::hex_sha256(&payload),
                bundle: None,
                sha256_trailer: false,
            }],
        };
        {
            let mut hubs = node.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    offer.clone(),
                    node.shared.clock.unix_ms(),
                    None,
                )
                .unwrap();
        }
        node.user_accept_file_reported(tid).await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap().ty,
            tetherly_core::frame::TYPE_FILE_ACCEPT
        );

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while node
            .transfer_by_id(tid)
            .is_none_or(|t| t.phase != TransferPhase::Failed)
            && std::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            node.transfer_by_id(tid).unwrap().error.as_deref(),
            Some("inbound file data timeout")
        );
        assert_eq!(
            tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
                .await
                .unwrap()
                .unwrap()
                .ty,
            tetherly_core::frame::TYPE_FILE_REJECT
        );

        // A late data channel arriving before a new offer is rejected cleanly.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut late_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (late_srv, late_peer_addr) = listener.accept().await.unwrap();
        write_tfl2_header(&mut late_client, tid, payload.len() as u64, 0).await;
        let ct = seal_chunk(&token, tid, 0, &payload);
        write_len_prefixed(&mut late_client, &ct).await.unwrap();
        late_client.flush().await.unwrap();
        let late_err = node
            .accept_file(late_srv, late_peer_addr)
            .await
            .unwrap_err();
        assert!(late_err.to_string().contains("already finished"));
        assert!(!dir.join("inbox/retry.bin").exists());
        drop(late_client);

        // Re-offering the same content-addressed transfer_id must reopen cleanly and finish.
        node.shared
            .test_inbound_accept_timeout_ms
            .store(500, Ordering::Relaxed);
        {
            let mut hubs = node.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(peer, offer, node.shared.clock.unix_ms(), None)
                .unwrap();
        }
        let report2 = node.user_accept_file_reported(tid).await.unwrap();
        assert_eq!(report2.action, "accepted");
        assert_eq!(
            rx.recv().await.unwrap().ty,
            tetherly_core::frame::TYPE_FILE_ACCEPT
        );

        let mut retry_client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (retry_srv, retry_peer_addr) = listener.accept().await.unwrap();
        write_tfl2_header(&mut retry_client, tid, payload.len() as u64, 0).await;
        write_len_prefixed(&mut retry_client, &ct).await.unwrap();
        retry_client.flush().await.unwrap();
        node.accept_file(retry_srv, retry_peer_addr).await.unwrap();
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Completed
        );
        assert_eq!(std::fs::read(dir.join("inbox/retry.bin")).unwrap(), payload);
        assert_eq!(
            rx.recv().await.unwrap().ty,
            tetherly_core::frame::TYPE_FILE_DONE
        );

        drop(retry_client);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stale_watchdog_from_previous_attempt_does_not_abort_reaccepted_attempt() {
        let tid = "tr_accept_watchdog_gen";
        let payload = b"second-attempt-wins".to_vec();
        let (node, dir) =
            crate::runtime::clipboard_policy_tests::temp_test_node("accept-watchdog-gen");
        node.shared
            .test_inbound_accept_timeout_ms
            .store(120, Ordering::Relaxed);
        let peer = DeviceId::from_id_pk(&[100u8; 32]);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InnerFrame>(8);
        node.register_session(watchdog_live(&peer), tx).await;
        let token = tetherly_crypto::file_token(&[9u8; 32], tid.as_bytes());
        let offer = FileOffer {
            transfer_id: tid.into(),
            files: vec![tetherly_core::FileMeta {
                name: "gen.bin".into(),
                size: payload.len() as u64,
                sha256: tetherly_core::hex_sha256(&payload),
                bundle: None,
                sha256_trailer: false,
            }],
        };
        {
            let mut hubs = node.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(
                    peer.clone(),
                    offer.clone(),
                    node.shared.clock.unix_ms(),
                    None,
                )
                .unwrap();
        }
        node.user_accept_file_reported(tid).await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap().ty,
            tetherly_core::frame::TYPE_FILE_ACCEPT
        );

        // Attempt 1 fails quickly; Attempt 2 re-offers and accepts before Attempt 1's 120ms timer expires.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        node.set_transfer_phase(tid, TransferPhase::Failed, Some("attempt 1 aborted".into()));
        node.shared
            .test_inbound_accept_timeout_ms
            .store(500, Ordering::Relaxed);
        {
            let mut hubs = node.shared.hubs.lock().unwrap();
            hubs.files
                .offer_resumable(peer, offer, node.shared.clock.unix_ms(), None)
                .unwrap();
        }
        node.user_accept_file_reported(tid).await.unwrap();
        assert_eq!(
            rx.recv().await.unwrap().ty,
            tetherly_core::frame::TYPE_FILE_ACCEPT
        );

        // Sleep past Attempt 1's 120ms deadline -> Attempt 2 must remain active without TYPE_FILE_REJECT.
        tokio::time::sleep(std::time::Duration::from_millis(160)).await;
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Transferring
        );
        assert!(rx.try_recv().is_err());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, peer_addr) = listener.accept().await.unwrap();
        write_tfl2_header(&mut client, tid, payload.len() as u64, 0).await;
        let ct = seal_chunk(&token, tid, 0, &payload);
        write_len_prefixed(&mut client, &ct).await.unwrap();
        client.flush().await.unwrap();
        node.accept_file(server, peer_addr).await.unwrap();
        assert_eq!(
            node.transfer_by_id(tid).unwrap().phase,
            TransferPhase::Completed
        );
        assert_eq!(
            rx.recv().await.unwrap().ty,
            tetherly_core::frame::TYPE_FILE_DONE
        );

        drop(client);
        node.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }
}
