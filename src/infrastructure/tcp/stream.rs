//! Transport stream abstraction.
//!
//! The reactor pipeline originally worked directly on `tokio::net::TcpStream`.
//! To support optional TLS while keeping the plain path unchanged, all
//! connection-handling code operates on `LynnStream`, a thin enum over the
//! plain TCP stream and the TLS-wrapped stream.

use std::{
    io,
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

/// A boxed dynamic write half used by `LynnUser`, so the clients map does not
/// depend on the concrete transport type.
pub(crate) type BoxedWriteHalf = Box<dyn AsyncWrite + Send + Unpin>;

/// A boxed dynamic read half handed to the per-connection read loop.
pub(crate) type BoxedReadHalf = Box<dyn AsyncRead + Send + Unpin>;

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
    _active: crate::application::server::server_shutdown::ActivityGuard,
}

#[cfg(feature = "server")]
struct PlainReadHalf {
    // Field order guarantees the socket closes before observers/drain barriers fire.
    inner: tokio::net::tcp::OwnedReadHalf,
    received: prometheus::Counter,
    _guard: Arc<SessionCloseGuard>,
}

#[cfg(feature = "server")]
impl AsyncRead for PlainReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) {
            this.received.inc_by((buf.filled().len() - before) as f64);
        }
        result
    }
}

#[cfg(feature = "server")]
struct PlainWriteHalf {
    // Field order guarantees the socket closes before observers/drain barriers fire.
    inner: tokio::net::tcp::OwnedWriteHalf,
    sent: prometheus::Counter,
    _guard: Arc<SessionCloseGuard>,
}

#[cfg(feature = "server")]
impl AsyncWrite for PlainWriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = &result {
            this.sent.inc_by(*written as f64);
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Splits a transport into a boxed read half (for the per-connection read
/// loop) and a boxed write half (for the clients-map writer task).
#[cfg(feature = "server")]
pub(crate) fn split_transport(
    stream: LynnStream,
    active: crate::application::server::server_shutdown::ActivityGuard,
) -> (
    BoxedReadHalf,
    BoxedWriteHalf,
    crate::domain::model::session::SessionObserver,
) {
    let (completion, observer) = crate::domain::model::session::SessionObserver::new();
    #[allow(
        irrefutable_let_patterns,
        reason = "additional LynnStream variants are enabled by optional transport features"
    )]
    if let LynnStream::Plain(tcp) = stream {
        let metrics = &crate::infrastructure::metrics::metrics::METRICS.network;
        let guard = Arc::new(SessionCloseGuard {
            _completion: completion,
            _active: active,
        });
        let (read_half, write_half) = tcp.into_split();
        return (
            Box::new(PlainReadHalf {
                inner: read_half,
                received: metrics.bytes_received_total.clone(),
                _guard: Arc::clone(&guard),
            }),
            Box::new(PlainWriteHalf {
                inner: write_half,
                sent: metrics.bytes_sent_total.clone(),
                _guard: guard,
            }),
            observer,
        );
    }
    #[cfg(feature = "kcp")]
    let observer = match &stream {
        LynnStream::Kcp(stream) => observer.with_driver(stream.completion()),
        #[cfg(feature = "kcp-tls")]
        LynnStream::KcpTls(stream) => observer.with_driver(stream.get_ref().0.completion()),
        _ => observer,
    };
    #[cfg(feature = "spate")]
    let observer = match &stream {
        LynnStream::Spate(stream) => observer.with_spate_driver(stream.completion()),
        #[cfg(feature = "spate-tls")]
        LynnStream::SpateTls(stream) => observer.with_spate_driver(stream.get_ref().0.completion()),
        #[cfg(feature = "spate-tls")]
        LynnStream::SpateTlsMux(stream) => observer.with_spate_driver(stream.completion()),
        _ => observer,
    };
    let stream = crate::infrastructure::metrics::transport::MeasuredIo::new(stream);
    let stream = super::session_io::SessionIo::new(stream, completion, active);
    let (read_half, write_half) = tokio::io::split(stream);
    (Box::new(read_half), Box::new(write_half), observer)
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
