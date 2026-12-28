//! Transport stream abstraction.
//!
//! The reactor pipeline originally worked directly on `tokio::net::TcpStream`.
//! To support optional TLS while keeping the plain path unchanged, all
//! connection-handling code operates on `LynnStream`, a thin enum over the
//! plain TCP stream and the TLS-wrapped stream.

use std::{
    io::{self, IoSlice},
    net::SocketAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time,
};
use tracing::warn;

/// Closed static-dispatch write half used by `LynnUser`, avoiding per-connection
/// `Box<dyn AsyncWrite>` heap allocation and virtual dispatch on hot write paths.
#[cfg(feature = "server")]
pub(crate) enum TransportWriteHalf {
    Plain(PlainWriteHalf),
    #[cfg(feature = "spate")]
    SpateSingle(Box<SpateSingleMeasuredWriteHalf>),
    Shared(SharedWriteHalf),
    #[cfg(test)]
    Custom(Box<dyn AsyncWrite + Send + Unpin>),
}

/// Closed static-dispatch read half handed to the per-connection read loop,
/// avoiding per-connection `Box<dyn AsyncRead>` heap allocation and virtual dispatch.
#[cfg(feature = "server")]
pub(crate) enum TransportReadHalf {
    Plain(PlainReadHalf),
    #[cfg(feature = "spate")]
    SpateSingle(Box<SpateSingleMeasuredReadHalf>),
    Shared(SharedReadHalf),
    #[cfg(test)]
    Custom(Box<dyn AsyncRead + Send + Unpin>),
}

#[cfg(feature = "server")]
type SharedStream =
    super::session_io::SessionIo<crate::infrastructure::metrics::transport::MeasuredIo<LynnStream>>;

#[cfg(feature = "server")]
pub(crate) type SharedReadHalf = tokio::io::ReadHalf<SharedStream>;

#[cfg(feature = "server")]
pub(crate) type SharedWriteHalf = tokio::io::WriteHalf<SharedStream>;

#[cfg(all(feature = "server", test))]
impl TransportReadHalf {
    pub(crate) fn boxed<T: AsyncRead + Send + Unpin + 'static>(inner: T) -> Self {
        Self::Custom(Box::new(inner))
    }
}

#[cfg(all(feature = "server", test))]
impl TransportWriteHalf {
    pub(crate) fn boxed<T: AsyncWrite + Send + Unpin + 'static>(inner: T) -> Self {
        Self::Custom(Box::new(inner))
    }
}

#[cfg(all(feature = "server", test))]
impl<T: AsyncRead + Send + Unpin + 'static> From<Box<T>> for TransportReadHalf {
    fn from(inner: Box<T>) -> Self {
        Self::Custom(inner)
    }
}

#[cfg(all(feature = "server", test))]
impl<T: AsyncWrite + Send + Unpin + 'static> From<Box<T>> for TransportWriteHalf {
    fn from(inner: Box<T>) -> Self {
        Self::Custom(inner)
    }
}

#[cfg(feature = "server")]
impl AsyncRead for TransportReadHalf {
    #[inline]
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(h) => Pin::new(h).poll_read(cx, buf),
            #[cfg(feature = "spate")]
            Self::SpateSingle(h) => Pin::new(h.as_mut()).poll_read(cx, buf),
            Self::Shared(h) => Pin::new(h).poll_read(cx, buf),
            #[cfg(test)]
            Self::Custom(h) => Pin::new(h.as_mut()).poll_read(cx, buf),
        }
    }
}

