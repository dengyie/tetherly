// SPDX-License-Identifier: Apache-2.0 OR MIT
//! File data channel on TCP 45718. Control-plane offer/accept stays on 45717.
//! Chunks are ChaCha20-Poly1305 under HKDF(file_token). Never write until the
//! FileHub has Accepted.
//!
//! Wire (magic `TFL2`): `TFL2` | id(len-prefixed) | size u64be | start u64be |
//! then ChaCha20-Poly1305 chunks. Chunk *i* carries plaintext bytes
//! `[start + i*CHUNK, start + (i+1)*CHUNK)` and uses nonce counter `i+1`; the
//! AAD binds `id || chan_offset_le` so a chunk cannot be replayed at a
//! different channel position (resume continuity). `start` must be a multiple
//! of `CHUNK` so a resumed stream still maps to the same nonces/AAD as the
//! original, and a partial file is truncatable back to `start`.
//!
//! `TFL1` (the pre-resume format) is still accepted on receive: it is treated
//! as `TFL2` with `start = 0`.

use crate::codec::read_len_prefixed;
use crate::error::NetError;
use std::time::Duration;
use tetherly_core::hex_sha256;
use tetherly_crypto::{aead_open, aead_seal, counter_nonce, file_token, FileCipher};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const FILE_MAGIC: [u8; 4] = *b"TFL1";
pub const FILE_MAGIC_V2: [u8; 4] = *b"TFL2";
pub const CHUNK: usize = 64 * 1024;
// The node's resume logic aligns `.part` lengths with `tetherly_core::FILE_CHUNK`
// while the wire layer below computes nonce counters and chunk AADs from this
// `CHUNK`. The two constants are defined independently, so pin their equality
// at compile time: a drift would make every resumed transfer fail closed at the
// `start % CHUNK` guard instead of corrupting data, but also silently wedge
// both peers into mutual refusals that are painful to diagnose.
const _: () = assert!(CHUNK == tetherly_core::FILE_CHUNK);
/// Maximum idle time allowed while an unauthenticated file peer sends its
/// framing header. The listener admission permit remains held for this entire
/// attempt, so this must stay short and explicit.
pub const FILE_HEADER_TIMEOUT: Duration = Duration::from_secs(3);
/// Bound establishment of the separate file data connection.
pub const FILE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Bound one stalled read/write while a file is in flight.
pub const FILE_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
/// Bound the lifetime of one file data stream.
pub const FILE_TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

async fn timed_read_exact<R: AsyncRead + Unpin>(
    r: &mut R,
    buf: &mut [u8],
    timeout: Duration,
) -> Result<(), NetError> {
    tokio::time::timeout(timeout, r.read_exact(buf))
        .await
        .map_err(|_| NetError::Timeout)??;
    Ok(())
}

async fn timed_write_all<W: AsyncWrite + Unpin>(
    w: &mut W,
    buf: &[u8],
    timeout: Duration,
) -> Result<(), NetError> {
    tokio::time::timeout(timeout, w.write_all(buf))
        .await
        .map_err(|_| NetError::Timeout)??;
    Ok(())
}

async fn timed_flush<W: AsyncWrite + Unpin>(w: &mut W, timeout: Duration) -> Result<(), NetError> {
    tokio::time::timeout(timeout, w.flush())
        .await
        .map_err(|_| NetError::Timeout)??;
    Ok(())
}

async fn timed_write_len_prefixed<W: AsyncWrite + Unpin>(
    w: &mut W,
    payload: &[u8],
    timeout: Duration,
) -> Result<(), NetError> {
    if payload.len() > crate::codec::MAX_OUTER {
        return Err(NetError::TooLarge);
    }
    timed_write_all(w, &(payload.len() as u32).to_be_bytes(), timeout).await?;
    timed_write_all(w, payload, timeout).await?;
    timed_flush(w, timeout).await
}

async fn timed_read_len_prefixed_into<R: AsyncRead + Unpin>(
    r: &mut R,
    timeout: Duration,
    buf: &mut Vec<u8>,
) -> Result<(), NetError> {
    let mut len_buf = [0u8; 4];
    timed_read_exact(r, &mut len_buf, timeout).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > crate::codec::MAX_OUTER {
        return Err(NetError::TooLarge);
    }
    buf.resize(len, 0);
    timed_read_exact(r, buf, timeout).await
}

fn init_chunk_aad(id: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(id.len() + 8);
    aad.extend_from_slice(id.as_bytes());
    aad.resize(id.len() + 8, 0);
    aad
}

#[cfg(test)]
fn aad_for(id: &str, chan_offset: u64) -> Vec<u8> {
    let mut aad = init_chunk_aad(id);
    update_chunk_aad(&mut aad, id.len(), chan_offset);
    aad
}

fn update_chunk_aad(aad: &mut [u8], id_len: usize, chan_offset: u64) {
    aad[id_len..].copy_from_slice(&chan_offset.to_le_bytes());
}

