// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::error::NetError;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::tcp::OwnedReadHalf;

pub const MAX_OUTER: usize = 256 * 1024 + 32;

/// Post-handshake wire tag: the body is a Noise transport ciphertext of one
/// inner frame.
pub const TAG_DATA: u8 = 0x01;
/// Post-handshake wire tag: the body is one Noise handshake message of an
/// in-band rekey. Both peers run the same framing, so the tag needs no
/// negotiation.
pub const TAG_REKEY: u8 = 0x02;

pub async fn write_len_prefixed<W: AsyncWrite + Unpin>(
    w: &mut W,
    payload: &[u8],
) -> Result<(), NetError> {
    if payload.len() > MAX_OUTER {
        return Err(NetError::TooLarge);
    }
    w.write_all(&(payload.len() as u32).to_be_bytes()).await?;
    w.write_all(payload).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_len_prefixed<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>, NetError> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_OUTER {
        return Err(NetError::TooLarge);
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Write `tag | u32 len | body`. The single tag byte lets the reader tell a
/// transport frame from a rekey handshake message without decrypting first (a
/// decrypt failure cannot be distinguished from a handshake message).
pub async fn write_tagged<W: AsyncWrite + Unpin>(
    w: &mut W,
    tag: u8,
    body: &[u8],
) -> Result<(), NetError> {
    if body.len() > MAX_OUTER {
        return Err(NetError::TooLarge);
    }
    let len_bytes = (body.len() as u32).to_be_bytes();
    if body.len() <= 1024 {
        let mut buf = [0u8; 5 + 1024];
        buf[0] = tag;
        buf[1..5].copy_from_slice(&len_bytes);
        buf[5..5 + body.len()].copy_from_slice(body);
        w.write_all(&buf[..5 + body.len()]).await?;
    } else {
        let hdr = [tag, len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]];
        w.write_all(&hdr).await?;
        w.write_all(body).await?;
    }
    w.flush().await?;
    Ok(())
}

/// Read half used by a Tetherly session.
#[doc(hidden)]
pub trait SessionRead: AsyncRead + Unpin + Send {
    /// Read only bytes that are already available without waiting.
    fn try_read_nonblocking(&mut self, dst: &mut [u8]) -> io::Result<usize>;
}

impl SessionRead for OwnedReadHalf {
    fn try_read_nonblocking(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.try_read(dst)
    }
}

impl SessionRead for Box<dyn SessionRead> {
    fn try_read_nonblocking(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        self.as_mut().try_read_nonblocking(dst)
    }
}

impl<R> SessionRead for tokio::io::ReadHalf<R>
where
    R: AsyncRead + AsyncWrite + Unpin + Send,
{
    fn try_read_nonblocking(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let mut cx = Context::from_waker(futures_task::noop_waker_ref());
        let mut read_buf = ReadBuf::new(dst);
        match Pin::new(self).poll_read(&mut cx, &mut read_buf) {
            Poll::Ready(Ok(())) => Ok(read_buf.filled().len()),
            Poll::Ready(Err(err)) => Err(err),
            Poll::Pending => Err(io::ErrorKind::WouldBlock.into()),
        }
    }
}

/// Buffered reader over a session read half supporting both `AsyncRead` and
/// non-blocking draining for inbound frame coalescing without losing bytes
/// across `select!` cancellations.
pub struct BufferedTcpReader {
    inner: Box<dyn SessionRead>,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
}

impl BufferedTcpReader {
    pub fn with_capacity<R: SessionRead + 'static>(capacity: usize, inner: R) -> Self {
        Self {
            inner: Box::new(inner),
            buf: vec![0u8; capacity.max(1024)],
            pos: 0,
            len: 0,
        }
    }

    fn fill_nonblocking(&mut self) -> Result<usize, NetError> {
        if self.pos < self.len {
            return Ok(self.len - self.pos);
        }
        self.pos = 0;
        self.len = 0;
        match self.inner.try_read_nonblocking(&mut self.buf) {
            Ok(n) => {
                self.len = n;
                Ok(n)
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    fn peek_byte_nonblocking(&mut self) -> Result<Option<u8>, NetError> {
        if self.pos < self.len {
            return Ok(Some(self.buf[self.pos]));
        }
        if self.fill_nonblocking()? > 0 {
            Ok(Some(self.buf[self.pos]))
        } else {
            Ok(None)
        }
    }

    fn read_slice_nonblocking(&mut self, dst: &mut [u8]) -> Result<usize, NetError> {
        let mut copied = 0;
        while copied < dst.len() {
            if self.pos == self.len && self.fill_nonblocking()? == 0 {
                break;
            }
            let avail = self.len - self.pos;
            let take = avail.min(dst.len() - copied);
            dst[copied..copied + take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            if self.pos == self.len {
                self.pos = 0;
                self.len = 0;
            }
            copied += take;
        }
        Ok(copied)
    }
}

impl AsyncRead for BufferedTcpReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let me = &mut *self;
        if me.pos < me.len {
            let n = (me.len - me.pos).min(dst.remaining());
            dst.put_slice(&me.buf[me.pos..me.pos + n]);
            me.pos += n;
            if me.pos == me.len {
                me.pos = 0;
                me.len = 0;
            }
            return Poll::Ready(Ok(()));
        }
        if dst.remaining() >= me.buf.len() {
            return Pin::new(&mut me.inner).poll_read(cx, dst);
        }
        let mut read_buf = ReadBuf::new(&mut me.buf);
        match Pin::new(&mut me.inner).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                let filled = read_buf.filled().len();
                if filled == 0 {
                    return Poll::Ready(Ok(()));
                }
                let n = filled.min(dst.remaining());
                dst.put_slice(&me.buf[..n]);
                if n < filled {
                    me.pos = n;
                    me.len = filled;
                }
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

/// A cancellation-safe reader for tagged messages (`tag | u32 len | body`).
///
/// Because `read_exact` loses in-flight bytes when dropped inside a `tokio::select!`
/// branch, [`TaggedReader`] maintains partially read header and body buffers across
/// future cancellations.
#[derive(Debug, Default)]
pub struct TaggedReader {
    header_buf: [u8; 5],
    header_read: usize,
    body_buf: Vec<u8>,
    body_read: usize,
    body_allocated: bool,
}

impl TaggedReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Non-blockingly read the next `TAG_DATA` message if complete bytes are
    /// already available in the user-space buffer or kernel socket queue.
    ///
    /// Returns `Ok(None)` on empty/incomplete reads or when the next frame is
    /// not `TAG_DATA` (leaving non-data tags such as `TAG_REKEY` unconsumed so
    /// the caller's async `read_tagged` path drives rekeying).
    pub fn try_read_tagged_data(
        &mut self,
        r: &mut BufferedTcpReader,
    ) -> Result<Option<Vec<u8>>, NetError> {
        if self.header_read == 0 {
            let Some(tag) = r.peek_byte_nonblocking()? else {
                return Ok(None);
            };
            if tag != TAG_DATA {
                return Ok(None);
            }
        } else if self.header_buf[0] != TAG_DATA {
            return Ok(None);
        }

        while self.header_read < 5 {
            let n = r.read_slice_nonblocking(&mut self.header_buf[self.header_read..5])?;
            if n == 0 {
                return Ok(None);
            }
            self.header_read += n;
        }

        if !self.body_allocated {
            let len = u32::from_be_bytes(
                self.header_buf[1..5]
                    .try_into()
                    .expect("header_buf slice is 4 bytes"),
            ) as usize;
            if len > MAX_OUTER {
                return Err(NetError::TooLarge);
            }
            self.body_buf = vec![0u8; len];
            self.body_read = 0;
            self.body_allocated = true;
        }

        while self.body_read < self.body_buf.len() {
            let n = r.read_slice_nonblocking(&mut self.body_buf[self.body_read..])?;
            if n == 0 {
                return Ok(None);
            }
            self.body_read += n;
        }

        let body = std::mem::take(&mut self.body_buf);
        self.header_read = 0;
        self.body_read = 0;
        self.body_allocated = false;
        Ok(Some(body))
    }

    /// Read the next tagged message, resuming from any previously read partial bytes.
    pub async fn read_tagged<R: AsyncRead + Unpin>(
        &mut self,
        r: &mut R,
    ) -> Result<(u8, Vec<u8>), NetError> {
        while self.header_read < 5 {
            let n = r.read(&mut self.header_buf[self.header_read..5]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "stream closed during header",
                )
                .into());
            }
            self.header_read += n;
        }

        if !self.body_allocated {
            let len = u32::from_be_bytes(
                self.header_buf[1..5]
                    .try_into()
                    .expect("header_buf slice is 4 bytes"),
            ) as usize;
            if len > MAX_OUTER {
                return Err(NetError::TooLarge);
            }
            self.body_buf = vec![0u8; len];
            self.body_read = 0;
            self.body_allocated = true;
        }

        while self.body_read < self.body_buf.len() {
            let n = r.read(&mut self.body_buf[self.body_read..]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "stream closed during body",
                )
                .into());
            }
            self.body_read += n;
        }

        let tag = self.header_buf[0];
        let body = std::mem::take(&mut self.body_buf);
        self.header_read = 0;
        self.body_read = 0;
        self.body_allocated = false;
        Ok((tag, body))
    }
}

