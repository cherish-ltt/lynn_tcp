use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use bytes::{Buf, BytesMut};
use spate_udp::{Connection, Endpoint, Stream};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
    time::{Instant, Sleep},
};
use tokio_rustls::TlsStream;

use crate::{
    domain::model::message_validation::{MAX_MESSAGE_SIZE, validate_message_length},
    infrastructure::tcp::stream::{FlushToTransport, TransportFlush},
};

use super::{
    SpateConfig,
    stream::{SpateStream, shrink_idle_buffer},
};

#[cfg(any(feature = "client", feature = "server"))]
use super::{Mode, TLS_READY, config::MAX_TLS_MUX_STREAMS};

type TlsSubStream = TlsStream<TransportFlush<Stream>>;
type Flush = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;
type AcceptFuture = Pin<Box<dyn Future<Output = Option<Stream>> + Send>>;

const READ_CHUNK_SIZE: usize = 16 * 1024;
const READ_OUT_BUDGET: usize = 64 * 1024;
const MAX_PENDING_BYTES: usize = MAX_MESSAGE_SIZE + 10 + 64 * 1024;
const HEARTBEAT_CONSTRUCTOR_ID: u8 = 2;

enum Dispatch {
    Drained,
    NeedMore,
}

struct TlsMuxPeer {
    stream: TlsSubStream,
    buffer: BytesMut,
    read_eof: bool,
    dirty: bool,
    shutdown_done: bool,
}

impl TlsMuxPeer {
    #[cfg(any(feature = "client", feature = "server"))]
    fn new(stream: TlsSubStream) -> Self {
        Self {
            stream,
            buffer: BytesMut::new(),
            read_eof: false,
            dirty: false,
            shutdown_done: false,
        }
    }
}

#[cfg(any(feature = "client", feature = "server"))]
pub(crate) fn encode_tls_mux_ready(expected_ids: &BTreeSet<u64>) -> Vec<u8> {
    let mut payload = Vec::with_capacity(TLS_READY.len() + 1 + expected_ids.len() * 8);
    payload.extend_from_slice(TLS_READY);
    payload.push(expected_ids.len() as u8);
    for id in expected_ids {
        payload.extend_from_slice(&id.to_le_bytes());
    }
    payload
}

#[cfg(any(feature = "client", feature = "server"))]
async fn exchange_tls_mux_ready<S>(
    stream: &mut S,
    expected_ids: &BTreeSet<u64>,
    ready_payload: &[u8],
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    stream.write_all(ready_payload).await?;
    stream.flush().await?;

    let mut header = vec![0; TLS_READY.len() + 1];
    stream.read_exact(&mut header).await?;
    if &header[..TLS_READY.len()] != TLS_READY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Spate TLS-mux readiness marker",
        ));
    }
    let count = usize::from(header[TLS_READY.len()]);
    if count == 0 || count > MAX_TLS_MUX_STREAMS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid Spate TLS-mux peer stream count: {count}"),
        ));
    }
    let mut raw_ids = vec![0; count * 8];
    stream.read_exact(&mut raw_ids).await?;
    let mut peer_ids = BTreeSet::new();
    for &chunk in raw_ids.as_chunks::<8>().0 {
        let id = u64::from_le_bytes(chunk);
        if !peer_ids.insert(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("duplicate stream id {id} in Spate TLS-mux readiness"),
            ));
        }
    }
    if &peer_ids != expected_ids {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Spate TLS-mux stream set mismatch: expected {expected_ids:?}, peer advertised {peer_ids:?}"
            ),
        ));
    }
    Ok(())
}

fn parse_marked_frames(
    buffer: &mut BytesMut,
    out: &mut BytesMut,
    (header_mark, tail_mark): (u16, u16),
) -> io::Result<()> {
    loop {
        if buffer.len() < 2 {
            return Ok(());
        }
        if u16::from_le_bytes([buffer[0], buffer[1]]) != header_mark {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid frame header",
            ));
        }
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
        if u16::from_le_bytes([buffer[frame_len - 2], buffer[frame_len - 1]]) != tail_mark {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid frame trailer",
            ));
        }
        let frame = buffer.split_to(frame_len);
        out.extend_from_slice(&frame);
    }
}