#[cfg(feature = "server")]
impl AsyncWrite for TransportWriteHalf {
    #[inline]
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(h) => Pin::new(h).poll_write(cx, buf),
            #[cfg(feature = "spate")]
            Self::SpateSingle(h) => Pin::new(h.as_mut()).poll_write(cx, buf),
            Self::Shared(h) => Pin::new(h).poll_write(cx, buf),
            #[cfg(test)]
            Self::Custom(h) => Pin::new(h.as_mut()).poll_write(cx, buf),
        }
    }

    #[inline]
    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(h) => Pin::new(h).poll_write_vectored(cx, bufs),
            #[cfg(feature = "spate")]
            Self::SpateSingle(h) => Pin::new(h.as_mut()).poll_write_vectored(cx, bufs),
            Self::Shared(h) => Pin::new(h).poll_write_vectored(cx, bufs),
            #[cfg(test)]
            Self::Custom(h) => Pin::new(h.as_mut()).poll_write_vectored(cx, bufs),
        }
    }

    #[inline]
    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Plain(h) => h.is_write_vectored(),
            #[cfg(feature = "spate")]
            Self::SpateSingle(_) => false,
            Self::Shared(_) => false,
            #[cfg(test)]
            Self::Custom(h) => h.is_write_vectored(),
        }
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(h) => Pin::new(h).poll_flush(cx),
            #[cfg(feature = "spate")]
            Self::SpateSingle(h) => Pin::new(h.as_mut()).poll_flush(cx),
            Self::Shared(h) => Pin::new(h).poll_flush(cx),
            #[cfg(test)]
            Self::Custom(h) => Pin::new(h.as_mut()).poll_flush(cx),
        }
    }

    #[inline]
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(h) => Pin::new(h).poll_shutdown(cx),
            #[cfg(feature = "spate")]
            Self::SpateSingle(h) => Pin::new(h.as_mut()).poll_shutdown(cx),
            Self::Shared(h) => Pin::new(h).poll_shutdown(cx),
            #[cfg(test)]
            Self::Custom(h) => Pin::new(h.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Hands buffered transport bytes to the transport's own outbound queue without
/// waiting for peer acknowledgement.
pub(crate) trait FlushToTransport {
    fn poll_flush_buffered(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>>;
}

impl FlushToTransport for TcpStream {
    fn poll_flush_buffered(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.get_mut()).poll_flush(cx)
    }
}

/// Wraps a transport so TLS record flushing stops at the transport buffer.
pub(crate) struct TransportFlush<T>(pub(crate) T);

impl<T> std::ops::Deref for TransportFlush<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> std::ops::DerefMut for TransportFlush<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for TransportFlush<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + FlushToTransport + Unpin> AsyncWrite for TransportFlush<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush_buffered(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}

/// The transport stream of a single connection.
pub(crate) enum LynnStream {
    /// Plain TCP stream (default, TLS feature disabled or not configured).
    Plain(TcpStream),
    #[cfg(feature = "kcp")]
    Kcp(crate::infrastructure::kcp::stream::KcpStream),
    #[cfg(feature = "kcp-tls")]
    KcpTls(
        Box<tokio_rustls::TlsStream<TransportFlush<crate::infrastructure::kcp::stream::KcpStream>>>,
    ),
    #[cfg(feature = "spate")]
    Spate(Box<crate::infrastructure::spate::stream::SpateStream>),
    #[cfg(feature = "spate-tls")]
    SpateTls(
        Box<
            tokio_rustls::TlsStream<
                TransportFlush<crate::infrastructure::spate::stream::SpateStream>,
            >,
        >,
    ),
    #[cfg(feature = "spate-tls")]
    SpateTlsMux(Box<crate::infrastructure::spate::tls_mux::SpateTlsMuxStream>),
    /// TLS 1.3 wrapped stream (requires the `tls` feature). Boxed because
    /// the TLS session state is large compared to a plain socket.
    #[cfg(feature = "tls")]
    Tls(Box<tokio_rustls::TlsStream<TcpStream>>),
}

macro_rules! delegate_stream {
    ($self:expr, $method:ident($($arg:expr),*)) => {
        match $self.get_mut() {
            Self::Plain(s) => Pin::new(s).$method($($arg),*),
            #[cfg(feature = "kcp")]
            Self::Kcp(s) => Pin::new(s).$method($($arg),*),
            #[cfg(feature = "tls")]
            Self::Tls(s) => Pin::new(s.as_mut()).$method($($arg),*),
            #[cfg(feature = "kcp-tls")]
            Self::KcpTls(s) => Pin::new(s.as_mut()).$method($($arg),*),
            #[cfg(feature = "spate")]
            Self::Spate(s) => Pin::new(s.as_mut()).$method($($arg),*),
            #[cfg(feature = "spate-tls")]
            Self::SpateTls(s) => Pin::new(s.as_mut()).$method($($arg),*),
            #[cfg(feature = "spate-tls")]
            Self::SpateTlsMux(s) => Pin::new(s.as_mut()).$method($($arg),*),
        }
    };
}

impl AsyncRead for LynnStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        delegate_stream!(self, poll_read(cx, buf))
    }
}

