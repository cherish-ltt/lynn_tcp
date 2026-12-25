use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use spate_udp::Endpoint;
use tokio::sync::Semaphore;
use tracing::warn;

use crate::{
    application::server::{lynn_server::ReactorEventSender, server_tasks::ServerTasks},
    infrastructure::{
        connection::connection_limiter::{ConnectionLimiter, ConnectionPermits},
        metrics::transport::ConnectionObservation,
        tcp::{reactor::ReactorEvent, stream::LynnStream},
    },
};

#[cfg(feature = "spate-tls")]
use crate::infrastructure::tcp::stream::StreamAcceptor;

#[cfg(feature = "spate-tls")]
use super::tls_mux::SpateTlsMuxStream;
use super::{Mode, SpateConfig, stream::SpateStream};

pub(crate) struct SpateListener {
    endpoint: Endpoint,
    config: Box<SpateConfig>,
    mode: Mode,
    #[cfg(feature = "spate-tls")]
    marks: (u16, u16),
}

impl SpateListener {
    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.endpoint.local_addr()
    }

    #[cfg(test)]
    pub(crate) async fn bind(
        addr: &str,
        config: SpateConfig,
        max_connections: Option<usize>,
        mode: Mode,
    ) -> io::Result<Self> {
        Self::bind_with_marks(
            addr,
            config,
            max_connections,
            mode,
            (
                crate::const_config::DEFAULT_MESSAGE_HEADER_MARK,
                crate::const_config::DEFAULT_MESSAGE_TAIL_MARK,
            ),
        )
        .await
    }

    pub(crate) async fn bind_with_marks(
        addr: &str,
        config: SpateConfig,
        max_connections: Option<usize>,
        mode: Mode,
        marks: (u16, u16),
    ) -> io::Result<Self> {
        #[cfg(not(feature = "spate-tls"))]
        let _ = marks;
        let mut endpoint = config.effective_endpoint_config(mode);
        if let Some(max) = max_connections {
            endpoint.max_connections = endpoint.max_connections.min(max.max(1));
        }
        Ok(Self {
            endpoint: Endpoint::bind_with_config(addr, endpoint).await?,
            config: Box::new(config),
            mode,
            #[cfg(feature = "spate-tls")]
            marks,
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "listener owns transport admission and bounded TLS setup"
    )]
    pub(crate) async fn run(
        self,
        max: Option<usize>,
        limiter: Option<Arc<ConnectionLimiter>>,
        queue: ReactorEventSender,
        #[cfg(feature = "spate-tls")] acceptor: Arc<StreamAcceptor>,
        tasks: ServerTasks,
        max_handshakes: usize,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let handshakes = Arc::new(Semaphore::new(max_handshakes));
        let count = Arc::new(AtomicUsize::new(0));
        let mut draining = tasks.is_draining();
        loop {
            let connection = if draining {
                self.endpoint.accept().await
            } else {
                tokio::select! {
                    biased;
                    _ = tasks.draining() => {
                        draining = true;
                        continue;
                    },
                    connection = self.endpoint.accept() => connection,
                }
            };
            let Some(connection) = connection else {
                warn!("Spate listener stopped accepting connections");
                return;
            };
            if draining || tasks.is_draining() {
                drop(connection);
                continue;
            }
            let admission = tokio::time::Instant::now();
            let Ok(handshake_permit) = handshakes.clone().try_acquire_owned() else {
                warn!(
                    "Spate handshake capacity reached, rejecting {}",
                    connection.peer_addr()
                );
                drop(connection);
                continue;
            };
            let addr = connection.peer_addr();
            let mut permit = ConnectionPermits {
                global: None,
                per_ip: None,
                observation: Some(ConnectionObservation::accepted()),
            };
            if let Some(max) = max {
                if count
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                        (current < max).then_some(current + 1)
                    })
                    .is_err()
                {
                    continue;
                }
                permit.global = Some(count.clone());
            }
            if let Some(limiter) = &limiter {
                permit.per_ip = tokio::select! {
                    biased;
                    _ = tasks.draining() => continue,
                    permit = limiter.acquire(addr.ip()) => permit,
                };
                if permit.per_ip.is_none() {
                    continue;
                }
            }
            let Some(_admission) = tasks.try_admit() else {
                continue;
            };
            let queue = queue.clone();
            let setup_tasks = tasks.clone();
            let config = (*self.config).clone();
            let mode = self.mode;
            #[cfg(feature = "spate-tls")]
            let acceptor = acceptor.clone();
            #[cfg(feature = "spate-tls")]
            let marks = self.marks;
            tasks.spawn(async move {
                let _handshake_permit = handshake_permit;
                let deadline = admission + Duration::from_secs(config.handshake_timeout_secs);
                let handshake = tokio::select! {
                    biased;
                    _ = setup_tasks.draining() => return,
                    result = tokio::time::timeout_at(deadline, async {
                        #[cfg(feature = "spate-tls")]
                        if matches!(mode, Mode::TlsMux) {
                            let Some(tls_acceptor) = acceptor.spate_tls_acceptor() else {
                                return Err(io::Error::new(
                                    io::ErrorKind::InvalidInput,
                                    "missing Spate TLS acceptor",
                                ));
                            };
                            let stream = SpateTlsMuxStream::accept(
                                connection,
                                &config,
                                tls_acceptor,
                                marks,
                            )
                            .await?;
                            return Ok(Some(LynnStream::SpateTlsMux(Box::new(stream))));
                        }
                        let stream = SpateStream::accept(connection, &config, mode).await?;
                        #[cfg(feature = "spate-tls")]
                        if matches!(mode, Mode::Tls) {
                            return Ok(acceptor.accept(LynnStream::Spate(Box::new(stream)), addr).await);
                        }
                        Ok::<_, io::Error>(Some(LynnStream::Spate(Box::new(stream))))
                    }) => result,
                };
                match handshake {
                    Ok(Ok(Some(stream))) => {
                        let Some(_admission) = setup_tasks.try_admit() else {
                            return;
                        };
                        queue.push(ReactorEvent::crate_new_socket_event(stream, addr, permit));
                    },
                    Ok(Ok(None)) => {},
                    Ok(Err(error)) => warn!("Spate handshake with {addr} failed: {error}"),
                    Err(_) => warn!("Spate handshake with {addr} timed out"),
                }
            });
        }
    }
}