fn drain_tls_peer(
    cx: &mut Context<'_>,
    peer: &mut TlsMuxPeer,
    out: &mut BytesMut,
    scratch: &mut Vec<u8>,
    marks: (u16, u16),
) -> io::Result<()> {
    if peer.read_eof {
        return Ok(());
    }
    if scratch.len() < READ_CHUNK_SIZE {
        scratch.resize(READ_CHUNK_SIZE, 0);
    }
    while out.len() < READ_OUT_BUDGET {
        let mut read_buf = ReadBuf::new(scratch.as_mut_slice());
        match Pin::new(&mut peer.stream).poll_read(cx, &mut read_buf) {
            Poll::Ready(Ok(())) => {
                let filled = read_buf.filled();
                if filled.is_empty() {
                    peer.read_eof = true;
                    parse_marked_frames(&mut peer.buffer, out, marks)?;
                    if !peer.buffer.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "Spate TLS-mux stream ended with incomplete frame",
                        ));
                    }
                    shrink_idle_buffer(&mut peer.buffer);
                    break;
                }
                peer.buffer.extend_from_slice(filled);
                parse_marked_frames(&mut peer.buffer, out, marks)?;
                shrink_idle_buffer(&mut peer.buffer);
            },
            Poll::Ready(Err(error)) => return Err(error),
            Poll::Pending => break,
        }
    }
    Ok(())
}

fn poll_accept_extra(
    cx: &mut Context<'_>,
    connection: &Connection,
    accept: &mut Option<AcceptFuture>,
    accept_closed: &mut bool,
) -> Poll<Option<Stream>> {
    if *accept_closed {
        return Poll::Ready(None);
    }
    if accept.is_none() {
        let connection = connection.clone();
        *accept = Some(Box::pin(async move { connection.accept_stream().await }));
    }
    let result = accept
        .as_mut()
        .expect("accept future is initialized")
        .as_mut()
        .poll(cx);
    if result.is_ready() {
        *accept = None;
        if matches!(result, Poll::Ready(None)) {
            *accept_closed = true;
        }
    }
    result
}

/// Multi-stream TLS 1.3 over a single Spate UDP connection (`Mode::TlsMux`, `/3`).
///
/// Field declaration order ensures every per-stream `TlsStream`, the underlying
/// Spate `Connection`, and any client-owned temporary `Endpoint` drop before
/// `completion` signals `SessionObserver`.
pub(crate) struct SpateTlsMuxStream {
    streams: BTreeMap<u64, TlsMuxPeer>,
    routes: BTreeMap<u16, u64>,
    default_stream_id: u64,
    marks: (u16, u16),
    pending: BytesMut,
    write_offset: usize,
    out: BytesMut,
    scratch: Vec<u8>,
    last_read: Option<u64>,
    accept: Option<AcceptFuture>,
    accept_closed: bool,
    half_close_deadline: Option<Pin<Box<Sleep>>>,
    shutdown_deadline: Option<Pin<Box<Sleep>>>,
    shutdown_flush: Option<Flush>,
    shutdown_done: bool,
    failed: bool,
    connection: Connection,
    _endpoint: Option<Endpoint>,
    completion: watch::Sender<()>,
    flush_timeout: Option<Duration>,
}

impl SpateTlsMuxStream {
    #[cfg(any(feature = "client", feature = "server"))]
    fn new(
        streams: BTreeMap<u64, TlsMuxPeer>,
        connection: Connection,
        endpoint: Option<Endpoint>,
        config: &SpateConfig,
        marks: (u16, u16),
    ) -> Self {
        Self {
            streams,
            routes: config.stream_routes.clone(),
            default_stream_id: config.stream_id,
            marks,
            pending: BytesMut::new(),
            write_offset: 0,
            out: BytesMut::new(),
            scratch: Vec::new(),
            last_read: None,
            accept: None,
            accept_closed: false,
            half_close_deadline: None,
            shutdown_deadline: None,
            shutdown_flush: None,
            shutdown_done: false,
            failed: false,
            connection,
            _endpoint: endpoint,
            completion: watch::channel(()).0,
            flush_timeout: config.flush_timeout,
        }
    }

