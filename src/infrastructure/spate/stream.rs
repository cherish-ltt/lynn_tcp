use std::{
    collections::{BTreeMap, VecDeque},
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
use crate::domain::model::message_validation::{MAX_MESSAGE_SIZE, validate_message_length};

type Flush = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;
type AcceptFuture = Pin<Box<dyn Future<Output = Option<Stream>> + Send>>;
type OpenFuture = Pin<Box<dyn Future<Output = io::Result<Stream>> + Send>>;

const READ_CHUNK_SIZE: usize = 16 * 1024;
const STACK_PROBE_SIZE: usize = 2048;
pub(super) const READ_OUT_BUDGET: usize = 64 * 1024;
pub(super) const READ_PEER_RAW_BUDGET: usize = 64 * 1024;
const IDLE_BUFFER_SHRINK_THRESHOLD: usize = 64 * 1024;
const OUT_QUEUE_SHRINK_THRESHOLD: usize = 64;
const MAX_PENDING_BYTES: usize = MAX_MESSAGE_SIZE + 10 + 64 * 1024;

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

enum Inner {
    Single(Box<Stream>),
    Mux(Box<MuxState>),
}

enum Opening {
    Open { id: u64, future: OpenFuture },
    Accept { id: u64 },
}

enum Dispatch {
    Drained,
    NeedMore,
}

struct MuxPeer {
    stream: Stream,
    buffer: BytesMut,
    read_eof: bool,
    fin_sent: bool,
}

impl MuxPeer {
    fn new(stream: Stream) -> Self {
        Self {
            stream,
            buffer: BytesMut::new(),
            read_eof: false,
            fin_sent: false,
        }
    }
}

struct MuxState {
    streams: BTreeMap<u64, MuxPeer>,
    accept: Option<AcceptFuture>,
    accept_closed: bool,
    opening: Option<Opening>,
    is_server: bool,
    routes: BTreeMap<u16, u64>,
    default_stream_id: u64,
    pending: BytesMut,
    write_offset: usize,
    out: OutQueue,
    last_read: Option<u64>,
}

impl MuxState {
    fn new(initial: Stream, config: &SpateConfig, is_server: bool) -> Self {
        let mut streams = BTreeMap::new();
        streams.insert(config.stream_id, MuxPeer::new(initial));
        Self {
            streams,
            accept: None,
            accept_closed: false,
            opening: None,
            is_server,
            routes: config.stream_routes.clone(),
            default_stream_id: config.stream_id,
            pending: BytesMut::new(),
            write_offset: 0,
            out: OutQueue::new(),
            last_read: None,
        }
    }
}

fn use_mux(config: &SpateConfig) -> bool {
    config.endpoint.max_concurrent_streams > 1
        || config
            .stream_routes
            .values()
            .any(|&id| id != config.stream_id)
}

fn poll_accept(
    cx: &mut Context<'_>,
    connection: &Connection,
    mux: &mut MuxState,
) -> Poll<Option<Stream>> {
    if mux.accept_closed {
        return Poll::Ready(None);
    }
    if mux.accept.is_none() {
        let connection = connection.clone();
        mux.accept = Some(Box::pin(async move { connection.accept_stream().await }));
    }
    let result = mux
        .accept
        .as_mut()
        .expect("accept future is initialized")
        .as_mut()
        .poll(cx);
    if result.is_ready() {
        mux.accept = None;
        if matches!(result, Poll::Ready(None)) {
            mux.accept_closed = true;
        }
    }
    result
}

fn ensure_stream(
    cx: &mut Context<'_>,
    connection: &Connection,
    mux: &mut MuxState,
    id: u64,
) -> Poll<io::Result<()>> {
    loop {
        if mux.streams.contains_key(&id) {
            return Poll::Ready(Ok(()));
        }
        match mux.opening.take() {
            None => {
                // RFC 9000 §2.1: client-initiated stream IDs have bit 0 == 0,
                // server-initiated stream IDs have bit 0 == 1. If the target
                // stream belongs to the remote peer's parity, accept it instead
                // of calling `open_stream(id)` (which would fail with InvalidInput).
                let local_initiator = ((id & 1) == 1) == mux.is_server;
                if local_initiator {
                    let connection = connection.clone();
                    mux.opening = Some(Opening::Open {
                        id,
                        future: Box::pin(async move { connection.open_stream(id).await }),
                    });
                } else {
                    mux.opening = Some(Opening::Accept { id });
                }
            },
            Some(Opening::Open {
                id: opening_id,
                mut future,
            }) => match future.as_mut().poll(cx) {
                Poll::Ready(Ok(stream)) => {
                    mux.streams
                        .entry(opening_id)
                        .or_insert_with(|| MuxPeer::new(stream));
                    if opening_id == id {
                        return Poll::Ready(Ok(()));
                    }
                },
                Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // The peer opened this stream concurrently; it is queued for accept.
                    mux.opening = Some(Opening::Accept { id: opening_id });
                },
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => {
                    mux.opening = Some(Opening::Open {
                        id: opening_id,
                        future,
                    });
                    return Poll::Pending;
                },
            },
            Some(Opening::Accept { id: accepting_id }) => match poll_accept(cx, connection, mux) {
                Poll::Ready(Some(stream)) => {
                    let stream_id = stream.stream_id();
                    mux.streams
                        .entry(stream_id)
                        .or_insert_with(|| MuxPeer::new(stream));
                    if stream_id != accepting_id {
                        mux.opening = Some(Opening::Accept { id: accepting_id });
                    }
                },
                Poll::Ready(None) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "Spate connection closed while opening stream",
                    )));
                },
                Poll::Pending => {
                    mux.opening = Some(Opening::Accept { id: accepting_id });
                    return Poll::Pending;
                },
            },
        }
    }
}