fn pack_sealed_chunk(
    cipher: &FileCipher,
    nonce: &[u8; 12],
    aad: &[u8],
    plain: &[u8],
    frame_buf: &mut Vec<u8>,
) -> Result<(), NetError> {
    frame_buf.clear();
    frame_buf.resize(4, 0);
    cipher.seal_append(nonce, aad, plain, frame_buf)?;
    let ct_len = frame_buf.len() - 4;
    if ct_len > crate::codec::MAX_OUTER {
        return Err(NetError::TooLarge);
    }
    frame_buf[..4].copy_from_slice(&(ct_len as u32).to_be_bytes());
    Ok(())
}

pub fn token_for(handshake_hash: &[u8; 32], transfer_id: &str) -> [u8; 32] {
    file_token(handshake_hash, transfer_id.as_bytes())
}

/// Send `data[start..]` as encrypted chunks, where `start` is the absolute
/// offset of `data[0]` within the whole file. `start` must be `CHUNK`-aligned.
pub async fn send_chunks_from<W: AsyncWrite + Unpin>(
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    total: u64,
    start: u64,
    data: &[u8],
) -> Result<(), NetError> {
    tokio::time::timeout(
        FILE_TOTAL_TIMEOUT,
        send_chunks_from_inner(w, token, transfer_id, total, start, data),
    )
    .await
    .map_err(|_| NetError::Timeout)?
}

async fn send_chunks_from_inner<W: AsyncWrite + Unpin>(
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    total: u64,
    start: u64,
    data: &[u8],
) -> Result<(), NetError> {
    debug_assert_eq!(
        start % CHUNK as u64,
        0,
        "resume start must be chunk-aligned"
    );
    timed_write_all(w, &FILE_MAGIC_V2, FILE_CHUNK_TIMEOUT).await?;
    timed_write_len_prefixed(w, transfer_id.as_bytes(), FILE_CHUNK_TIMEOUT).await?;
    timed_write_len_prefixed(w, &total.to_be_bytes(), FILE_CHUNK_TIMEOUT).await?;
    timed_write_len_prefixed(w, &start.to_be_bytes(), FILE_CHUNK_TIMEOUT).await?;
    let cipher = FileCipher::new(token);
    let mut aad = init_chunk_aad(transfer_id);
    let id_len = transfer_id.len();
    let mut frame_buf = Vec::with_capacity(4 + CHUNK + 16);
    let mut off = 0usize;
    while off < data.len() {
        let end = (off + CHUNK).min(data.len());
        let chan_offset = start + off as u64;
        let counter = chan_offset / CHUNK as u64 + 1;
        let nonce = counter_nonce(counter);
        update_chunk_aad(&mut aad, id_len, chan_offset);
        pack_sealed_chunk(&cipher, &nonce, &aad, &data[off..end], &mut frame_buf)?;
        timed_write_all(w, &frame_buf, FILE_CHUNK_TIMEOUT).await?;
        off = end;
    }
    timed_flush(w, FILE_CHUNK_TIMEOUT).await?;
    Ok(())
}

/// Send from an AsyncRead stream as encrypted chunks with bounded idle and
/// total transfer time. Memory remains bounded to one chunk.
#[allow(clippy::too_many_arguments)]
pub async fn send_stream_from_with_progress<R, W, F>(
    r: &mut R,
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    total: u64,
    start: u64,
    on_chunk: F,
) -> Result<(), NetError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(u64, usize) -> Result<(), NetError>,
{
    tokio::time::timeout(
        FILE_TOTAL_TIMEOUT,
        send_stream_from_with_progress_inner(r, w, token, transfer_id, total, start, on_chunk),
    )
    .await
    .map_err(|_| NetError::Timeout)?
}

async fn send_stream_from_with_progress_inner<R, W, F>(
    r: &mut R,
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    total: u64,
    start: u64,
    mut on_chunk: F,
) -> Result<(), NetError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(u64, usize) -> Result<(), NetError>,
{
    debug_assert_eq!(
        start % CHUNK as u64,
        0,
        "resume start must be chunk-aligned"
    );
    timed_write_all(w, &FILE_MAGIC_V2, FILE_CHUNK_TIMEOUT).await?;
    timed_write_len_prefixed(w, transfer_id.as_bytes(), FILE_CHUNK_TIMEOUT).await?;
    timed_write_len_prefixed(w, &total.to_be_bytes(), FILE_CHUNK_TIMEOUT).await?;
    timed_write_len_prefixed(w, &start.to_be_bytes(), FILE_CHUNK_TIMEOUT).await?;

    let mut buf = vec![0u8; CHUNK];
    let cipher = FileCipher::new(token);
    let mut aad = init_chunk_aad(transfer_id);
    let id_len = transfer_id.len();
    let mut frame_buf = Vec::with_capacity(4 + CHUNK + 16);
    let mut sent = start;
    while sent < total {
        let want = ((total - sent) as usize).min(CHUNK);
        timed_read_exact(r, &mut buf[..want], FILE_CHUNK_TIMEOUT).await?;
        let chan_offset = sent;
        let counter = chan_offset / CHUNK as u64 + 1;
        let nonce = counter_nonce(counter);
        update_chunk_aad(&mut aad, id_len, chan_offset);
        pack_sealed_chunk(&cipher, &nonce, &aad, &buf[..want], &mut frame_buf)?;
        timed_write_all(w, &frame_buf, FILE_CHUNK_TIMEOUT).await?;
        sent += want as u64;
        on_chunk(chan_offset, want)?;
    }
    timed_flush(w, FILE_CHUNK_TIMEOUT).await?;
    Ok(())
}