    #[cfg(feature = "server")]
    pub(crate) fn completion(&self) -> watch::Receiver<()> {
        self.completion.subscribe()
    }

    #[cfg(feature = "client")]
    pub(crate) async fn connect(
        peer: std::net::SocketAddr,
        config: &SpateConfig,
        tls: &crate::infrastructure::tls::tls_provider::ClientTls,
        marks: (u16, u16),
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
            Endpoint::bind_with_config(bind, config.effective_endpoint_config(Mode::TlsMux))
                .await?;
        let cid = {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(u128::from(endpoint.local_addr()?.port()));
            hasher.finish().max(1)
        };
        let connection = endpoint.connect(peer, cid).await?;
        let expected_ids = config.distinct_stream_ids();
        let ready_payload = std::sync::Arc::new(encode_tls_mux_ready(&expected_ids));
        let expected_arc = std::sync::Arc::new(expected_ids);

        let mut tasks = tokio::task::JoinSet::new();
        for &id in expected_arc.iter() {
            let connection = connection.clone();
            let connector = tls.connector.clone();
            let server_name = tls.server_name.clone();
            let expected = std::sync::Arc::clone(&expected_arc);
            let ready = std::sync::Arc::clone(&ready_payload);
            tasks.spawn(async move {
                let mut raw = connection.open_stream(id).await?;
                let hello = Mode::TlsMux.hello();
                raw.write_all(hello).await?;
                raw.flush().await?;
                let mut echo = vec![0; hello.len()];
                raw.read_exact(&mut echo).await?;
                if echo.as_slice() != hello {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid Spate TLS-mux HELLO echo on stream {id}"),
                    ));
                }
                let mut tls_stream = connector
                    .connect(server_name, TransportFlush(raw))
                    .await
                    .map_err(|error| {
                        io::Error::new(
                            error.kind(),
                            format!("Spate TLS-mux handshake failed on stream {id}: {error}"),
                        )
                    })?;
                exchange_tls_mux_ready(&mut tls_stream, &expected, &ready).await?;
                Ok::<_, io::Error>((id, TlsStream::from(tls_stream)))
            });
        }

        let mut streams = BTreeMap::new();
        while let Some(joined) = tasks.join_next().await {
            let (id, stream) = joined.map_err(|error| {
                io::Error::other(format!("Spate TLS-mux handshake task failed: {error}"))
            })??;
            streams.insert(id, TlsMuxPeer::new(stream));
        }

        Ok(Self::new(
            streams,
            connection,
            Some(endpoint),
            config,
            marks,
        ))
    }

    #[cfg(feature = "server")]
    pub(crate) async fn accept(
        connection: Connection,
        config: &SpateConfig,
        acceptor: &std::sync::Arc<tokio_rustls::TlsAcceptor>,
        marks: (u16, u16),
    ) -> io::Result<Self> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let expected_ids = config.distinct_stream_ids();
        let ready_payload = std::sync::Arc::new(encode_tls_mux_ready(&expected_ids));
        let expected_arc = std::sync::Arc::new(expected_ids);
        let mut seen_ids = BTreeSet::new();
        let mut streams = BTreeMap::new();
        let mut tasks = tokio::task::JoinSet::new();

        while streams.len() < expected_arc.len() {
            tokio::select! {
                maybe_raw = connection.accept_stream() => {
                    let Some(mut raw) = maybe_raw else {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            format!(
                                "Spate TLS-mux connection closed before all streams arrived: expected {:?}, seen {:?}",
                                expected_arc, seen_ids
                            ),
                        ));
                    };
                    let id = raw.stream_id();
                    if !expected_arc.contains(&id) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "unexpected Spate TLS-mux stream id {id}: expected {:?}, seen {:?}",
                                expected_arc, seen_ids
                            ),
                        ));
                    }
                    if !seen_ids.insert(id) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "duplicate Spate TLS-mux stream id {id}: expected {:?}, seen {:?}",
                                expected_arc, seen_ids
                            ),
                        ));
                    }
                    let acceptor = std::sync::Arc::clone(acceptor);
                    let expected = std::sync::Arc::clone(&expected_arc);
                    let ready = std::sync::Arc::clone(&ready_payload);
                    tasks.spawn(async move {
                        let expected_hello = Mode::TlsMux.hello();
                        let mut hello = vec![0; expected_hello.len()];
                        raw.read_exact(&mut hello).await?;
                        if hello.as_slice() != expected_hello {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("invalid Spate TLS-mux HELLO on stream {id}"),
                            ));
                        }
                        raw.write_all(expected_hello).await?;
                        raw.flush().await?;
                        let mut tls_stream = acceptor
                            .accept(TransportFlush(raw))
                            .await
                            .map_err(|error| {
                                io::Error::new(
                                    error.kind(),
                                    format!("Spate TLS-mux handshake failed on stream {id}: {error}"),
                                )
                            })?;
                        exchange_tls_mux_ready(&mut tls_stream, &expected, &ready).await?;
                        Ok::<_, io::Error>((id, TlsStream::from(tls_stream)))
                    });
                },
                Some(joined) = tasks.join_next(), if !tasks.is_empty() => {
                    let (id, stream) = joined.map_err(|error| {
                        io::Error::other(format!("Spate TLS-mux handshake task failed: {error}"))
                    })??;
                    streams.insert(id, TlsMuxPeer::new(stream));
                },
            }
        }

        Ok(Self::new(streams, connection, None, config, marks))
    }

    fn fail(&mut self) {
        self.failed = true;
        self.pending = BytesMut::new();
        self.write_offset = 0;
        self.out = BytesMut::new();
        self.half_close_deadline = None;
        self.shutdown_deadline = None;
        self.shutdown_flush = None;
        for peer in self.streams.values_mut() {
            peer.buffer = BytesMut::new();
        }
    }

    fn route_stream_id(&self, constructor_id: u8, method_id: u16) -> u64 {
        if constructor_id == HEARTBEAT_CONSTRUCTOR_ID {
            return self.default_stream_id;
        }
        self.routes
            .get(&method_id)
            .copied()
            .unwrap_or(self.default_stream_id)
    }

    fn dispatch(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<Dispatch>> {
        if self.failed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Spate TLS-mux stream is closed after error",
            )));
        }
        loop {
            if self.pending.is_empty() {
                self.write_offset = 0;
                shrink_idle_buffer(&mut self.pending);
                return Poll::Ready(Ok(Dispatch::Drained));
            }
            if self.pending.len() < 10 {
                return Poll::Ready(Ok(Dispatch::NeedMore));
            }
            let length = u64::from_le_bytes(self.pending[2..10].try_into().unwrap());
            let length = match validate_message_length(length) {
                Ok(length) => length,
                Err(error) => {
                    self.fail();
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        error.to_string(),
                    )));
                },
            };
            if length < 5 {
                self.fail();
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Spate frame must include metadata and trailer",
                )));
            }
            let frame_len = 10 + length;
            if self.pending.len() < frame_len {
                return Poll::Ready(Ok(Dispatch::NeedMore));
            }
            let constructor_id = self.pending[10];
            let method_id = u16::from_le_bytes(self.pending[11..13].try_into().unwrap());
            let target = self.route_stream_id(constructor_id, method_id);
            let peer = self
                .streams
                .get_mut(&target)
                .expect("configured TLS-mux stream must exist");
            match Pin::new(&mut peer.stream)
                .poll_write(cx, &self.pending[self.write_offset..frame_len])
            {
                Poll::Ready(Ok(0)) => {
                    self.fail();
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "Spate TLS-mux stream write returned zero",
                    )));
                },
                Poll::Ready(Ok(written)) => {
                    peer.dirty = true;
                    self.write_offset += written;
                    if self.write_offset == frame_len {
                        self.pending.advance(frame_len);
                        self.write_offset = 0;
                    }
                },
                Poll::Ready(Err(error)) => {
                    self.fail();
                    return Poll::Ready(Err(error));
                },
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn poll_flush_dirty_peers(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut any_pending = false;
        for peer in self.streams.values_mut() {
            if !peer.dirty {
                continue;
            }
            match Pin::new(&mut peer.stream).poll_flush(cx) {
                Poll::Ready(Ok(())) => {
                    peer.dirty = false;
                },
                Poll::Ready(Err(error)) => {
                    self.fail();
                    return Poll::Ready(Err(error));
                },
                Poll::Pending => {
                    any_pending = true;
                },
            }
        }
        if any_pending {
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }

    fn flush_buffered(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.dispatch(cx) {
            Poll::Ready(Ok(Dispatch::Drained)) => {},
            Poll::Ready(Ok(Dispatch::NeedMore)) => {
                self.fail();
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incomplete Spate TLS-mux frame before flush",
                )));
            },
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }
        self.poll_flush_dirty_peers(cx)
    }

    fn drain_all_peers(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        let marks = self.marks;
        let last = self.last_read;
        let mut processed = None;
        if let Some(last) = last {
            for (&id, peer) in self
                .streams
                .range_mut((std::ops::Bound::Excluded(last), std::ops::Bound::Unbounded))
            {
                if self.out.len() >= READ_OUT_BUDGET {
                    break;
                }
                drain_tls_peer(cx, peer, &mut self.out, &mut self.scratch, marks)?;
                processed = Some(id);
            }
            if self.out.len() < READ_OUT_BUDGET {
                for (&id, peer) in self
                    .streams
                    .range_mut((std::ops::Bound::Unbounded, std::ops::Bound::Included(last)))
                {
                    if self.out.len() >= READ_OUT_BUDGET {
                        break;
                    }
                    drain_tls_peer(cx, peer, &mut self.out, &mut self.scratch, marks)?;
                    processed = Some(id);
                }
            }
        } else {
            for (&id, peer) in self.streams.iter_mut() {
                if self.out.len() >= READ_OUT_BUDGET {
                    break;
                }
                drain_tls_peer(cx, peer, &mut self.out, &mut self.scratch, marks)?;
                processed = Some(id);
            }
        }
        if processed.is_some() {
            self.last_read = processed;
        }
        Ok(())
    }

    fn ensure_half_close_timer(&mut self) {
        if self.half_close_deadline.is_none()
            && let Some(timeout) = self.flush_timeout
        {
            self.half_close_deadline = Some(Box::pin(tokio::time::sleep(timeout)));
        }
    }

    fn poll_half_close_expired(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(deadline) = self.half_close_deadline.as_mut()
            && deadline.as_mut().poll(cx).is_ready()
        {
            self.fail();
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Spate TLS-mux half-close timed out waiting for remaining streams",
            ));
        }
        Ok(())
    }

    fn poll_shutdown_deadline_expired(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(deadline) = self.shutdown_deadline.as_mut()
            && deadline.as_mut().poll(cx).is_ready()
        {
            self.fail();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Spate flush timed out",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn max_peer_buffer_capacity(&self) -> usize {
        self.streams
            .values()
            .map(|peer| peer.buffer.capacity())
            .max()
            .unwrap_or(0)
    }
}