impl AsyncWrite for LynnStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        delegate_stream!(self, poll_write(cx, buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush_buffered(cx),
            #[cfg(feature = "kcp")]
            Self::Kcp(s) => Pin::new(s).poll_flush_buffered(cx),
            #[cfg(feature = "spate")]
            Self::Spate(s) => Pin::new(s.as_mut()).poll_flush_buffered(cx),
            #[cfg(feature = "tls")]
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
            #[cfg(feature = "kcp-tls")]
            Self::KcpTls(s) => Pin::new(s.as_mut()).poll_flush(cx),
            #[cfg(feature = "spate-tls")]
            Self::SpateTls(s) => Pin::new(s.as_mut()).poll_flush(cx),
            #[cfg(feature = "spate-tls")]
            Self::SpateTlsMux(s) => Pin::new(s.as_mut()).poll_flush_buffered(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        delegate_stream!(self, poll_shutdown(cx))
    }
}

#[cfg(feature = "server")]
struct SessionCloseGuard {
    _completion: tokio::sync::watch::Sender<()>,
    _active: crate::infrastructure::connection::lifecycle::ActivityGuard,
}

#[cfg(feature = "server")]
pub(crate) struct PlainReadHalf {
    // Field order guarantees the socket closes before observers/drain barriers fire.
    inner: tokio::net::tcp::OwnedReadHalf,
    _guard: Arc<SessionCloseGuard>,
}

#[cfg(feature = "server")]
impl AsyncRead for PlainReadHalf {
    #[inline]
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            let read = buf.filled().len() - before;
            if read > 0 {
                crate::infrastructure::metrics::metrics::METRICS
                    .network
                    .bytes_received_total
                    .inc_by(read as f64);
            }
        }
        result
    }
}

#[cfg(feature = "server")]
pub(crate) struct PlainWriteHalf {
    // Field order guarantees the socket closes before observers/drain barriers fire.
    inner: tokio::net::tcp::OwnedWriteHalf,
    _guard: Arc<SessionCloseGuard>,
}

#[cfg(feature = "server")]
impl AsyncWrite for PlainWriteHalf {
    #[inline]
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = &result
            && *written > 0
        {
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_sent_total
                .inc_by(*written as f64);
        }
        result
    }

    #[inline]
    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        if let Poll::Ready(Ok(written)) = &result
            && *written > 0
        {
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_sent_total
                .inc_by(*written as f64);
        }
        result
    }

    #[inline]
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    #[inline]
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(all(feature = "server", feature = "spate"))]
pub(crate) struct SpateSingleMeasuredReadHalf {
    // Field order guarantees the Spate stream half closes before observers/drain barriers fire.
    inner: crate::infrastructure::spate::stream::SpateSingleReadHalf,
    _guard: Arc<SessionCloseGuard>,
}

#[cfg(all(feature = "server", feature = "spate"))]
impl AsyncRead for SpateSingleMeasuredReadHalf {
    #[inline]
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            let read = buf.filled().len() - before;
            if read > 0 {
                crate::infrastructure::metrics::metrics::METRICS
                    .network
                    .bytes_received_total
                    .inc_by(read as f64);
            }
        }
        result
    }
}

#[cfg(all(feature = "server", feature = "spate"))]
pub(crate) struct SpateSingleMeasuredWriteHalf {
    // Field order guarantees the Spate stream half closes before observers/drain barriers fire.
    inner: crate::infrastructure::spate::stream::SpateSingleWriteHalf,
    _guard: Arc<SessionCloseGuard>,
}

