use std::{
    collections::VecDeque,
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use bytes::{Buf, BufMut, Bytes, BytesMut};
use spate_udp::{Connection, Endpoint, RecvStream, SendStream, Stream};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    sync::watch,
};

use super::{Mode, SpateConfig};

type Flush = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

const STACK_PROBE_SIZE: usize = 2048;
pub(super) const READ_OUT_BUDGET: usize = 64 * 1024;
pub(super) const READ_PEER_RAW_BUDGET: usize = 64 * 1024;
const IDLE_BUFFER_SHRINK_THRESHOLD: usize = 64 * 1024;
const OUT_QUEUE_SHRINK_THRESHOLD: usize = 64;

pub(crate) fn shrink_idle_buffer(buffer: &mut BytesMut) {
    if buffer.is_empty() && buffer.capacity() > IDLE_BUFFER_SHRINK_THRESHOLD {
        *buffer = BytesMut::new();
    }
}

pub(super) struct OutQueue {
    frames: VecDeque<Bytes>,
    bytes: usize,
}

impl OutQueue {
    pub(super) fn new() -> Self {
        Self {
            frames: VecDeque::new(),
            bytes: 0,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.bytes == 0
    }

    pub(super) fn len(&self) -> usize {
        self.bytes
    }

    pub(super) fn push(&mut self, frame: Bytes) {
        self.bytes += frame.len();
        self.frames.push_back(frame);
    }

    pub(super) fn clear(&mut self) {
        self.frames.clear();
        self.bytes = 0;
        if self.frames.capacity() > OUT_QUEUE_SHRINK_THRESHOLD {
            self.frames = VecDeque::new();
        }
    }

    pub(super) fn copy_to(&mut self, buf: &mut ReadBuf<'_>) {
        while buf.remaining() > 0 {
            let Some(front) = self.frames.front_mut() else {
                break;
            };
            let copied = buf.remaining().min(front.len());
            buf.put_slice(&front[..copied]);
            front.advance(copied);
            self.bytes -= copied;
            if front.is_empty() {
                self.frames.pop_front();
            }
        }
        if self.frames.is_empty() && self.frames.capacity() > OUT_QUEUE_SHRINK_THRESHOLD {
            self.frames = VecDeque::new();
        }
    }
}

/// Reads from `stream` into `buffer` without a persistent heap scratch buffer.
///
/// - Completely idle peers (`capacity() == 0`) probe via a small synchronous stack buffer so
///   unused streams hold zero heap memory.
/// - Active peers reclaim their existing `BytesMut` slab in place via `try_reclaim` before
///   reading directly into spare capacity, avoiding both `scratch` copies and per-frame reallocs.
pub(super) fn poll_read_into_buffer<S: AsyncRead + Unpin>(
    cx: &mut Context<'_>,
    stream: &mut S,
    buffer: &mut BytesMut,
    max_bytes: usize,
) -> Poll<io::Result<usize>> {
    let probe_limit = STACK_PROBE_SIZE.min(max_bytes);
    if buffer.is_empty() && buffer.capacity() > 0 {
        // Expose any oversized underlying slab (> 64 KiB) freed after `split_to` so
        // `shrink_idle_buffer` can release it; otherwise reclaim small slabs in place.
        if buffer.try_reclaim(IDLE_BUFFER_SHRINK_THRESHOLD + 1) {
            shrink_idle_buffer(buffer);
        } else {
            let _ = buffer.try_reclaim(max_bytes);
        }
    }
    if buffer.is_empty() && buffer.capacity() == 0 {
        let mut stack = [0u8; STACK_PROBE_SIZE];
        let mut read_buf = ReadBuf::new(&mut stack[..probe_limit]);
        return match Pin::new(&mut *stream).poll_read(cx, &mut read_buf) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Ready(Ok(())) => {
                let filled = read_buf.filled();
                if !filled.is_empty() {
                    let initial_cap = if filled.len() == probe_limit {
                        max_bytes.max(filled.len())
                    } else {
                        filled.len()
                    };
                    buffer.reserve(initial_cap);
                    buffer.extend_from_slice(filled);
                }
                Poll::Ready(Ok(filled.len()))
            },
        };
    }
    if buffer.capacity() - buffer.len() < probe_limit {
        buffer.reserve(max_bytes);
    }
    let mut limited = (&mut *buffer).limit(max_bytes);
    let mut fut = std::pin::pin!(stream.read_buf(&mut limited));
    fut.as_mut().poll(cx)
}

