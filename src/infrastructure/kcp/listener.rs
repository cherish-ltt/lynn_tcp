use std::{collections::HashMap, io, net::SocketAddr, sync::Arc, time::Duration};

use bytes::{Bytes, BytesMut};
use kcp_ovo::KcpCmd;
#[cfg(test)]
use kcp_ovo::helper::KcpPacketHeader;
use tokio::{net::UdpSocket, sync::mpsc, time::interval};

const KCP_RECV_SLAB_CAPACITY: usize = 64 * 1024;

use crate::{
    application::server::lynn_server::ReactorEventSender,
    application::server::server_tasks::ServerTasks,
    infrastructure::{
        connection::connection_limiter::{ConnectionLimiter, ConnectionPermits},
        tcp::{reactor::ReactorEvent, stream::LynnStream},
    },
};

#[cfg(test)]
use super::HELLO;
use super::{KcpConfig, Mode, stream::KcpStream, validate_datagram};

#[cfg(test)]
#[path = "listener_tests.rs"]
mod tests;

pub(crate) struct KcpListener {
    socket: Arc<UdpSocket>,
    config: KcpConfig,
    mode: Mode,
}

impl KcpListener {
    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub(crate) async fn bind(addr: &str, config: KcpConfig, mode: Mode) -> io::Result<Self> {
        Ok(Self {
            socket: Arc::new(UdpSocket::bind(addr).await?),
            config,
            mode,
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
        #[cfg(feature = "kcp-tls")] acceptor: Arc<
            crate::infrastructure::tcp::stream::StreamAcceptor,
        >,
        tasks: ServerTasks,
        #[cfg(feature = "kcp-tls")] max_handshakes: usize,
    ) {
        use crate::infrastructure::metrics::transport::ConnectionObservation;
        use std::sync::atomic::{AtomicUsize, Ordering};
        #[cfg(feature = "kcp-tls")]
        let handshakes = Arc::new(tokio::sync::Semaphore::new(max_handshakes));
        let count = Arc::new(AtomicUsize::new(0));
        let mut sessions: HashMap<SocketAddr, (u32, mpsc::Sender<Bytes>)> = HashMap::new();
        let recv_cap = (self.config.protocol.mtu as usize)
            .saturating_add(1)
            .min(65536);
        let slab_capacity = KCP_RECV_SLAB_CAPACITY.max(recv_cap);
        let mut slab = BytesMut::with_capacity(slab_capacity);
        let mut cleanup = interval(Duration::from_millis(100));
        loop {
            slab.clear();
            if slab.capacity() < recv_cap && !slab.try_reclaim(slab_capacity) {
                slab = BytesMut::with_capacity(slab_capacity);
            }
            let received = tokio::select! {
                _ = cleanup.tick() => { sessions.retain(|_, (_, tx)| !tx.is_closed()); continue; },
                received = self.socket.recv_buf_from(&mut slab) => received,
            };
            let (n, addr) = match received {
                Ok(value) => value,
                Err(error) => {
                    tracing::warn!("KCP listener receive: {error}");
                    continue;
                },
            };
            let packet = &slab[..n];
            let Some((header, payload, single_segment)) =
                validate_datagram(packet, self.config.protocol.mtu as usize, None)
            else {
                continue;
            };
            if header.conv == 0 {
                continue;
            }
            if sessions.get(&addr).is_some_and(|(_, tx)| tx.is_closed()) {
                sessions.remove(&addr);
            }
            if let Some((conv, tx)) = sessions.get(&addr) {
                if *conv == header.conv
                    && let Ok(slot) = tx.try_reserve()
                {
                    // Queue overflow drops UDP input; KCP retransmission supplies backpressure recovery.
                    slot.send(slab.split_to(n).freeze());
                }
                continue;
            }
            if !single_segment
                || header.cmd != KcpCmd::Push
                || header.sn != 0
                || header.frg != 0
                || payload != self.mode.hello()
            {
                continue;
            }
            if tasks.is_draining() {
                continue;
            }
            #[cfg(feature = "kcp-tls")]
            let admission = tokio::time::Instant::now();
            #[cfg(feature = "kcp-tls")]
            let handshake_permit = if matches!(self.mode, Mode::Tls) {
                match handshakes.clone().try_acquire_owned() {
                    Ok(permit) => Some(permit),
                    Err(_) => continue,
                }
            } else {
                None
            };
            let mut permit = ConnectionPermits {
                global: None,
                per_ip: None,
                observation: Some(ConnectionObservation::accepted()),
            };
            if let Some(max) = max {
                if count
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                        (n < max).then_some(n + 1)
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
            let (tx, rx) = mpsc::channel(self.config.packet_queue_size);
            let mut stream = match KcpStream::start_bytes(
                self.socket.clone(),
                addr,
                header.conv,
                self.config.clone(),
                self.mode,
                Some(rx),
            ) {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::warn!("KCP setup: {error}");
                    continue;
                },
            };
            stream.track_server_worker(&tasks);
            let Ok(slot) = tx.try_reserve() else {
                continue;
            };
            slot.send(slab.split_to(n).freeze());
            sessions.insert(addr, (header.conv, tx));
            #[cfg(feature = "kcp-tls")]
            if let Some(handshake_permit) = handshake_permit {
                let acceptor = acceptor.clone();
                let queue = queue.clone();
                let setup_tasks = tasks.clone();
                let handshake_timeout_secs = acceptor.handshake_timeout_secs();
                tasks.spawn(async move {
                    let _handshake_permit = handshake_permit;
                    let deadline = admission + Duration::from_secs(handshake_timeout_secs);
                    let handshake = tokio::select! {
                        biased;
                        _ = setup_tasks.draining() => return,
                        handshake = tokio::time::timeout_at(
                            deadline,
                            acceptor.accept(LynnStream::Kcp(stream), addr),
                        ) => handshake,
                    };
                    match handshake {
                        Ok(Some(stream)) => {
                            let Some(_admission) = setup_tasks.try_admit() else {
                                return;
                            };
                            queue.push(ReactorEvent::crate_new_socket_event(stream, addr, permit))
                        },
                        Ok(None) => {},
                        Err(_) => tracing::warn!("KCP TLS handshake with {addr} timed out"),
                    }
                });
                continue;
            }
            queue.push(ReactorEvent::crate_new_socket_event(
                LynnStream::Kcp(stream),
                addr,
                permit,
            ));
        }
    }
}
