//! Tells how much of a connection's output has reached its transport.
//!
//! `agent-client-protocol` queues outgoing messages without a limit, and a notification counts as sent once it is queued.
//! A producer that sends thousands of them would leave the whole lot in that queue, so it waits here for the lines to be written instead.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use futures::AsyncWrite;
use tokio::sync::watch;

/// An [`AsyncWrite`] that counts the `\n`-terminated messages written through it.
pub struct LineCountingWriter<W> {
    writer: W,
    lines: watch::Sender<u64>,
}

impl<W> LineCountingWriter<W> {
    /// The receiver holds the number of lines written so far, and closes with the writer.
    pub fn new(writer: W) -> (Self, watch::Receiver<u64>) {
        let (lines, written) = watch::channel(0);
        (Self { writer, lines }, written)
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for LineCountingWriter<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = std::task::ready!(Pin::new(&mut self.writer).poll_write(cx, buf))?;
        let lines = buf.iter().take(written).filter(|b| **b == b'\n').count() as u64;
        if lines > 0 {
            self.lines.send_modify(|total| *total += lines);
        }
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.writer).poll_close(cx)
    }
}

#[cfg(test)]
mod tests {
    use futures::AsyncWriteExt as _;

    use super::*;

    /// A replay stays a bounded distance ahead of the client by this count, so a line still waiting for the client must not be in it.
    #[tokio::test]
    async fn a_line_counts_once_the_transport_took_all_of_it() {
        let (reader, transport) = tokio::io::duplex(4);
        let (mut writer, written) = LineCountingWriter::new(TokioWriter(transport));
        writer.write_all(b"ab\n").await.unwrap();
        assert_eq!(*written.borrow(), 1);

        let mut blocked = Box::pin(writer.write_all(b"cdef\n"));
        assert!(futures::poll!(blocked.as_mut()).is_pending());
        assert_eq!(*written.borrow(), 1, "nobody has read the second line");

        let drain = tokio::spawn(async move {
            let mut reader = reader;
            tokio::io::copy(&mut reader, &mut tokio::io::sink()).await
        });
        blocked.await.unwrap();
        assert_eq!(*written.borrow(), 2);

        drop(writer);
        assert!(written.has_changed().is_err(), "waiters see the end");
        drain.await.unwrap().unwrap();
    }

    struct TokioWriter(tokio::io::DuplexStream);

    impl AsyncWrite for TokioWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            tokio::io::AsyncWrite::poll_write(Pin::new(&mut self.0), cx, buf)
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            tokio::io::AsyncWrite::poll_flush(Pin::new(&mut self.0), cx)
        }

        fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            tokio::io::AsyncWrite::poll_shutdown(Pin::new(&mut self.0), cx)
        }
    }
}