pub(crate) struct SpateStream {
    flush: Option<Flush>,
    shutdown_flush: Option<Flush>,
    stream: Stream,
    connection: Connection,
    _endpoint: Option<Endpoint>,
    completion: watch::Sender<()>,
    flush_timeout: Option<Duration>,
    shutdown_done: bool,
    single_fin_sent: bool,
}

impl SpateStream {
    fn new(
        stream: Stream,
        connection: Connection,
        endpoint: Option<Endpoint>,
        config: &SpateConfig,
    ) -> Self {
        Self {
            flush: None,
            shutdown_flush: None,
            stream,
            connection,
            _endpoint: endpoint,
            completion: watch::channel(()).0,
            flush_timeout: config.flush_timeout,
            shutdown_done: false,
            single_fin_sent: false,
        }
    }

    #[cfg(feature = "server")]
    pub(crate) async fn accept(
        connection: Connection,
        config: &SpateConfig,
        mode: Mode,
    ) -> io::Result<Self> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let Some(mut stream) = connection.accept_stream().await else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Spate connection closed before stream",
            ));
        };
        if stream.stream_id() != config.stream_id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected Spate stream id",
            ));
        }
        let expected = mode.hello();
        let mut hello = vec![0; expected.len()];
        stream.read_exact(&mut hello).await?;
        if hello.as_slice() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Spate HELLO",
            ));
        }
        stream.write_all(expected).await?;
        if matches!(mode, Mode::Tls) {
            stream.write_all(super::TLS_READY).await?;
        }
        connection.flush().await?;
        Ok(Self::new(stream, connection, None, config))
    }

    #[cfg(feature = "client")]
    pub(crate) async fn connect(
        peer: SocketAddr,
        config: &SpateConfig,
        mode: Mode,
    ) -> io::Result<Self> {
        use std::{
            collections::hash_map::RandomState,
            hash::{BuildHasher, Hasher},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let bind = if peer.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        let endpoint =
            Endpoint::bind_with_config(bind, config.effective_endpoint_config(mode)).await?;
        let cid = {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(u128::from(endpoint.local_addr()?.port()));
            hasher.finish().max(1)
        };
        let connection = endpoint.connect(peer, cid).await?;
        let mut stream = connection.open_stream(config.stream_id).await?;
        let expected = mode.hello();
        stream.write_all(expected).await?;
        connection.flush().await?;
        let mut echo = vec![0; expected.len()];
        stream.read_exact(&mut echo).await?;
        if echo.as_slice() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Spate HELLO echo",
            ));
        }
        if matches!(mode, Mode::Tls) {
            let mut ready = vec![0; super::TLS_READY.len()];
            stream.read_exact(&mut ready).await?;
            if ready.as_slice() != super::TLS_READY {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Spate TLS server readiness",
                ));
            }
        }
        Ok(Self::new(stream, connection, Some(endpoint), config))
    }

    #[cfg(feature = "server")]
    pub(crate) fn completion(&self) -> watch::Receiver<()> {
        self.completion.subscribe()
    }

    /// Splits a single-stream `SpateStream` into lock-free read and write halves
    /// using `spate_udp::Stream::into_split`, avoiding `tokio::io::split` `BiLock`
    /// contention on full-duplex traffic.
    pub(crate) fn into_split_single(self) -> (SpateSingleReadHalf, SpateSingleWriteHalf) {
        let Self {
            flush: _,
            shutdown_flush,
            stream,
            connection,
            _endpoint,
            completion,
            flush_timeout,
            shutdown_done,
            single_fin_sent,
        } = self;
        let (recv, send) = stream.into_split();
        let shared = Arc::new(SpateSingleShared {
            connection,
            _endpoint,
            _completion: completion,
        });
        (
            SpateSingleReadHalf {
                recv,
                _shared: Arc::clone(&shared),
            },
            SpateSingleWriteHalf {
                shutdown_flush,
                send,
                shared,
                flush_timeout,
                shutdown_done,
                single_fin_sent,
            },
        )
    }

    pub(crate) fn flush_future(connection: &Connection, timeout: Option<Duration>) -> Flush {
        let connection = connection.clone();
        Box::pin(async move {
            match timeout {
                Some(duration) => match tokio::time::timeout(duration, connection.flush()).await {
                    Ok(result) => result,
                    Err(_) => Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "Spate flush timed out",
                    )),
                },
                None => connection.flush().await,
            }
        })
    }
}