/// Send from an AsyncRead stream as encrypted chunks, starting from `start`.
pub async fn send_stream_from<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    r: &mut R,
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    total: u64,
    start: u64,
) -> Result<(), NetError> {
    send_stream_from_with_progress(r, w, token, transfer_id, total, start, |_offset, _len| {
        Ok(())
    })
    .await
}

/// If `path` exists, truncate it back to a chunk boundary and return the
/// resumable offset. Any trailing partial chunk from an interrupted write is
/// discarded (the sender re-sends that whole chunk). `Ok(0)` when absent.
pub fn resumable_offset(path: &std::path::Path, chunk: u64) -> std::io::Result<u64> {
    match std::fs::metadata(path) {
        Ok(m) => {
            let aligned = m.len() - (m.len() % chunk);
            if aligned != m.len() {
                let f = std::fs::OpenOptions::new().write(true).open(path)?;
                f.set_len(aligned)?;
            }
            Ok(aligned)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

/// Read a file-channel header (`TFL1` or `TFL2`) and return
/// `(id, total, start)`. Consumes exactly the header bytes.
pub async fn read_header<R: AsyncRead + Unpin>(r: &mut R) -> Result<(String, u64, u64), NetError> {
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).await?;
    if magic == FILE_MAGIC_V2 {
        let id = read_len_prefixed(r).await?;
        let id = String::from_utf8(id).map_err(|_| NetError::Handshake)?;
        let total = read_u64(r).await?;
        let start = read_u64(r).await?;
        Ok((id, total, start))
    } else if magic == FILE_MAGIC {
        let id = read_len_prefixed(r).await?;
        let id = String::from_utf8(id).map_err(|_| NetError::Handshake)?;
        let total = read_u64(r).await?;
        Ok((id, total, 0))
    } else {
        Err(NetError::Handshake)
    }
}

/// Read a file header with one explicit deadline covering the complete
/// unauthenticated header. This is used by the file listener before it has a
/// transfer id or session token with which to authenticate the peer.
pub async fn read_header_with_timeout<R: AsyncRead + Unpin>(
    r: &mut R,
    timeout: Duration,
) -> Result<(String, u64, u64), NetError> {
    match tokio::time::timeout(timeout, read_header(r)).await {
        Ok(result) => result,
        Err(_) => Err(NetError::Timeout),
    }
}

async fn read_u64<R: AsyncRead + Unpin>(r: &mut R) -> Result<u64, NetError> {
    let b = read_len_prefixed(r).await?;
    if b.len() != 8 {
        return Err(NetError::Handshake);
    }
    Ok(u64::from_be_bytes(
        b.try_into().map_err(|_| NetError::Handshake)?,
    ))
}

/// Receive chunks appended into `out` (which must already hold exactly `start`
/// bytes for a resumed transfer). Every chunk is decrypted, appended, then the
/// callback persists `(out, offset_after_chunk)` so an interrupt leaves a
/// durable chunk-aligned partial.
pub async fn recv_chunks_into<R, F>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
    max_size: u64,
    out: &mut Vec<u8>,
    on_chunk: F,
) -> Result<[u8; 32], NetError>
where
    R: AsyncRead + Unpin,
    F: FnMut(&[u8], u64) -> Result<(), NetError>,
{
    let (id, total, start) = read_header_with_timeout(r, FILE_HEADER_TIMEOUT).await?;
    if id != expected_id {
        return Err(NetError::Handshake);
    }
    recv_chunks_after_header(r, token, expected_id, total, start, max_size, out, on_chunk).await
}

/// Like [`recv_chunks_into`] but for a caller that has already consumed the
/// header (the node must read the id to resolve the token before it can
/// decrypt). `total`/`start` come from [`read_header`].
#[allow(clippy::too_many_arguments)]
pub async fn recv_chunks_after_header<R, F>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
    total: u64,
    start: u64,
    max_size: u64,
    out: &mut Vec<u8>,
    on_chunk: F,
) -> Result<[u8; 32], NetError>
where
    R: AsyncRead + Unpin,
    F: FnMut(&[u8], u64) -> Result<(), NetError>,
{
    tokio::time::timeout(
        FILE_TOTAL_TIMEOUT,
        recv_chunks_after_header_inner(
            r,
            token,
            expected_id,
            total,
            start,
            max_size,
            out,
            on_chunk,
        ),
    )
    .await
    .map_err(|_| NetError::Timeout)?
}

#[allow(clippy::too_many_arguments)]
async fn read_and_open_chunk<R: AsyncRead + Unpin>(
    r: &mut R,
    cipher: &FileCipher,
    aad: &mut [u8],
    id_len: usize,
    chan_offset: u64,
    total: u64,
    chunk_timeout: Duration,
    ct_buf: &mut Vec<u8>,
    pt_buf: &mut Vec<u8>,
) -> Result<usize, NetError> {
    timed_read_len_prefixed_into(r, chunk_timeout, ct_buf).await?;
    let counter = chan_offset / CHUNK as u64 + 1;
    let nonce = counter_nonce(counter);
    update_chunk_aad(aad, id_len, chan_offset);
    cipher.open_into(&nonce, aad, ct_buf, pt_buf)?;
    let chunk_len = pt_buf.len();
    if chunk_len == 0 {
        return Err(NetError::Handshake);
    }
    let next_received = chan_offset + chunk_len as u64;
    if next_received > total {
        return Err(NetError::TooLarge);
    }
    if next_received < total && chunk_len != CHUNK {
        return Err(NetError::Handshake);
    }
    Ok(chunk_len)
}