impl AsyncRead for SpateTlsMuxStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.failed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Spate TLS-mux stream is closed after error",
            )));
        }
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if let Err(error) = this.poll_half_close_expired(cx) {
            return Poll::Ready(Err(error));
        }
        if !this.out.is_empty() {
            let copied = buf.remaining().min(this.out.len());
            buf.put_slice(&this.out[..copied]);
            this.out.advance(copied);
            shrink_idle_buffer(&mut this.out);
            return Poll::Ready(Ok(()));
        }
        if let Poll::Ready(Some(extra)) = poll_accept_extra(
            cx,
            &this.connection,
            &mut this.accept,
            &mut this.accept_closed,
        ) {
            let extra_id = extra.stream_id();
            this.fail();
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected extra Spate stream {extra_id} after TLS-mux handshake"),
            )));
        }
        if let Err(error) = this.drain_all_peers(cx) {
            this.fail();
            return Poll::Ready(Err(error));
        }
        let any_eof = this.streams.values().any(|peer| peer.read_eof);
        let all_eof = !this.streams.is_empty() && this.streams.values().all(|peer| peer.read_eof);
        if any_eof && !all_eof {
            this.ensure_half_close_timer();
            if let Err(error) = this.poll_half_close_expired(cx) {
                return Poll::Ready(Err(error));
            }
        }
        if !this.out.is_empty() {
            let copied = buf.remaining().min(this.out.len());
            buf.put_slice(&this.out[..copied]);
            this.out.advance(copied);
            shrink_idle_buffer(&mut this.out);
            return Poll::Ready(Ok(()));
        }
        if all_eof {
            this.half_close_deadline = None;
            return Poll::Ready(Ok(()));
        }
        Poll::Pending
    }
}