/// Read one tagged message written by [`write_tagged`].
pub async fn read_tagged<R: AsyncRead + Unpin>(r: &mut R) -> Result<(u8, Vec<u8>), NetError> {
    TaggedReader::new().read_tagged(r).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn buffered_reader_preserves_coalesced_frames_for_sync_drain() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let mut wire = Vec::new();
        wire.extend_from_slice(&[TAG_DATA, 0, 0, 0, 3, 1, 2, 3]);
        wire.extend_from_slice(&[TAG_DATA, 0, 0, 0, 2, 4, 5]);
        tx.write_all(&wire).await.unwrap();

        let (rx, _tx) = tokio::io::split(rx);
        let mut buffered = BufferedTcpReader::with_capacity(64, rx);
        let mut tagged = TaggedReader::new();

        assert_eq!(
            tagged.read_tagged(&mut buffered).await.unwrap(),
            (TAG_DATA, vec![1, 2, 3])
        );
        assert_eq!(
            tagged.try_read_tagged_data(&mut buffered).unwrap(),
            Some(vec![4, 5])
        );
        assert!(tagged
            .try_read_tagged_data(&mut buffered)
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn buffered_reader_keeps_partial_header_across_cancelled_read() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let (rx, _tx) = tokio::io::split(rx);
        let mut buffered = BufferedTcpReader::with_capacity(64, rx);
        let mut tagged = TaggedReader::new();

        tx.write_all(&[TAG_DATA, 0, 0]).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), tagged.read_tagged(&mut buffered))
                .await
                .is_err()
        );

        tx.write_all(&[0, 2, 7, 8]).await.unwrap();
        assert_eq!(
            tagged.read_tagged(&mut buffered).await.unwrap(),
            (TAG_DATA, vec![7, 8])
        );
    }

    #[tokio::test]
    async fn buffered_reader_keeps_partial_body_across_cancelled_read() {
        let (mut tx, rx) = tokio::io::duplex(64);
        let (rx, _tx) = tokio::io::split(rx);
        let mut buffered = BufferedTcpReader::with_capacity(64, rx);
        let mut tagged = TaggedReader::new();

        tx.write_all(&[TAG_DATA, 0, 0, 0, 3, 7]).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), tagged.read_tagged(&mut buffered))
                .await
                .is_err()
        );

        tx.write_all(&[8, 9]).await.unwrap();
        assert_eq!(
            tagged.read_tagged(&mut buffered).await.unwrap(),
            (TAG_DATA, vec![7, 8, 9])
        );
    }
}