fn dispatch(
    cx: &mut Context<'_>,
    connection: &Connection,
    mux: &mut MuxState,
) -> Poll<io::Result<Dispatch>> {
    loop {
        if mux.pending.is_empty() {
            mux.write_offset = 0;
            shrink_idle_buffer(&mut mux.pending);
            return Poll::Ready(Ok(Dispatch::Drained));
        }
        if mux.pending.len() < 10 {
            return Poll::Ready(Ok(Dispatch::NeedMore));
        }
        let length = u64::from_le_bytes(mux.pending[2..10].try_into().unwrap());
        let length = validate_message_length(length)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        if length < 5 {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Spate frame must include metadata and trailer",
            )));
        }
        let frame_len = 10 + length;
        if mux.pending.len() < frame_len {
            return Poll::Ready(Ok(Dispatch::NeedMore));
        }
        let method_id = u16::from_le_bytes(mux.pending[11..13].try_into().unwrap());
        let target = mux
            .routes
            .get(&method_id)
            .copied()
            .unwrap_or(mux.default_stream_id);
        match ensure_stream(cx, connection, mux, target) {
            Poll::Ready(Ok(())) => {},
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }
        let peer = mux
            .streams
            .get_mut(&target)
            .expect("stream ensured before dispatch");
        match Pin::new(&mut peer.stream).poll_write(cx, &mux.pending[mux.write_offset..frame_len]) {
            Poll::Ready(Ok(0)) => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "Spate stream write returned zero",
                )));
            },
            Poll::Ready(Ok(written)) => {
                mux.write_offset += written;
                if mux.write_offset == frame_len {
                    mux.pending.advance(frame_len);
                    mux.write_offset = 0;
                }
            },
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }
    }
}

fn parse_frames(buffer: &mut BytesMut, out: &mut OutQueue) -> io::Result<()> {
    loop {
        if buffer.len() < 10 {
            return Ok(());
        }
        let length = u64::from_le_bytes(buffer[2..10].try_into().unwrap());
        let length = validate_message_length(length)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        if length < 5 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Spate frame must include metadata and trailer",
            ));
        }
        let frame_len = 10 + length;
        if buffer.len() < frame_len {
            return Ok(());
        }
        out.push(buffer.split_to(frame_len).freeze());
    }
}