impl FlushToTransport for SpateTlsMuxStream {
    fn poll_flush_buffered(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().flush_buffered(cx)
    }
}

impl AsyncWrite for SpateTlsMuxStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match this.dispatch(cx) {
            Poll::Ready(Ok(_)) => {},
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => return Poll::Pending,
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let space = MAX_PENDING_BYTES.saturating_sub(this.pending.len());
        if space == 0 {
            return Poll::Pending;
        }
        let accepted = buf.len().min(space);
        this.pending.extend_from_slice(&buf[..accepted]);
        if let Poll::Ready(Err(error)) = this.dispatch(cx) {
            return Poll::Ready(Err(error));
        }
        Poll::Ready(Ok(accepted))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.get_mut().flush_buffered(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.shutdown_done {
            return Poll::Ready(Ok(()));
        }
        if this.failed {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Spate TLS-mux stream is closed after error",
            )));
        }
        if this.shutdown_deadline.is_none()
            && let Some(timeout) = this.flush_timeout
        {
            this.shutdown_deadline = Some(Box::pin(tokio::time::sleep(timeout)));
        }
        match this.dispatch(cx) {
            Poll::Ready(Ok(Dispatch::Drained)) => {},
            Poll::Ready(Ok(Dispatch::NeedMore)) => {
                this.fail();
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "incomplete Spate TLS-mux frame before shutdown",
                )));
            },
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Pending => {
                if let Err(error) = this.poll_shutdown_deadline_expired(cx) {
                    return Poll::Ready(Err(error));
                }
                return Poll::Pending;
            },
        }
        let mut any_pending = false;
        for peer in this.streams.values_mut() {
            if peer.shutdown_done {
                continue;
            }
            match Pin::new(&mut peer.stream).poll_shutdown(cx) {
                Poll::Ready(Ok(())) => {
                    peer.dirty = false;
                    peer.shutdown_done = true;
                },
                Poll::Ready(Err(error)) => {
                    this.fail();
                    return Poll::Ready(Err(error));
                },
                Poll::Pending => {
                    any_pending = true;
                },
            }
        }
        if any_pending {
            if let Err(error) = this.poll_shutdown_deadline_expired(cx) {
                return Poll::Ready(Err(error));
            }
            return Poll::Pending;
        }
        if this.shutdown_flush.is_none() {
            let remaining = this
                .shutdown_deadline
                .as_ref()
                .map(|sleep| sleep.deadline().saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|duration| duration.is_zero()) {
                this.fail();
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Spate flush timed out",
                )));
            }
            this.shutdown_flush = Some(SpateStream::flush_future(&this.connection, remaining));
        }
        match this.shutdown_flush.as_mut().unwrap().as_mut().poll(cx) {
            Poll::Ready(Ok(())) => {
                this.shutdown_flush = None;
                this.shutdown_deadline = None;
                this.shutdown_done = true;
                Poll::Ready(Ok(()))
            },
            Poll::Ready(Err(error)) => {
                this.fail();
                Poll::Ready(Err(error))
            },
            Poll::Pending => Poll::Pending,
        }
    }
}