impl AsyncRead for SpateStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, buf)
    }
}

impl crate::infrastructure::tcp::stream::FlushToTransport for Stream {
    fn poll_flush_buffered(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

impl crate::infrastructure::tcp::stream::FlushToTransport for SpateStream {
    fn poll_flush_buffered(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for SpateStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.stream).poll_write(cx, buf);
        if matches!(result, Poll::Ready(Ok(written)) if written > 0) {
            this.flush = None;
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.flush.is_none() {
            this.flush = Some(Self::flush_future(&this.connection, this.flush_timeout));
        }
        let result = this.flush.as_mut().unwrap().as_mut().poll(cx);
        if result.is_ready() {
            this.flush = None;
        }
        result
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.shutdown_done {
            return Poll::Ready(Ok(()));
        }
        if !this.single_fin_sent {
            std::task::ready!(Pin::new(&mut this.stream).poll_shutdown(cx))?;
            this.single_fin_sent = true;
        }
        this.flush = None;
        if this.shutdown_flush.is_none() {
            this.shutdown_flush = Some(Self::flush_future(&this.connection, this.flush_timeout));
        }
        let result = this.shutdown_flush.as_mut().unwrap().as_mut().poll(cx);
        if result.is_ready() {
            this.shutdown_flush = None;
            if matches!(result, Poll::Ready(Ok(()))) {
                this.shutdown_done = true;
            }
        }
        result
    }
}

struct SpateSingleShared {
    // Field order ensures connection/endpoint drop before the completion watch closes.
    connection: Connection,
    _endpoint: Option<Endpoint>,
    _completion: watch::Sender<()>,
}

/// Lock-free read half of a single-stream [`SpateStream`].
pub(crate) struct SpateSingleReadHalf {
    // Field order ensures the stream half drops before the shared connection/completion.
    recv: RecvStream,
    _shared: Arc<SpateSingleShared>,
}

impl AsyncRead for SpateSingleReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().recv).poll_read(cx, buf)
    }
}

/// Lock-free write half of a single-stream [`SpateStream`].
pub(crate) struct SpateSingleWriteHalf {
    // Field order ensures flush futures and send stream drop before shared connection/completion.
    shutdown_flush: Option<Flush>,
    send: SendStream,
    shared: Arc<SpateSingleShared>,
    flush_timeout: Option<Duration>,
    shutdown_done: bool,
    single_fin_sent: bool,
}

impl AsyncWrite for SpateSingleWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().send).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // Matches `LynnStream::Spate`'s buffered flush semantics: single-stream writes
        // enqueue directly into Spate's outbound stream queue without waiting for peer ACK.
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.shutdown_done {
            return Poll::Ready(Ok(()));
        }
        if !this.single_fin_sent {
            std::task::ready!(Pin::new(&mut this.send).poll_shutdown(cx))?;
            this.single_fin_sent = true;
        }
        if this.shutdown_flush.is_none() {
            this.shutdown_flush = Some(SpateStream::flush_future(
                &this.shared.connection,
                this.flush_timeout,
            ));
        }
        let result = this.shutdown_flush.as_mut().unwrap().as_mut().poll(cx);
        if result.is_ready() {
            this.shutdown_flush = None;
            if matches!(result, Poll::Ready(Ok(()))) {
                this.shutdown_done = true;
            }
        }
        result
    }
}