#[cfg(all(feature = "server", feature = "spate"))]
impl AsyncWrite for SpateSingleMeasuredWriteHalf {
    #[inline]
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = &result
            && *written > 0
        {
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_sent_total
                .inc_by(*written as f64);
        }
        result
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    #[inline]
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Splits a transport into static-dispatch read and write halves.
#[cfg(feature = "server")]
pub(crate) fn split_transport(
    stream: LynnStream,
    active: crate::infrastructure::connection::lifecycle::ActivityGuard,
) -> (
    TransportReadHalf,
    TransportWriteHalf,
    crate::domain::model::session::SessionObserver,
) {
    let (completion, observer) = crate::domain::model::session::SessionObserver::new();
    #[allow(
        irrefutable_let_patterns,
        reason = "additional LynnStream variants are enabled by optional transport features"
    )]
    if let LynnStream::Plain(tcp) = stream {
        let guard = Arc::new(SessionCloseGuard {
            _completion: completion,
            _active: active,
        });
        let (read_half, write_half) = tcp.into_split();
        return (
            TransportReadHalf::Plain(PlainReadHalf {
                inner: read_half,
                _guard: Arc::clone(&guard),
            }),
            TransportWriteHalf::Plain(PlainWriteHalf {
                inner: write_half,
                _guard: guard,
            }),
            observer,
        );
    }
    #[cfg(feature = "spate")]
    let (stream, observer) = match stream {
        LynnStream::Spate(spate_stream) => {
            let observer = observer.with_spate_driver(spate_stream.completion());
            match spate_stream.into_split_single() {
                Ok((read_half, write_half)) => {
                    let guard = Arc::new(SessionCloseGuard {
                        _completion: completion,
                        _active: active,
                    });
                    return (
                        TransportReadHalf::SpateSingle(Box::new(SpateSingleMeasuredReadHalf {
                            inner: read_half,
                            _guard: Arc::clone(&guard),
                        })),
                        TransportWriteHalf::SpateSingle(Box::new(SpateSingleMeasuredWriteHalf {
                            inner: write_half,
                            _guard: guard,
                        })),
                        observer,
                    );
                },
                Err(mux_stream) => (LynnStream::Spate(mux_stream), observer),
            }
        },
        other => (other, observer),
    };
    #[cfg(feature = "kcp")]
    let observer = match &stream {
        LynnStream::Kcp(stream) => observer.with_driver(stream.completion()),
        #[cfg(feature = "kcp-tls")]
        LynnStream::KcpTls(stream) => observer.with_driver(stream.get_ref().0.completion()),
        _ => observer,
    };
    #[cfg(feature = "spate-tls")]
    let observer = match &stream {
        LynnStream::SpateTls(stream) => observer.with_spate_driver(stream.get_ref().0.completion()),
        LynnStream::SpateTlsMux(stream) => observer.with_spate_driver(stream.completion()),
        _ => observer,
    };
    let stream = crate::infrastructure::metrics::transport::MeasuredIo::new(stream);
    let stream = super::session_io::SessionIo::new(stream, completion, active);
    let (read_half, write_half) = tokio::io::split(stream);
    (
        TransportReadHalf::Shared(read_half),
        TransportWriteHalf::Shared(write_half),
        observer,
    )
}

/// Wraps a freshly accepted TCP stream into a [`LynnStream`], performing the
/// TLS handshake when the server was configured with TLS.
pub(crate) enum StreamAcceptor {
    /// Accept connections without TLS.
    Plain,
    /// Accept connections after a TLS 1.3 handshake.
    #[cfg(feature = "tls")]
    Tls {
        acceptor: Arc<tokio_rustls::TlsAcceptor>,
        handshake_timeout_secs: u64,
    },
    #[cfg(feature = "kcp-tls")]
    KcpTls {
        acceptor: Arc<tokio_rustls::TlsAcceptor>,
        handshake_timeout_secs: u64,
    },
    #[cfg(feature = "spate-tls")]
    SpateTls(Arc<tokio_rustls::TlsAcceptor>),
}