/// Read and AEAD-decrypt the first encrypted data chunk at byte offset
/// `start` without creating or mutating any local destination state.
pub async fn recv_first_chunk<R: AsyncRead + Unpin>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
    total: u64,
    start: u64,
    max_size: u64,
    chunk_timeout: Duration,
) -> Result<Vec<u8>, NetError> {
    if total > max_size {
        return Err(NetError::TooLarge);
    }
    if start >= total || start % CHUNK as u64 != 0 {
        return Err(NetError::Handshake);
    }
    let cipher = FileCipher::new(token);
    let mut aad = init_chunk_aad(expected_id);
    let id_len = expected_id.len();
    let mut ct_buf = Vec::with_capacity(CHUNK + 16);
    let mut pt_buf = Vec::with_capacity(CHUNK);
    read_and_open_chunk(
        r,
        &cipher,
        &mut aad,
        id_len,
        start,
        total,
        chunk_timeout,
        &mut ct_buf,
        &mut pt_buf,
    )
    .await?;
    Ok(pt_buf)
}

#[allow(clippy::too_many_arguments)]
async fn recv_chunks_after_header_inner<R, F>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
    total: u64,
    start: u64,
    max_size: u64,
    out: &mut Vec<u8>,
    mut on_chunk: F,
) -> Result<[u8; 32], NetError>
where
    R: AsyncRead + Unpin,
    F: FnMut(&[u8], u64) -> Result<(), NetError>,
{
    if total > max_size {
        return Err(NetError::TooLarge);
    }
    if start % CHUNK as u64 != 0 || start as usize != out.len() || out.len() as u64 > total {
        return Err(NetError::Handshake);
    }
    let cipher = FileCipher::new(token);
    let mut aad = init_chunk_aad(expected_id);
    let id_len = expected_id.len();
    let mut ct_buf = Vec::with_capacity(CHUNK + 16);
    let mut pt_buf = Vec::with_capacity(CHUNK);
    while (out.len() as u64) < total {
        let chan_offset = out.len() as u64;
        read_and_open_chunk(
            r,
            &cipher,
            &mut aad,
            id_len,
            chan_offset,
            total,
            FILE_CHUNK_TIMEOUT,
            &mut ct_buf,
            &mut pt_buf,
        )
        .await?;
        out.extend_from_slice(&pt_buf);
        on_chunk(out, out.len() as u64)?;
    }
    if out.len() as u64 != total {
        return Err(NetError::Handshake);
    }
    parse_sha256_hex(&hex_sha256(out))
}

/// Stream chunks directly to an asynchronous writer `W` with O(1) memory
/// (bounding allocations to a single chunk buffer), while verifying AEAD
/// tags and updating an incremental SHA-256 hasher.
///
/// `hasher` should be pre-seeded with any existing prefix if `start > 0`.
/// Calls `on_chunk(chan_offset, chunk_len)` after writing each chunk.
/// Returns the finalized 32-byte SHA-256 digest of the entire stream.
#[allow(clippy::too_many_arguments)]
pub async fn recv_chunks_to_sink<R, W, F>(
    r: &mut R,
    w: &mut W,
    token: &[u8; 32],
    expected_id: &str,
    total: u64,
    start: u64,
    max_size: u64,
    hasher: tetherly_core::IncrementalSha256,
    on_chunk: F,
) -> Result<[u8; 32], NetError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(u64, usize) -> Result<(), NetError>,
{
    tokio::time::timeout(
        FILE_TOTAL_TIMEOUT,
        recv_chunks_to_sink_inner(
            r,
            w,
            token,
            expected_id,
            total,
            start,
            max_size,
            hasher,
            on_chunk,
        ),
    )
    .await
    .map_err(|_| NetError::Timeout)?
}

#[allow(clippy::too_many_arguments)]
async fn recv_chunks_to_sink_inner<R, W, F>(
    r: &mut R,
    w: &mut W,
    token: &[u8; 32],
    expected_id: &str,
    total: u64,
    start: u64,
    max_size: u64,
    mut hasher: tetherly_core::IncrementalSha256,
    mut on_chunk: F,
) -> Result<[u8; 32], NetError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnMut(u64, usize) -> Result<(), NetError>,
{
    if total > max_size {
        return Err(NetError::TooLarge);
    }
    if start % CHUNK as u64 != 0 || start > total {
        return Err(NetError::Handshake);
    }
    let cipher = FileCipher::new(token);
    let mut aad = init_chunk_aad(expected_id);
    let id_len = expected_id.len();
    let mut ct_buf = Vec::with_capacity(CHUNK + 16);
    let mut pt_buf = Vec::with_capacity(CHUNK);
    let mut received = start;
    while received < total {
        let chan_offset = received;
        let chunk_len = read_and_open_chunk(
            r,
            &cipher,
            &mut aad,
            id_len,
            chan_offset,
            total,
            FILE_CHUNK_TIMEOUT,
            &mut ct_buf,
            &mut pt_buf,
        )
        .await?;
        let next_received = received + chunk_len as u64;
        hasher.update(&pt_buf);
        timed_write_all(w, &pt_buf, FILE_CHUNK_TIMEOUT).await?;
        received = next_received;
        on_chunk(chan_offset, chunk_len)?;
    }
    if received != total {
        return Err(NetError::Handshake);
    }
    timed_flush(w, FILE_CHUNK_TIMEOUT).await?;
    Ok(hasher.finalize_bytes())
}