fn drain_peer(cx: &mut Context<'_>, peer: &mut MuxPeer, out: &mut OutQueue) -> io::Result<bool> {
    if peer.read_eof {
        return Ok(false);
    }
    let mut raw_read = 0usize;
    while out.len() < READ_OUT_BUDGET && raw_read < READ_PEER_RAW_BUDGET {
        let max_bytes = READ_CHUNK_SIZE.min(READ_PEER_RAW_BUDGET - raw_read);
        match poll_read_into_buffer(cx, &mut peer.stream, &mut peer.buffer, max_bytes) {
            Poll::Ready(Ok(0)) => {
                peer.read_eof = true;
                parse_frames(&mut peer.buffer, out)?;
                if !peer.buffer.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Spate stream ended with incomplete frame",
                    ));
                }
                shrink_idle_buffer(&mut peer.buffer);
                return Ok(false);
            },
            Poll::Ready(Ok(n)) => {
                raw_read += n;
                parse_frames(&mut peer.buffer, out)?;
                shrink_idle_buffer(&mut peer.buffer);
            },
            Poll::Ready(Err(error)) => return Err(error),
            Poll::Pending => return Ok(false),
        }
    }
    Ok(raw_read >= READ_PEER_RAW_BUDGET && out.len() < READ_OUT_BUDGET)
}

pub(crate) struct SpateStream {
    flush: Option<Flush>,
    shutdown_flush: Option<Flush>,
    inner: Inner,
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
        mode: Mode,
    ) -> Self {
        let inner = if matches!(mode, Mode::Plain) && use_mux(config) {
            Inner::Mux(Box::new(MuxState::new(stream, config, endpoint.is_none())))
        } else {
            Inner::Single(Box::new(stream))
        };
        Self {
            flush: None,
            shutdown_flush: None,
            inner,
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
        #[cfg(feature = "spate-tls")]
        if matches!(mode, Mode::Tls) {
            stream.write_all(super::TLS_READY).await?;
        }
        connection.flush().await?;
        Ok(Self::new(stream, connection, None, config, mode))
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
            Endpoint::bind_with_config(bind, config.effective_client_endpoint_config(mode)).await?;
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
        #[cfg(feature = "spate-tls")]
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
        Ok(Self::new(stream, connection, Some(endpoint), config, mode))
    }

    #[cfg(feature = "server")]
    pub(crate) fn completion(&self) -> watch::Receiver<()> {
        self.completion.subscribe()
    }

    /// Splits a single-stream `SpateStream` into lock-free read and write halves
    /// using `spate_udp::Stream::into_split`, avoiding `tokio::io::split` `BiLock`
    /// contention on full-duplex traffic. Returns `Err(Box<Self>)` for mux streams.
    pub(crate) fn into_split_single(
        self,
    ) -> Result<(SpateSingleReadHalf, SpateSingleWriteHalf), Box<Self>> {
        let Self {
            flush,
            shutdown_flush,
            inner,
            connection,
            _endpoint,
            completion,
            flush_timeout,
            shutdown_done,
            single_fin_sent,
        } = self;
        let stream = match inner {
            Inner::Single(stream) => stream,
            other => {
                return Err(Box::new(Self {
                    flush,
                    shutdown_flush,
                    inner: other,
                    connection,
                    _endpoint,
                    completion,
                    flush_timeout,
                    shutdown_done,
                    single_fin_sent,
                }));
            },
        };
        let (recv, send) = (*stream).into_split();
        let shared = Arc::new(SpateSingleShared {
            connection,
            _endpoint,
            _completion: completion,
        });
        Ok((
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
        ))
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
        let this = self.get_mut();
        match &mut this.inner {
            Inner::Single(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
            Inner::Mux(mux) => {
                if buf.remaining() == 0 {
                    return Poll::Ready(Ok(()));
                }
                if !mux.out.is_empty() {
                    mux.out.copy_to(buf);
                    return Poll::Ready(Ok(()));
                }
                while let Poll::Ready(Some(stream)) = poll_accept(cx, &this.connection, mux) {
                    let id = stream.stream_id();
                    mux.streams
                        .entry(id)
                        .or_insert_with(|| MuxPeer::new(stream));
                }
                let MuxState {
                    streams,
                    out,
                    last_read,
                    accept_closed,
                    ..
                } = mux.as_mut();
                let last = *last_read;
                let mut processed = None;
                let mut hit_raw_budget = false;
                if let Some(last) = last {
                    for (&id, peer) in streams
                        .range_mut((std::ops::Bound::Excluded(last), std::ops::Bound::Unbounded))
                    {
                        if out.len() >= READ_OUT_BUDGET {
                            break;
                        }
                        hit_raw_budget |= drain_peer(cx, peer, out)?;
                        processed = Some(id);
                    }
                    if out.len() < READ_OUT_BUDGET {
                        for (&id, peer) in streams.range_mut((
                            std::ops::Bound::Unbounded,
                            std::ops::Bound::Included(last),
                        )) {
                            if out.len() >= READ_OUT_BUDGET {
                                break;
                            }
                            hit_raw_budget |= drain_peer(cx, peer, out)?;
                            processed = Some(id);
                        }
                    }
                } else {
                    for (&id, peer) in streams.iter_mut() {
                        if out.len() >= READ_OUT_BUDGET {
                            break;
                        }
                        hit_raw_budget |= drain_peer(cx, peer, out)?;
                        processed = Some(id);
                    }
                }
                if processed.is_some() {
                    *last_read = processed;
                }
                if !out.is_empty() {
                    out.copy_to(buf);
                    return Poll::Ready(Ok(()));
                }
                if !streams.is_empty() && streams.values().all(|peer| peer.read_eof) {
                    out.clear();
                    for peer in streams.values_mut() {
                        peer.buffer = BytesMut::new();
                    }
                    return Poll::Ready(Ok(()));
                }
                if streams.is_empty() && *accept_closed {
                    out.clear();
                    return Poll::Ready(Ok(()));
                }
                if hit_raw_budget {
                    cx.waker().wake_by_ref();
                }
                Poll::Pending
            },
        }
    }
}

fn flush_mux_buffered(
    cx: &mut Context<'_>,
    connection: &Connection,
    inner: &mut Inner,
) -> Poll<io::Result<()>> {
    if let Inner::Mux(mux) = inner {
        match dispatch(cx, connection, mux) {
            Poll::Ready(Ok(Dispatch::Drained)) => {},
            Poll::Ready(Ok(Dispatch::NeedMore)) => {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incomplete Spate frame before flush",
                )));
            },
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }
    }
    Poll::Ready(Ok(()))
}

