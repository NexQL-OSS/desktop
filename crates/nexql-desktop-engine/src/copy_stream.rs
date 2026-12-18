//! `COPY` data handed from a producer to `COPY ... FROM STDIN` in pieces, so
//! a big table never sits in memory.
//!
//! The end is said out loud. A producer that fails or is dropped leaves the
//! data without an end, which reads as an error: half of the rows can never
//! be taken for all of them.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};

use bytes::Bytes;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyChunk {
    Data(Bytes),
    /// Everything was sent.
    End,
}

/// Reads the chunks of a channel as one stream of bytes.
pub struct CopyReader {
    rx: mpsc::Receiver<CopyChunk>,
    chunk: Bytes,
    ended: bool,
    lines: Arc<AtomicU64>,
}

impl CopyReader {
    pub fn new(rx: mpsc::Receiver<CopyChunk>) -> Self {
        Self {
            rx,
            chunk: Bytes::new(),
            ended: false,
            lines: Arc::default(),
        }
    }

    /// Counts the lines read so far. In the text format, which escapes line
    /// breaks inside values, that is the number of rows.
    pub fn lines(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.lines)
    }
}

impl AsyncRead for CopyReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        while buf.remaining() > 0 && !this.ended {
            if this.chunk.is_empty() {
                match this.rx.poll_recv(cx) {
                    Poll::Ready(Some(CopyChunk::Data(bytes))) => this.chunk = bytes,
                    Poll::Ready(Some(CopyChunk::End)) => this.ended = true,
                    Poll::Ready(None) if buf.filled().len() > before => break,
                    Poll::Ready(None) => {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "the data stopped before its end",
                        )));
                    }
                    // Give what there is rather than wait for a full buffer.
                    Poll::Pending if buf.filled().len() > before => break,
                    Poll::Pending => return Poll::Pending,
                }
                continue;
            }
            let part = this.chunk.split_to(this.chunk.len().min(buf.remaining()));
            let lines = part.iter().filter(|b| **b == b'\n').count();
            this.lines.fetch_add(lines as u64, Ordering::Relaxed);
            buf.put_slice(&part);
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt as _;

    #[tokio::test]
    async fn chunks_read_as_one_stream_and_count_lines() {
        let (tx, rx) = mpsc::channel(8);
        for part in ["a\tb\nc", "", "\td\n"] {
            tx.send(CopyChunk::Data(Bytes::from_static(part.as_bytes())))
                .await
                .unwrap();
        }
        tx.send(CopyChunk::End).await.unwrap();
        let mut reader = CopyReader::new(rx);
        let lines = reader.lines();
        let mut text = String::new();
        reader.read_to_string(&mut text).await.unwrap();
        assert_eq!(text, "a\tb\nc\td\n");
        assert_eq!(lines.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_producer_that_goes_away_is_an_error_not_an_end() {
        let (tx, rx) = mpsc::channel(8);
        tx.send(CopyChunk::Data(Bytes::from_static(b"1\n")))
            .await
            .unwrap();
        drop(tx);
        let mut out = Vec::new();
        let read = CopyReader::new(rx).read_to_end(&mut out).await;
        assert_eq!(read.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }
}