/// Non-resumable whole-buffer send (start 0). Kept for callers/tests that do
/// not resume.
pub async fn send_bytes<W: AsyncWrite + Unpin>(
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    data: &[u8],
) -> Result<[u8; 32], NetError> {
    send_chunks_from(w, token, transfer_id, data.len() as u64, 0, data).await?;
    parse_sha256_hex(&hex_sha256(data))
}

/// Whole-buffer receive from start 0, verifying the digest. Kept for callers
/// that do not persist partials.
pub async fn recv_bytes<R: AsyncRead + Unpin>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
    max_size: u64,
) -> Result<(Vec<u8>, [u8; 32]), NetError> {
    let mut out = Vec::new();
    let digest = recv_chunks_into(r, token, expected_id, max_size, &mut out, |_, _| Ok(())).await?;
    Ok((out, digest))
}

/// Nonce counter of the digest trailer. Data chunks use `offset / CHUNK + 1`,
/// which stays far below this for any size under `FILE_MAX`, so the trailer
/// never reuses a data chunk's nonce.
const TRAILER_COUNTER: u64 = u64::MAX;

/// AAD of the digest trailer: distinct from every data chunk's
/// `id || offset_le` (one byte longer), so neither can stand in for the other.
fn trailer_aad(id: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(id.len() + 9);
    aad.extend_from_slice(id.as_bytes());
    aad.extend_from_slice(b"\xffdigest\0\0");
    aad
}

/// v0.4.1 streamed send: after the last data chunk, the sender appends the
/// SHA-256 of the whole stream as one sealed record. Used when the offer
/// could not carry the digest (the payload was generated while sending).
pub async fn send_digest_trailer<W: AsyncWrite + Unpin>(
    w: &mut W,
    token: &[u8; 32],
    transfer_id: &str,
    digest: &[u8; 32],
) -> Result<(), NetError> {
    let ct = aead_seal(
        token,
        &counter_nonce(TRAILER_COUNTER),
        &trailer_aad(transfer_id),
        digest,
    )?;
    timed_write_len_prefixed(w, &ct, FILE_CHUNK_TIMEOUT).await
}

/// Read the record [`send_digest_trailer`] wrote after the data chunks.
pub async fn recv_digest_trailer<R: AsyncRead + Unpin>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
) -> Result<[u8; 32], NetError> {
    recv_digest_trailer_with_timeout(r, token, expected_id, FILE_CHUNK_TIMEOUT).await
}

/// Read the record [`send_digest_trailer`] wrote with an explicit idle deadline.
pub async fn recv_digest_trailer_with_timeout<R: AsyncRead + Unpin>(
    r: &mut R,
    token: &[u8; 32],
    expected_id: &str,
    timeout: Duration,
) -> Result<[u8; 32], NetError> {
    let mut ct = Vec::with_capacity(48);
    timed_read_len_prefixed_into(r, timeout, &mut ct).await?;
    let pt = aead_open(
        token,
        &counter_nonce(TRAILER_COUNTER),
        &trailer_aad(expected_id),
        &ct,
    )?;
    pt.try_into()
        .map_err(|_| NetError::File("digest trailer length".into()))
}