#[cfg(any(feature = "kcp-tls", feature = "spate-tls"))]
async fn accept_udp_tls<T>(
    acceptor: &tokio_rustls::TlsAcceptor,
    stream: T,
    ready_bytes: &[u8],
    label: &str,
    addr: SocketAddr,
) -> Option<tokio_rustls::TlsStream<TransportFlush<T>>>
where
    T: AsyncRead + AsyncWrite + FlushToTransport + Unpin,
{
    match acceptor.accept(TransportFlush(stream)).await {
        Ok(mut stream) => {
            use tokio::io::AsyncWriteExt;
            // TLS 1.3 clients need proof that the server accepted their final flight.
            let ready = async {
                stream.write_all(ready_bytes).await?;
                stream.flush().await
            }
            .await;
            if let Err(error) = ready {
                warn!("{label} TLS readiness with {addr} failed: {error}");
                return None;
            }
            Some(stream.into())
        },
        Err(error) => {
            warn!("{label} TLS handshake with {addr} failed: {error}");
            None
        },
    }
}
impl StreamAcceptor {
    #[cfg(all(feature = "server", feature = "spate-tls"))]
    pub(crate) fn spate_tls_acceptor(&self) -> Option<&Arc<tokio_rustls::TlsAcceptor>> {
        match self {
            Self::SpateTls(acceptor) => Some(acceptor),
            _ => None,
        }
    }

    /// Returns the configured TLS handshake deadline in seconds.
    #[cfg(feature = "tls")]
    pub(crate) fn handshake_timeout_secs(&self) -> u64 {
        match self {
            #[cfg(feature = "tls")]
            Self::Tls {
                handshake_timeout_secs,
                ..
            } => *handshake_timeout_secs,
            #[cfg(feature = "kcp-tls")]
            Self::KcpTls {
                handshake_timeout_secs,
                ..
            } => *handshake_timeout_secs,
            _ => crate::infrastructure::tls::tls_config::DEFAULT_HANDSHAKE_TIMEOUT_SECS,
        }
    }

    /// Wraps the given raw TCP stream, returning the ready-to-use transport.
    ///
    /// Returns `None` when the TLS handshake failed or timed out; the caller
    /// must drop the connection in that case.
    pub(crate) async fn accept(&self, stream: LynnStream, addr: SocketAddr) -> Option<LynnStream> {
        match self {
            Self::Plain => Some(stream),
            #[cfg(feature = "kcp-tls")]
            Self::KcpTls { acceptor, .. } => match stream {
                LynnStream::Kcp(stream) => accept_udp_tls(
                    acceptor,
                    stream,
                    crate::infrastructure::kcp::TLS_READY,
                    "KCP",
                    addr,
                )
                .await
                .map(|s| LynnStream::KcpTls(Box::new(s))),
                LynnStream::KcpTls(_) => Some(stream),
                _ => None,
            },
            #[cfg(feature = "spate-tls")]
            Self::SpateTls(acceptor) => match stream {
                LynnStream::Spate(stream) => accept_udp_tls(
                    acceptor,
                    *stream,
                    crate::infrastructure::spate::TLS_READY,
                    "Spate",
                    addr,
                )
                .await
                .map(|s| LynnStream::SpateTls(Box::new(s))),
                LynnStream::SpateTls(_) | LynnStream::SpateTlsMux(_) => Some(stream),
                _ => None,
            },
            #[cfg(feature = "tls")]
            Self::Tls {
                acceptor,
                handshake_timeout_secs,
            } => {
                let LynnStream::Plain(stream) = stream else {
                    warn!("TLS requires TCP");
                    return None;
                };
                let handshake = time::timeout(
                    Duration::from_secs(*handshake_timeout_secs),
                    acceptor.accept(stream),
                );
                match handshake.await {
                    Ok(Ok(tls_stream)) => Some(LynnStream::Tls(Box::new(tls_stream.into()))),
                    Ok(Err(e)) => {
                        warn!(
                            "TLS handshake with {} failed: {}, closing connection",
                            addr, e
                        );
                        None
                    },
                    Err(_) => {
                        warn!(
                            "TLS handshake with {} timed out after {}s, closing connection",
                            addr, handshake_timeout_secs
                        );
                        None
                    },
                }
            },
        }
    }
}

