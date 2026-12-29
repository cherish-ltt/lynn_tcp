use std::{
    future::Future,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use crossbeam_deque::{Injector, Steal};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{Notify, Semaphore},
};
use tracing::{info, warn};

use crate::infrastructure::connection::{
    connection_limiter::{ConnectionLimiter, ConnectionPermits},
    lifecycle::TaskLifecycle,
};
use crate::infrastructure::metrics::transport::ConnectionObservation;
use crate::infrastructure::tcp::stream::{LynnStream, StreamAcceptor};
use crate::infrastructure::tcp::tcp_socket_config::TcpSocketConfig;

#[cfg(test)]
#[path = "reactor_middleware_tests.rs"]
mod middleware_tests;

pub(crate) struct AcceptedSocket {
    pub(crate) socket: LynnStream,
    pub(crate) addr: SocketAddr,
    pub(crate) permit: ConnectionPermits,
}

pub(crate) struct ReactorEvent {
    accepted: AcceptedSocket,
}

impl ReactorEvent {
    #[inline(always)]
    pub(crate) fn crate_new_socket_event(
        socket: LynnStream,
        addr: SocketAddr,
        permit: ConnectionPermits,
    ) -> Self {
        Self {
            accepted: AcceptedSocket {
                socket,
                addr,
                permit,
            },
        }
    }
}

/// Event-driven queue for reactor dispatch, backed by a crossbeam injector and Tokio notify.
#[derive(Clone)]
pub(crate) struct ReactorEventSender(Arc<(Injector<ReactorEvent>, Notify)>);

impl ReactorEventSender {
    pub(crate) fn new() -> Self {
        Self(Arc::new((Injector::new(), Notify::new())))
    }

    #[inline(always)]
    pub(crate) fn push(&self, event: ReactorEvent) {
        self.0.0.push(event);
        self.0.1.notify_one();
    }

    fn try_pop(&self) -> Option<ReactorEvent> {
        loop {
            match self.0.0.steal() {
                Steal::Success(event) => return Some(event),
                Steal::Empty => return None,
                Steal::Retry => continue,
            }
        }
    }