fn parse_sha256_hex(hex: &str) -> Result<[u8; 32], NetError> {
    if hex.len() != 64 {
        return Err(NetError::File("sha256 length".into()));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
            .map_err(|_| NetError::File("sha256 hex".into()))?;
        out[i] = byte;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::write_len_prefixed;
    use tokio::io::duplex;

    #[tokio::test]
    async fn incomplete_header_times_out_with_explicit_deadline() {
        let (_writer, mut reader) = duplex(16);
        let err = read_header_with_timeout(&mut reader, Duration::from_millis(20))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Timeout), "{err:?}");
    }

    #[tokio::test]
    async fn file_bytes_roundtrip() {
        let token = [3u8; 32];
        let payload = vec![7u8; 100_000];
        let (mut a, mut b) = duplex(256 * 1024);
        let send = send_bytes(&mut a, &token, "tr_x", &payload);
        let recv = recv_bytes(&mut b, &token, "tr_x", 2 * 1024 * 1024);
        let (sent, recvd) = tokio::join!(send, recv);
        let sh = sent.unwrap();
        let (bytes, rh) = recvd.unwrap();
        assert_eq!(bytes, payload);
        assert_eq!(sh, rh);
    }

    #[tokio::test]
    async fn resume_sends_only_the_tail_from_a_chunk_boundary() {
        let token = [9u8; 32];
        let total = 3 * CHUNK + 1234;
        let full: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        // sink writes into a duplex and reads the header + tail chunks.
        let (mut w, mut r) = duplex(8 * CHUNK);
        let start = CHUNK as u64;
        let tail = full[start as usize..].to_vec();
        let send = send_chunks_from(&mut w, &token, "tr_r", total as u64, start, &tail);
        // Preload the receiver with the first `start` bytes.
        let mut party = full[..start as usize].to_vec();
        let recv = recv_chunks_into(&mut r, &token, "tr_r", u64::MAX, &mut party, |_, _| Ok(()));
        let (s, rv) = tokio::join!(send, recv);
        s.unwrap();
        let digest = rv.unwrap();
        assert_eq!(party.len() as u64, total as u64);
        assert_eq!(party, full);
        assert_eq!(digest, parse_sha256_hex(&hex_sha256(&full)).unwrap());
    }

    #[tokio::test]
    async fn a_chunk_cannot_be_relocated_across_resume_positions() {
        let token = [1u8; 32];
        // Build a stream that claims start=CHUNK but whose single chunk was
        // sealed for channel offset 0 -> AAD mismatch must be rejected.
        let (mut w, mut r) = duplex(64 * 1024);
        let bad = tetherly_crypto::aead_seal(&token, &counter_nonce(1), &aad_for("tr_a", 0), b"xy")
            .unwrap();
        tokio::spawn(async move {
            w.write_all(&FILE_MAGIC_V2).await.unwrap();
            write_len_prefixed(&mut w, b"tr_a").await.unwrap();
            write_len_prefixed(&mut w, &(CHUNK as u64 + 2).to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &(CHUNK as u64).to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &bad).await.unwrap();
        });
        let mut out = vec![0u8; CHUNK];
        let err = recv_chunks_into(&mut r, &token, "tr_a", u64::MAX, &mut out, |_, _| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Crypto(_)));
    }

    #[test]
    fn resumable_offset_truncates_partial_tail() {
        let dir = std::env::temp_dir().join(format!("tfl_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("x.part");
        std::fs::write(&p, vec![0u8; CHUNK + 5]).unwrap();
        let off = resumable_offset(&p, CHUNK as u64).unwrap();
        assert_eq!(off, CHUNK as u64);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), CHUNK as u64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn truncated_stream_is_an_error_not_a_silent_short_file() {
        // A body that ends before `total` bytes must fail: the caller sha256s
        // only on Ok, so a short read must never look like success.
        let token = [5u8; 32];
        let total = CHUNK as u64 + 10;
        let (mut w, mut r) = duplex(8 * CHUNK);
        // Write a valid header promising `total` bytes, then close with no chunks.
        tokio::spawn(async move {
            w.write_all(&FILE_MAGIC_V2).await.unwrap();
            write_len_prefixed(&mut w, b"tr_t").await.unwrap();
            write_len_prefixed(&mut w, &total.to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &0u64.to_be_bytes())
                .await
                .unwrap();
            // drop w -> EOF
        });
        let mut out = Vec::new();
        let err = recv_chunks_into(&mut r, &token, "tr_t", u64::MAX, &mut out, |_, _| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Io(_)), "{err:?}");
    }

    #[tokio::test]
    async fn resume_start_must_match_the_preloaded_length() {
        // Claims start=0 (so out must be empty) but the caller preloaded bytes:
        // the guard must reject rather than append at the wrong channel offset.
        let token = [6u8; 32];
        let (mut w, mut r) = duplex(8 * CHUNK);
        let send = send_chunks_from(&mut w, &token, "tr_m", CHUNK as u64 * 2, 0, &[0u8; 16]);
        let mut out = vec![9u8; 32]; // not a valid TFL2 start=0 receiver state
        let recv = recv_chunks_into(&mut r, &token, "tr_m", u64::MAX, &mut out, |_, _| Ok(()));
        let (s, rv) = tokio::join!(send, recv);
        s.unwrap();
        assert!(matches!(rv, Err(NetError::Handshake)), "{rv:?}");
    }

    #[tokio::test]
    async fn a_declared_size_over_the_cap_is_refused_on_the_header_alone() {
        // The channel header is unauthenticated, so a peer may claim any `total`.
        // The cap must fire before a single chunk is read or a byte is buffered.
        let token = [2u8; 32];
        let (mut w, mut r) = duplex(64 * 1024);
        tokio::spawn(async move {
            w.write_all(&FILE_MAGIC_V2).await.unwrap();
            write_len_prefixed(&mut w, b"tr_cap").await.unwrap();
            write_len_prefixed(&mut w, &1025u64.to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &0u64.to_be_bytes())
                .await
                .unwrap();
        });
        let mut out = Vec::new();
        let err = recv_chunks_into(&mut r, &token, "tr_cap", 1024, &mut out, |_, _| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::TooLarge), "{err:?}");
        assert!(out.is_empty());
    }

    #[tokio::test]
    async fn tfl1_legacy_header_is_read_as_start_zero() {
        // The pre-resume format must still decode (treated as start=0) so an old
        // sender is not silently dropped.
        let token = [8u8; 32];
        let payload = vec![3u8; 100];
        let (mut w, mut r) = duplex(64 * 1024);
        let p = payload.clone();
        tokio::spawn(async move {
            w.write_all(&FILE_MAGIC).await.unwrap();
            write_len_prefixed(&mut w, b"tr_legacy").await.unwrap();
            write_len_prefixed(&mut w, &(p.len() as u64).to_be_bytes())
                .await
                .unwrap();
            let ct = aead_seal(&token, &counter_nonce(1), &aad_for("tr_legacy", 0), &p).unwrap();
            write_len_prefixed(&mut w, &ct).await.unwrap();
        });
        let mut out = Vec::new();
        recv_chunks_into(&mut r, &token, "tr_legacy", u64::MAX, &mut out, |_, _| {
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(out, payload);
    }

    #[tokio::test]
    async fn streaming_roundtrip_with_sink_and_incremental_hasher() {
        let token = [11u8; 32];
        let total = 3 * CHUNK + 777;
        let payload: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let expected_sha = hex_sha256(&payload);

        let (mut w, mut r) = duplex(8 * CHUNK);
        let mut source_cursor = std::io::Cursor::new(payload.clone());
        let send_handle = tokio::spawn(async move {
            send_stream_from(
                &mut source_cursor,
                &mut w,
                &token,
                "tr_stream",
                total as u64,
                0,
            )
            .await
        });

        let (read_hdr, total_wire, start_wire) = read_header(&mut r).await.unwrap();
        assert_eq!(read_hdr, "tr_stream");
        assert_eq!(total_wire, total as u64);
        assert_eq!(start_wire, 0);

        let mut sink_buf = Vec::new();
        let mut cursor_writer = std::io::Cursor::new(&mut sink_buf);
        let hasher = tetherly_core::IncrementalSha256::new();
        let mut chunks_count = 0;
        let recv = recv_chunks_to_sink(
            &mut r,
            &mut cursor_writer,
            &token,
            "tr_stream",
            total_wire,
            start_wire,
            u64::MAX,
            hasher,
            |_offset, _len| {
                chunks_count += 1;
                Ok(())
            },
        );

        let (s_res, r_res) = tokio::join!(send_handle, recv);
        s_res.unwrap().unwrap();
        let digest_bytes = r_res.unwrap();
        assert_eq!(tetherly_core::hex_lower(&digest_bytes), expected_sha);
        assert_eq!(sink_buf, payload);
        assert_eq!(chunks_count, 4); // 3 full chunks + 1 partial chunk
    }

    #[tokio::test]
    async fn streaming_resume_from_chunk_boundary() {
        let token = [12u8; 32];
        let total = 2 * CHUNK + 100;
        let payload: Vec<u8> = (0..total).map(|i| (i % 239) as u8).collect();
        let expected_sha = hex_sha256(&payload);

        let start = CHUNK as u64;
        let tail_bytes = payload[start as usize..].to_vec();
        let (mut w, mut r) = duplex(8 * CHUNK);
        let mut source_cursor = std::io::Cursor::new(tail_bytes);
        let send_handle = tokio::spawn(async move {
            send_stream_from(
                &mut source_cursor,
                &mut w,
                &token,
                "tr_res_st",
                total as u64,
                start,
            )
            .await
        });

        let (read_hdr, total_wire, start_wire) = read_header(&mut r).await.unwrap();
        assert_eq!(read_hdr, "tr_res_st");
        assert_eq!(total_wire, total as u64);
        assert_eq!(start_wire, start);

        let mut sink_buf = payload[..start as usize].to_vec();
        let mut cursor_writer = std::io::Cursor::new(&mut sink_buf);
        cursor_writer.set_position(start);

        let mut hasher = tetherly_core::IncrementalSha256::new();
        hasher.update(&payload[..start as usize]);

        let recv = recv_chunks_to_sink(
            &mut r,
            &mut cursor_writer,
            &token,
            "tr_res_st",
            total_wire,
            start_wire,
            u64::MAX,
            hasher,
            |_offset, _len| Ok(()),
        );

        let (s_res, r_res) = tokio::join!(send_handle, recv);
        s_res.unwrap().unwrap();
        let digest_bytes = r_res.unwrap();
        assert_eq!(tetherly_core::hex_lower(&digest_bytes), expected_sha);
        assert_eq!(sink_buf, payload);
    }

    #[tokio::test]
    async fn streaming_send_with_progress_reports_accurate_offsets() {
        let token = [7u8; 32];
        let total = 2 * CHUNK + 500;
        let payload: Vec<u8> = vec![42u8; total];
        let (mut w, mut r) = duplex(8 * CHUNK);
        let mut source_cursor = std::io::Cursor::new(payload);

        let progress_chunks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let pc = progress_chunks.clone();

        let send_handle = tokio::spawn(async move {
            send_stream_from_with_progress(
                &mut source_cursor,
                &mut w,
                &token,
                "tr_prog",
                total as u64,
                0,
                |offset, len| {
                    pc.lock().unwrap().push((offset, len));
                    Ok(())
                },
            )
            .await
        });

        let (read_hdr, total_wire, start_wire) = read_header(&mut r).await.unwrap();
        assert_eq!(read_hdr, "tr_prog");
        assert_eq!(total_wire, total as u64);
        assert_eq!(start_wire, 0);

        let mut sink_buf = Vec::new();
        let mut cursor_writer = std::io::Cursor::new(&mut sink_buf);
        let hasher = tetherly_core::IncrementalSha256::new();
        let recv = recv_chunks_to_sink(
            &mut r,
            &mut cursor_writer,
            &token,
            "tr_prog",
            total_wire,
            start_wire,
            u64::MAX,
            hasher,
            |_offset, _len| Ok(()),
        );

        let (s_res, r_res) = tokio::join!(send_handle, recv);
        s_res.unwrap().unwrap();
        r_res.unwrap();

        let recorded = progress_chunks.lock().unwrap().clone();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0], (0, CHUNK));
        assert_eq!(recorded[1], (CHUNK as u64, CHUNK));
        assert_eq!(recorded[2], (2 * CHUNK as u64, 500));
    }

    /// v0.4.1: a streamed send ends with a sealed digest record the receiver
    /// reads after the data; it is bound to the transfer and cannot be
    /// replaced by a data chunk.
    #[tokio::test]
    async fn digest_trailer_follows_the_stream() {
        let token = [5u8; 32];
        let payload = vec![9u8; CHUNK + 1234];
        let digest = parse_sha256_hex(&hex_sha256(&payload)).unwrap();
        let (mut a, mut b) = duplex(512 * 1024);
        let send = async {
            let mut src = &payload[..];
            send_stream_from(&mut src, &mut a, &token, "tr_s", payload.len() as u64, 0).await?;
            send_digest_trailer(&mut a, &token, "tr_s", &digest).await
        };
        let recv = async {
            let mut sink = Vec::new();
            let (id, total, start) = read_header(&mut b).await?;
            assert_eq!(
                (id.as_str(), total, start),
                ("tr_s", payload.len() as u64, 0)
            );
            let got = recv_chunks_to_sink(
                &mut b,
                &mut sink,
                &token,
                "tr_s",
                total,
                0,
                u64::MAX,
                tetherly_core::IncrementalSha256::new(),
                |_, _| Ok(()),
            )
            .await?;
            let trailer = recv_digest_trailer(&mut b, &token, "tr_s").await?;
            Ok::<_, NetError>((sink, got, trailer))
        };
        let (sent, recvd) = tokio::join!(send, recv);
        sent.unwrap();
        let (sink, got, trailer) = recvd.unwrap();
        assert_eq!(sink, payload);
        assert_eq!(got, digest);
        assert_eq!(trailer, digest);
    }

    #[tokio::test]
    async fn digest_trailer_rejects_other_transfers_and_data_chunks() {
        let token = [5u8; 32];
        let digest = [7u8; 32];
        let (mut a, mut b) = duplex(4096);
        send_digest_trailer(&mut a, &token, "tr_a", &digest)
            .await
            .unwrap();
        assert!(recv_digest_trailer(&mut b, &token, "tr_b").await.is_err());

        // A data chunk at the matching position is not a trailer either.
        let (mut a, mut b) = duplex(4096);
        let ct = aead_seal(&token, &counter_nonce(1), &aad_for("tr_a", 0), &digest).unwrap();
        timed_write_len_prefixed(&mut a, &ct, FILE_CHUNK_TIMEOUT)
            .await
            .unwrap();
        assert!(recv_digest_trailer(&mut b, &token, "tr_a").await.is_err());
    }

    #[tokio::test]
    async fn empty_chunk_and_short_non_final_chunk_are_rejected() {
        let token = [4u8; 32];

        // 1. Empty chunk (chunk_len == 0) must be rejected so counter/offset cannot stall.
        let (mut w, mut r) = duplex(64 * 1024);
        let empty_ct = aead_seal(&token, &counter_nonce(1), &aad_for("tr_z", 0), b"").unwrap();
        tokio::spawn(async move {
            w.write_all(&FILE_MAGIC_V2).await.unwrap();
            write_len_prefixed(&mut w, b"tr_z").await.unwrap();
            write_len_prefixed(&mut w, &10u64.to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &0u64.to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &empty_ct).await.unwrap();
        });
        let mut out = Vec::new();
        let err = recv_chunks_into(&mut r, &token, "tr_z", u64::MAX, &mut out, |_, _| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Handshake), "{err:?}");

        // 2. Short non-final chunk (chunk_len != CHUNK while next < total) must be rejected.
        let (mut w, mut r) = duplex(64 * 1024);
        let short_ct = aead_seal(&token, &counter_nonce(1), &aad_for("tr_s", 0), b"short").unwrap();
        tokio::spawn(async move {
            w.write_all(&FILE_MAGIC_V2).await.unwrap();
            write_len_prefixed(&mut w, b"tr_s").await.unwrap();
            write_len_prefixed(&mut w, &(CHUNK as u64 + 5).to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &0u64.to_be_bytes())
                .await
                .unwrap();
            write_len_prefixed(&mut w, &short_ct).await.unwrap();
        });
        let mut out = Vec::new();
        let err = recv_chunks_into(&mut r, &token, "tr_s", u64::MAX, &mut out, |_, _| Ok(()))
            .await
            .unwrap_err();
        assert!(matches!(err, NetError::Handshake), "{err:?}");
    }
}
