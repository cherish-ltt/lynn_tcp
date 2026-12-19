use std::{
    future::Future,
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use spate_udp::{Connection, Endpoint, Stream};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
};

use super::{Mode, STREAM_ID, SpateConfig};

type Flush = Pin<Box<dyn Future<Output = io::Result<()>> + Send>>;

pub(crate) struct SpateStream {
    flush: Option<Flush>,
    shutdown_flush: Option<Flush>,
    stream: Stream,
    connection: Connection,
    _endpoint: Option<Endpoint>,
    completion: watch::Sender<()>,
    flush_timeout: Option<Duration>,
    shutdown_done: bool,
}

impl SpateStream {
    fn new(
        stream: Stream,
        connection: Connection,
        endpoint: Option<Endpoint>,
        flush_timeout: Option<Duration>,
    ) -> Self {
        Self {
            flush: None,
            shutdown_flush: None,
            stream,
            connection,
            _endpoint: endpoint,
            completion: watch::channel(()).0,
            flush_timeout,
            shutdown_done: false,
        }
    }

    #[cfg(feature = "server")]
    pub(crate) async fn accept(
        connection: Connection,
        flush_timeout: Option<Duration>,
        mode: Mode,
    ) -> io::Result<Self> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let Some(mut stream) = connection.accept_stream().await else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Spate connection closed before stream",
            ));
        };
        if stream.stream_id() != STREAM_ID {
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
        connection.flush().await?;
        Ok(Self::new(stream, connection, None, flush_timeout))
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
        let endpoint = Endpoint::bind_with_config(bind, config.endpoint.clone()).await?;
        let cid = {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u128(u128::from(endpoint.local_addr()?.port()));
            hasher.finish().max(1)
        };
        let connection = endpoint.connect(peer, cid).await?;
        let mut stream = connection.open_stream(STREAM_ID).await?;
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
        Ok(Self::new(
            stream,
            connection,
            Some(endpoint),
            config.flush_timeout,
        ))
    }

    #[cfg(feature = "server")]
    pub(crate) fn completion(&self) -> watch::Receiver<()> {
        self.completion.subscribe()
    }

    fn flush_future(connection: &Connection, timeout: Option<Duration>) -> Flush {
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
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for SpateStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.stream).poll_write(cx, buf);
        if matches!(result, Poll::Ready(Ok(written)) if written > 0) {
            self.flush = None;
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

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.shutdown_done {
            return Poll::Ready(Ok(()));
        }
        std::task::ready!(Pin::new(&mut self.stream).poll_shutdown(cx))?;
        let this = self.get_mut();
        this.flush = None;
        if this.shutdown_flush.is_none() {
            this.shutdown_flush = Some(Self::flush_future(&this.connection, this.flush_timeout));
        }
        let result = this.shutdown_flush.as_mut().unwrap().as_mut().poll(cx);
        if let Poll::Ready(Ok(())) = &result {
            this.shutdown_flush = None;
            this.shutdown_done = true;
        }
        result
    }
}