impl crate::infrastructure::tcp::stream::FlushToTransport for Stream {
    fn poll_flush_buffered(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

impl crate::infrastructure::tcp::stream::FlushToTransport for SpateStream {
    fn poll_flush_buffered(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        flush_mux_buffered(cx, &this.connection, &mut this.inner)
    }
}

impl AsyncWrite for SpateStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match &mut this.inner {
            Inner::Single(stream) => {
                let result = Pin::new(stream.as_mut()).poll_write(cx, buf);
                if matches!(result, Poll::Ready(Ok(written)) if written > 0) {
                    this.flush = None;
                }
                result
            },
            Inner::Mux(mux) => {
                match dispatch(cx, &this.connection, mux) {
                    Poll::Ready(Ok(_)) => {},
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                }
                if buf.is_empty() {
                    return Poll::Ready(Ok(0));
                }
                let space = MAX_PENDING_BYTES.saturating_sub(mux.pending.len());
                if space == 0 {
                    return Poll::Pending;
                }
                let accepted = buf.len().min(space);
                mux.pending.extend_from_slice(&buf[..accepted]);
                if let Poll::Ready(Err(error)) = dispatch(cx, &this.connection, mux) {
                    return Poll::Ready(Err(error));
                }
                this.flush = None;
                Poll::Ready(Ok(accepted))
            },
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        std::task::ready!(flush_mux_buffered(cx, &this.connection, &mut this.inner))?;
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
        match &mut this.inner {
            Inner::Single(stream) => {
                if !this.single_fin_sent {
                    std::task::ready!(Pin::new(stream.as_mut()).poll_shutdown(cx))?;
                    this.single_fin_sent = true;
                }
            },
            Inner::Mux(mux) => {
                match dispatch(cx, &this.connection, mux) {
                    Poll::Ready(Ok(Dispatch::Drained)) => {},
                    Poll::Ready(Ok(Dispatch::NeedMore)) => {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "incomplete Spate frame before shutdown",
                        )));
                    },
                    Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                    Poll::Pending => return Poll::Pending,
                }
                while let Poll::Ready(Some(stream)) = poll_accept(cx, &this.connection, mux) {
                    let id = stream.stream_id();
                    mux.streams
                        .entry(id)
                        .or_insert_with(|| MuxPeer::new(stream));
                }
                for peer in mux.streams.values_mut() {
                    if peer.fin_sent {
                        continue;
                    }
                    std::task::ready!(Pin::new(&mut peer.stream).poll_shutdown(cx))?;
                    peer.fin_sent = true;
                }
            },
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

#[cfg(all(test, feature = "client", feature = "server"))]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        time::timeout,
    };

    fn build_test_frame(method_id: u16, body: &[u8]) -> Vec<u8> {
        let declared_len = (1 + 2 + body.len() + 2) as u64;
        let mut frame = Vec::with_capacity(10 + declared_len as usize);
        frame.extend_from_slice(&9177u16.to_le_bytes());
        frame.extend_from_slice(&declared_len.to_le_bytes());
        frame.push(1); // constructor_id
        frame.extend_from_slice(&method_id.to_le_bytes());
        frame.extend_from_slice(body);
        frame.extend_from_slice(&7719u16.to_le_bytes());
        frame
    }

    #[tokio::test]
    async fn mux_state_holds_no_scratch_and_shrinks_buffers_after_large_frame() {
        let mut config = SpateConfig::default();
        config.endpoint.max_concurrent_streams = 4;

        let server_ep = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
            .await
            .unwrap();
        let addr = server_ep.local_addr().unwrap();
        let server_cfg = config.clone();
        let server_task = tokio::spawn(async move {
            let conn = server_ep.accept().await.unwrap();
            let stream = SpateStream::accept(conn, &server_cfg, Mode::Plain)
                .await
                .unwrap();
            (server_ep, stream)
        });

        let mut client = timeout(
            Duration::from_secs(3),
            SpateStream::connect(addr, &config, Mode::Plain),
        )
        .await
        .unwrap()
        .unwrap();
        let (_server_ep, mut server) = timeout(Duration::from_secs(3), server_task)
            .await
            .unwrap()
            .unwrap();

        match &client.inner {
            Inner::Mux(mux) => {
                assert!(mux.streams.values().all(|p| p.buffer.capacity() == 0));
                assert!(mux.out.is_empty());
            },
            Inner::Single(_) => panic!("expected mux stream"),
        }
        match &server.inner {
            Inner::Mux(mux) => {
                assert!(mux.streams.values().all(|p| p.buffer.capacity() == 0));
                assert!(mux.out.is_empty());
            },
            Inner::Single(_) => panic!("expected mux stream"),
        }

        // Build a valid protocol frame larger than IDLE_BUFFER_SHRINK_THRESHOLD (64 KiB).
        let frame = build_test_frame(1, &vec![0x5Au8; 80 * 1024]);
        let expected = frame.clone();
        let reader = tokio::spawn(async move {
            let mut got = vec![0u8; expected.len()];
            server.read_exact(&mut got).await.unwrap();
            assert_eq!(got, expected);
            match &server.inner {
                Inner::Mux(mux) => {
                    assert!(mux.out.is_empty());
                    assert!(
                        mux.streams
                            .values()
                            .all(|p| p.buffer.capacity() <= IDLE_BUFFER_SHRINK_THRESHOLD)
                    );
                },
                Inner::Single(_) => panic!("expected mux stream"),
            }
            server
        });

        timeout(Duration::from_secs(5), async {
            client.write_all(&frame).await.unwrap();
            client.flush().await.unwrap();
        })
        .await
        .unwrap();

        match &client.inner {
            Inner::Mux(mux) => {
                assert!(mux.pending.is_empty());
                assert_eq!(
                    mux.pending.capacity(),
                    0,
                    "mux.pending must shrink after draining a >64 KiB frame"
                );
            },
            Inner::Single(_) => panic!("expected mux stream"),
        }

        let mut server = timeout(Duration::from_secs(5), reader)
            .await
            .unwrap()
            .unwrap();
        // Polling once while idle must release any residual peer buffer capacity to zero.
        let mut probe = [0u8; 16];
        let _ = timeout(Duration::from_millis(20), server.read(&mut probe)).await;
        match &server.inner {
            Inner::Mux(mux) => {
                assert!(
                    mux.streams.values().all(|p| p.buffer.capacity() == 0),
                    "idle mux peers must not retain heap buffers"
                );
            },
            Inner::Single(_) => panic!("expected mux stream"),
        }
    }

    #[tokio::test]
    async fn mux_raw_read_budget_yields_to_small_frame_on_other_stream_without_hol_starvation() {
        let mut config = SpateConfig::default();
        config.endpoint.max_concurrent_streams = 4;
        config.endpoint.ack_delay = Duration::from_millis(1);
        config.stream_routes.insert(2, 4);

        let server_ep = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
            .await
            .unwrap();
        let addr = server_ep.local_addr().unwrap();
        let server_cfg = config.clone();
        let server_task = tokio::spawn(async move {
            let conn = server_ep.accept().await.unwrap();
            let stream = SpateStream::accept(conn, &server_cfg, Mode::Plain)
                .await
                .unwrap();
            (server_ep, stream)
        });

        // Raw Spate client writes a partial 256 KiB frame (> READ_PEER_RAW_BUDGET) on stream 0
        // and a complete small frame on stream 4 concurrently.
        let client_ep = Endpoint::bind_with_config("127.0.0.1:0", config.endpoint.clone())
            .await
            .unwrap();
        let client_conn = client_ep.connect(addr, 77).await.unwrap();
        let mut s1 = client_conn.open_stream(0).await.unwrap();
        let hello = Mode::Plain.hello();
        s1.write_all(hello).await.unwrap();
        client_conn.flush().await.unwrap();
        let mut echo = vec![0u8; hello.len()];
        s1.read_exact(&mut echo).await.unwrap();
        assert_eq!(echo.as_slice(), hello);

        let (_server_ep, mut server) = timeout(Duration::from_secs(3), server_task)
            .await
            .unwrap()
            .unwrap();

        let mut s2 = client_conn.open_stream(4).await.unwrap();
        let large_frame = build_test_frame(1, &vec![0xA5u8; 256 * 1024]);
        let small_frame = build_test_frame(2, b"fast-small-frame");

        // Send 160 KiB (> READ_PEER_RAW_BUDGET) of the large frame on stream 1 without completing it,
        // plus the complete small frame on stream 2.
        let split_at = 160 * 1024;
        s1.write_all(&large_frame[..split_at]).await.unwrap();
        s2.write_all(&small_frame).await.unwrap();
        client_conn.flush().await.unwrap();

        // Stream 2's small frame must arrive immediately without waiting for stream 1's large frame.
        let mut got_small = vec![0u8; small_frame.len()];
        timeout(Duration::from_secs(3), server.read_exact(&mut got_small))
            .await
            .expect(
                "small frame on stream 2 must not be starved by partial large frame on stream 1",
            )
            .unwrap();
        assert_eq!(got_small, small_frame);

        // Complete the large frame on stream 1; continuation scheduling must deliver it intact.
        s1.write_all(&large_frame[split_at..]).await.unwrap();
        client_conn.flush().await.unwrap();

        let mut got_large = vec![0u8; large_frame.len()];
        timeout(Duration::from_secs(5), server.read_exact(&mut got_large))
            .await
            .expect("remaining bytes of large frame must be delivered via continuation wake")
            .unwrap();
        assert_eq!(got_large, large_frame);

        // Idle check: no peer retains >64 KiB buffer and after idle poll capacity drops to 0.
        let mut probe = [0u8; 16];
        let _ = timeout(Duration::from_millis(20), server.read(&mut probe)).await;
        match &server.inner {
            Inner::Mux(mux) => {
                assert!(mux.out.is_empty());
                assert!(
                    mux.streams.values().all(|p| p.buffer.capacity() == 0),
                    "all idle mux peer buffers must release to 0 capacity"
                );
            },
            Inner::Single(_) => panic!("expected mux stream"),
        }
    }
}