#[cfg(all(test, feature = "server"))]
mod transport_half_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn plain_transport_half_supports_vectored_write_and_records_exact_bytes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client_fut = tokio::net::TcpStream::connect(addr);
        let (server_res, client_res) = tokio::join!(listener.accept(), client_fut);
        let (server_tcp, _) = server_res.unwrap();
        let mut client_tcp = client_res.unwrap();

        let (_owner, tasks) = crate::application::server::server_tasks::ServerTasks::new();
        let (mut read_half, mut write_half, observer) =
            split_transport(LynnStream::Plain(server_tcp), tasks.connection());
        assert!(write_half.is_write_vectored());

        let recv_before = crate::infrastructure::metrics::metrics::METRICS
            .network
            .bytes_received_total
            .get();
        let sent_before = crate::infrastructure::metrics::metrics::METRICS
            .network
            .bytes_sent_total
            .get();

        client_tcp.write_all(b"hello").await.unwrap();
        let mut inbound = [0u8; 5];
        read_half.read_exact(&mut inbound).await.unwrap();
        assert_eq!(&inbound, b"hello");

        let slices = [IoSlice::new(b"foo"), IoSlice::new(b"barbaz")];
        let written = write_half.write_vectored(&slices).await.unwrap();
        assert!(written > 0);
        let mut outbound = vec![0u8; written];
        client_tcp.read_exact(&mut outbound).await.unwrap();
        assert_eq!(&outbound, &b"foobarbaz"[..written]);

        assert!(
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_received_total
                .get()
                >= recv_before + 5.0
        );
        assert!(
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_sent_total
                .get()
                >= sent_before + written as f64
        );

        assert!(!observer.is_closed());
        drop(read_half);
        assert!(!observer.is_closed());
        drop(write_half);
        observer.closed().await;
        assert!(observer.is_closed());
    }

    #[cfg(all(feature = "client", feature = "spate"))]
    #[tokio::test]
    async fn spate_single_stream_splits_without_bilock_and_preserves_observer_and_metrics() {
        use crate::infrastructure::spate::{Mode, SpateConfig, stream::SpateStream};

        let config = SpateConfig::default();
        let server_ep = spate_udp::Endpoint::bind_with_config(
            "127.0.0.1:0",
            config.effective_endpoint_config(Mode::Plain),
        )
        .await
        .unwrap();
        let addr = server_ep.local_addr().unwrap();
        let server_cfg = config.clone();
        let accept = tokio::spawn(async move {
            let conn = server_ep.accept().await.unwrap();
            let stream = SpateStream::accept(conn, &server_cfg, Mode::Plain)
                .await
                .unwrap();
            (server_ep, stream)
        });
        let mut client = tokio::time::timeout(
            Duration::from_secs(3),
            SpateStream::connect(addr, &config, Mode::Plain),
        )
        .await
        .unwrap()
        .unwrap();
        let (_server_ep, server_stream) = accept.await.unwrap();

        let (_owner, tasks) = crate::application::server::server_tasks::ServerTasks::new();
        let (mut read_half, mut write_half, observer) = split_transport(
            LynnStream::Spate(Box::new(server_stream)),
            tasks.connection(),
        );
        assert!(matches!(read_half, TransportReadHalf::SpateSingle(_)));
        assert!(matches!(write_half, TransportWriteHalf::SpateSingle(_)));

        let recv_before = crate::infrastructure::metrics::metrics::METRICS
            .network
            .bytes_received_total
            .get();
        let sent_before = crate::infrastructure::metrics::metrics::METRICS
            .network
            .bytes_sent_total
            .get();

        client.write_all(b"ping-spate").await.unwrap();
        client.flush().await.unwrap();
        let mut got = [0u8; 10];
        read_half.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"ping-spate");

        write_half.write_all(b"pong-spate").await.unwrap();
        write_half.flush().await.unwrap();
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"pong-spate");

        assert!(
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_received_total
                .get()
                >= recv_before + 10.0
        );
        assert!(
            crate::infrastructure::metrics::metrics::METRICS
                .network
                .bytes_sent_total
                .get()
                >= sent_before + 10.0
        );

        write_half.shutdown().await.unwrap();
        assert!(!observer.is_closed());
        drop(read_half);
        assert!(!observer.is_closed());
        drop(write_half);
        tokio::time::timeout(Duration::from_secs(3), observer.closed())
            .await
            .unwrap();
        assert!(observer.is_closed());
    }
}