    pub(crate) async fn pop(&self) -> ReactorEvent {
        loop {
            if let Some(event) = self.try_pop() {
                return event;
            }
            let notified = self.0.1.notified();
            if let Some(event) = self.try_pop() {
                return event;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    pub(crate) fn steal(&self) -> Steal<ReactorEvent> {
        self.0.0.steal()
    }

    #[cfg(all(test, any(feature = "kcp", feature = "spate")))]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.0.is_empty()
    }

    #[cfg(all(test, any(feature = "kcp", feature = "spate")))]
    pub(crate) fn len(&self) -> usize {
        self.0.0.len()
    }
}

/// Event-driven dispatcher for accepted sockets.
pub(crate) struct EventManager {
    global_queue: ReactorEventSender,
    tasks: TaskLifecycle,
}

impl EventManager {
    pub(crate) fn new(tasks: TaskLifecycle) -> Self {
        Self {
            global_queue: ReactorEventSender::new(),
            tasks,
        }
    }

    pub(crate) fn run<H, Fut>(
        &self,
        stream_acceptor: Arc<StreamAcceptor>,
        taskpool_size: usize,
        on_connection: H,
    ) where
        H: Fn(LynnStream, SocketAddr, ConnectionPermits, Arc<Semaphore>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let setup_slots = Arc::new(Semaphore::new(taskpool_size));
        let exec_slots = Arc::new(Semaphore::new(taskpool_size));
        let global_queue = self.global_queue.clone();
        let tasks = self.tasks.clone();
        let on_connection = Arc::new(on_connection);

        self.tasks.spawn(async move {
            #[cfg(feature = "tls")]
            let isolate_handshake = matches!(stream_acceptor.as_ref(), StreamAcceptor::Tls { .. });
            #[cfg(not(feature = "tls"))]
            let isolate_handshake = false;

            loop {
                let AcceptedSocket {
                    socket,
                    addr,
                    permit,
                } = global_queue.pop().await.accepted;
                if tasks.is_draining() {
                    continue;
                }
                if !isolate_handshake {
                    let stream = tokio::select! {
                        biased;
                        _ = tasks.draining() => continue,
                        s = stream_acceptor.accept(socket, addr) => s,
                    };
                    let Some(stream) = stream else { continue };
                    on_connection(stream, addr, permit, exec_slots.clone()).await;
                    continue;
                }
                let setup_permit = match setup_slots.clone().try_acquire_owned() {
                    Ok(p) => p,
                    Err(_) => {
                        warn!("TLS handshake capacity reached, rejecting {addr}");
                        continue;
                    },
                };
                let (acceptor, task_slots, setup_tasks, on_connection) = (
                    stream_acceptor.clone(),
                    exec_slots.clone(),
                    tasks.clone(),
                    on_connection.clone(),
                );
                tasks.spawn(async move {
                    let _setup_permit = setup_permit;
                    let stream = tokio::select! {
                        biased;
                        _ = setup_tasks.draining() => return,
                        s = acceptor.accept(socket, addr) => s,
                    };
                    let Some(stream) = stream else { return };
                    on_connection(stream, addr, permit, task_slots).await;
                });
            }
        });
    }

    pub(crate) fn get_global_queue(&self) -> ReactorEventSender {
        self.global_queue.clone()
    }
}

fn configure_accepted_socket(socket: &TcpStream, addr: SocketAddr, cfg: &TcpSocketConfig) {
    if let Err(e) = socket.set_nodelay(cfg.nodelay) {
        warn!("Failed to set TCP_NODELAY for {addr}: {e}, using default");
    }
    if !(cfg.keepalive_enabled || cfg.recv_buffer_size > 0 || cfg.send_buffer_size > 0) {
        return;
    }
    let sock_ref = socket2::SockRef::from(socket);
    if cfg.keepalive_enabled {
        let ka = socket2::TcpKeepalive::new()
            .with_time(std::time::Duration::from_secs(cfg.keepalive_time_secs));
        if let Err(e) = sock_ref.set_tcp_keepalive(&ka) {
            warn!("Failed to set keep-alive for {addr}: {e}, using default");
        }
    }
    if cfg.recv_buffer_size > 0
        && let Err(e) = sock_ref.set_recv_buffer_size(cfg.recv_buffer_size)
    {
        warn!("Failed to set recv buffer size for {addr}: {e}, using default");
    }
    if cfg.send_buffer_size > 0
        && let Err(e) = sock_ref.set_send_buffer_size(cfg.send_buffer_size)
    {
        warn!("Failed to set send buffer size for {addr}: {e}, using default");
    }
}

pub(crate) struct CoreReactor {
    tasks: TaskLifecycle,
}

impl CoreReactor {
    async fn accept_one(
        &self,
        tcp_listener: &TcpListener,
        allow_max_connections: Option<&usize>,
        connection_count: &Arc<AtomicUsize>,
        connection_limiter: &Option<(&u64, &usize, Arc<ConnectionLimiter>)>,
        tcp_config: &TcpSocketConfig,
    ) -> Option<(TcpStream, SocketAddr, ConnectionPermits)> {
        match tcp_listener.accept().await {
            Ok((mut socket, addr)) => {
                let mut permit = ConnectionPermits {
                    observation: Some(ConnectionObservation::accepted()),
                    global: None,
                    per_ip: None,
                };
                if let Some(max) = allow_max_connections {
                    if connection_count
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |c| {
                            (c < *max).then(|| c + 1)
                        })
                        .is_err()
                    {
                        warn!("Global connection limit reached, rejecting {addr}");
                        return None;
                    }
                    permit.global = Some(connection_count.clone());
                }
                configure_accepted_socket(&socket, addr, tcp_config);
                if let Some((_, _, limiter)) = connection_limiter {
                    permit.per_ip = limiter.acquire(addr.ip()).await;
                    if permit.per_ip.is_none() {
                        warn!("Connection from {addr} rejected by connection limiter");
                        let _ = socket.shutdown().await;
                        return None;
                    }
                }
                self.tasks.try_admit()?;
                info!("Accepted connection from: {addr}");
                Some((socket, addr, permit))
            },
            Err(e) => {
                warn!("Failed to accept connection, server run next, e :{e}");
                None
            },
        }
    }

    pub(crate) async fn run(
        &self,
        tcp_listener: TcpListener,
        allow_max_connections: Option<&usize>,
        global_queue: ReactorEventSender,
        connection_limiter: Option<(&u64, &usize, Arc<ConnectionLimiter>)>,
        tcp_config: TcpSocketConfig,
    ) {
        let connection_count = Arc::new(AtomicUsize::new(0));
        loop {
            if let Some((socket, addr, permit)) = self
                .accept_one(
                    &tcp_listener,
                    allow_max_connections,
                    &connection_count,
                    &connection_limiter,
                    &tcp_config,
                )
                .await
            {
                global_queue.push(ReactorEvent::crate_new_socket_event(
                    LynnStream::Plain(socket),
                    addr,
                    permit,
                ));
            }
        }
    }

    /// Direct plain-TCP accept loop that bypasses the crossbeam `Injector` + `Notify`
    /// handoff task while preserving identical draining, limiter, and permit semantics.
    #[allow(
        clippy::too_many_arguments,
        reason = "direct accept loop mirrors CoreReactor::run plus exec_slots and callback"
    )]
    pub(crate) async fn run_direct<H, Fut>(
        &self,
        tcp_listener: TcpListener,
        allow_max_connections: Option<&usize>,
        connection_limiter: Option<(&u64, &usize, Arc<ConnectionLimiter>)>,
        tcp_config: TcpSocketConfig,
        exec_slots: Arc<Semaphore>,
        on_connection: H,
    ) where
        H: Fn(LynnStream, SocketAddr, ConnectionPermits, Arc<Semaphore>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let connection_count = Arc::new(AtomicUsize::new(0));
        loop {
            if let Some((socket, addr, permit)) = self
                .accept_one(
                    &tcp_listener,
                    allow_max_connections,
                    &connection_count,
                    &connection_limiter,
                    &tcp_config,
                )
                .await
            {
                if self.tasks.is_draining() {
                    continue;
                }
                on_connection(LynnStream::Plain(socket), addr, permit, exec_slots.clone()).await;
            }
        }
    }
}

