use std::{
    io,
    net::SocketAddr,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use spate_udp::{CertificateDer, Connection, Endpoint, EndpointConfig, Stream};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

pub const HELLO: &[u8] = b"\0lynn-spate/2";
pub const TLS_READY: &[u8] = b"\0lynn-spate-tls/ready";

pub struct SpatePeer {
    pub _endpoint: Endpoint,
    pub _connection: Connection,
    pub stream: Stream,
}

impl SpatePeer {
    #[allow(dead_code)]
    pub async fn connect_tls(addr: SocketAddr, cid: u64, ca_der: &[u8]) -> io::Result<Self> {
        Self::connect_with_config(addr, cid, tls_fast_config(ca_der)).await
    }

    pub async fn connect_with_config(
        addr: SocketAddr,
        cid: u64,
        config: EndpointConfig,
    ) -> io::Result<Self> {
        let bind = if addr.is_ipv6() {
            "[::]:0"
        } else {
            "127.0.0.1:0"
        };
        let endpoint = Endpoint::bind_with_config(bind, config).await?;
        let connection = endpoint.connect(addr, cid).await?;
        let mut stream = connection.open_stream(0).await?;
        stream.write_all(HELLO).await?;
        connection.flush().await?;
        let mut echo = [0; HELLO.len()];
        stream.read_exact(&mut echo).await?;
        assert_eq!(&echo, HELLO);
        let mut ready = [0; TLS_READY.len()];
        stream.read_exact(&mut ready).await?;
        assert_eq!(&ready, TLS_READY);
        Ok(Self {
            _endpoint: endpoint,
            _connection: connection,
            stream,
        })
    }

    #[allow(dead_code)]
    pub async fn shutdown(&mut self) -> io::Result<()> {
        self.stream.shutdown().await?;
        self._connection.flush().await
    }
}

pub fn tls_fast_config(ca_der: &[u8]) -> EndpointConfig {
    EndpointConfig {
        ack_delay: Duration::from_millis(1),
        ..EndpointConfig::default()
    }
    .with_server_name("127.0.0.1")
    .with_client_root_certs_der(&[CertificateDer::from(ca_der.to_vec())])
    .expect("valid test CA DER")
}

impl AsyncRead for SpatePeer {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for SpatePeer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