pub(crate) struct TcpReactor {
    core_reactor: CoreReactor,
    event_manager: EventManager,
}

impl TcpReactor {
    pub(crate) fn new(tasks: TaskLifecycle) -> Self {
        Self {
            core_reactor: CoreReactor {
                tasks: tasks.clone(),
            },
            event_manager: EventManager::new(tasks),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "reactor coordinates transport listener, acceptor, limiter and connection callback"
    )]
    pub(crate) async fn start<H, Fut>(
        &self,
        stream_acceptor: Arc<StreamAcceptor>,
        taskpool_size: usize,
        listener: crate::infrastructure::tcp::listener::TransportListener,
        allow_max_connections: Option<&usize>,
        connection_limiter: Option<(&u64, &usize, Arc<ConnectionLimiter>)>,
        tcp_config: TcpSocketConfig,
        on_ready: impl FnOnce(),
        on_connection: H,
    ) where
        H: Fn(LynnStream, SocketAddr, ConnectionPermits, Arc<Semaphore>) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        #[cfg(feature = "tls")]
        let is_plain_acceptor = matches!(stream_acceptor.as_ref(), StreamAcceptor::Plain);
        #[cfg(not(feature = "tls"))]
        let is_plain_acceptor = true;

        let listener = match listener {
            crate::infrastructure::tcp::listener::TransportListener::Tcp(tcp_listener)
                if is_plain_acceptor =>
            {
                if let Some((rate_limit, _, limiter)) = &connection_limiter
                    && **rate_limit > 0
                {
                    self.event_manager.tasks.spawn(limiter.clone().cleanup());
                }
                on_ready();
                let exec_slots = Arc::new(Semaphore::new(taskpool_size));
                tokio::select! {
                    biased;
                    _ = self.event_manager.tasks.draining() => {},
                    _ = self.core_reactor.run_direct(
                        tcp_listener,
                        allow_max_connections,
                        connection_limiter,
                        tcp_config,
                        exec_slots,
                        on_connection,
                    ) => {},
                }
                return std::future::pending().await;
            },
            other => other,
        };

        #[cfg(any(feature = "kcp-tls", feature = "spate-tls"))]
        let listener_acceptor = stream_acceptor.clone();
        self.event_manager
            .run(stream_acceptor, taskpool_size, on_connection);

        if let Some((rate_limit, _, limiter)) = &connection_limiter
            && **rate_limit > 0
        {
            self.event_manager.tasks.spawn(limiter.clone().cleanup());
        }
        on_ready();

        #[cfg(not(any(feature = "kcp", feature = "spate")))]
        let tcp_listener = {
            let crate::infrastructure::tcp::listener::TransportListener::Tcp(listener) = listener;
            listener
        };
        #[cfg(any(feature = "kcp", feature = "spate"))]
        let tcp_listener = match listener {
            crate::infrastructure::tcp::listener::TransportListener::Tcp(listener) => listener,
            #[cfg(feature = "kcp")]
            crate::infrastructure::tcp::listener::TransportListener::Kcp(listener) => {
                listener
                    .run(
                        allow_max_connections.copied(),
                        connection_limiter.map(|(_, _, l)| l),
                        self.event_manager.get_global_queue(),
                        #[cfg(feature = "kcp-tls")]
                        listener_acceptor,
                        self.event_manager.tasks.clone(),
                        #[cfg(feature = "kcp-tls")]
                        taskpool_size,
                    )
                    .await;
                return;
            },
            #[cfg(feature = "spate")]
            crate::infrastructure::tcp::listener::TransportListener::Spate(listener) => {
                listener
                    .run(
                        allow_max_connections.copied(),
                        connection_limiter.map(|(_, _, l)| l),
                        self.event_manager.get_global_queue(),
                        #[cfg(feature = "spate-tls")]
                        listener_acceptor,
                        self.event_manager.tasks.clone(),
                        taskpool_size,
                    )
                    .await;
                return;
            },
        };
        tokio::select! {
            biased;
            _ = self.event_manager.tasks.draining() => {},
            _ = self.core_reactor.run(
                tcp_listener,
                allow_max_connections,
                self.event_manager.get_global_queue(),
                connection_limiter,
                tcp_config,
            ) => {},
        }
        std::future::pending().await
    }
}
