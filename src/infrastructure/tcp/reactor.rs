use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::SystemTime,
};

use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::{RwLock, Semaphore},
};
use tracing::{error, info, warn};

use crate::application::server::lynn_server::{ReactorEventSender, TaskBodyOutChannel};
use crate::application::server::server_common::{
    add_client, check_handler_result, read_connection,
};
use crate::application::server::server_tasks::ServerTasks;
use crate::domain::model::lynn_user::ClientsStructType;
use crate::domain::routing::router::LynnRouter;
use crate::domain::state::state_registry::StateRegistry;
use crate::infrastructure::connection::connection_limiter::{ConnectionLimiter, ConnectionPermits};
use crate::infrastructure::metrics::{metrics::METRICS, transport::ConnectionObservation};
use crate::infrastructure::tcp::stream::{LynnStream, StreamAcceptor};
use crate::infrastructure::tcp::tcp_socket_config::TcpSocketConfig;

#[cfg(test)]
#[path = "reactor_middleware_tests.rs"]
mod middleware_tests;

/// Reactor event type
enum EventType {
    NewSocket((LynnStream, core::net::SocketAddr, ConnectionPermits)),
    ExecuteTask(TaskBodyOutChannel),
}

/// Event for the reactor system
pub(crate) struct ReactorEvent {
    event_type: EventType,
}

impl ReactorEvent {
    #[inline(always)]
    fn new_with_event_type(event_type: EventType) -> Self {
        Self { event_type }
    }

    #[inline(always)]
    pub(crate) fn crate_new_socket_event(
        socket: LynnStream,
        addr: core::net::SocketAddr,
        permit: ConnectionPermits,
    ) -> Self {
        ReactorEvent::new_with_event_type(EventType::NewSocket((socket, addr, permit)))
    }

    #[inline(always)]
    pub(crate) fn crate_execute_task_event(task_body: TaskBodyOutChannel) -> Self {
        ReactorEvent::new_with_event_type(EventType::ExecuteTask(task_body))
    }
}

/// Event manager - event-driven dispatcher for accepted sockets and queued handler tasks
pub(crate) struct EventManager {
    global_queue: ReactorEventSender,
    states: Arc<StateRegistry>,
    tasks: ServerTasks,
}

impl EventManager {
    pub(crate) fn new(states: Arc<StateRegistry>, tasks: ServerTasks) -> Self {
        EventManager {
            global_queue: ReactorEventSender::new(),
            states,
            tasks,
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Transport orchestration passes independent connection resources explicitly"
    )]
    pub(crate) fn run(
        &self,
        clients: ClientsStructType,
        server_single_process_permit: &usize,
        message_header_mark: u16,
        message_tail_mark: u16,
        lynn_router: Arc<LynnRouter>,
        reactor_event_sender: ReactorEventSender,
        server_max_reactor_taskpool_size: &usize,
        stream_acceptor: Arc<StreamAcceptor>,
        read_timeout_secs: u64,
        write_timeout_secs: u64,
    ) {
        let taskpool_size = *server_max_reactor_taskpool_size;
        let setup_slots = Arc::new(Semaphore::new(taskpool_size));
        let exec_slots = Arc::new(Semaphore::new(taskpool_size));
        let server_single_process_permit = *server_single_process_permit;
        let global_queue = self.global_queue.clone();
        let states = self.states.clone();
        let tasks = self.tasks.clone();

        self.tasks.spawn(async move {
            loop {
                let event = global_queue.pop().await;
                match event.event_type {
                    EventType::NewSocket((socket, addr, permit)) => {
                        if tasks.is_draining() {
                            continue;
                        }
                        #[cfg(feature = "tls")]
                        let isolate_handshake =
                            matches!(stream_acceptor.as_ref(), StreamAcceptor::Tls(_));
                        #[cfg(not(feature = "tls"))]
                        let isolate_handshake = false;
                        let setup_permit = if isolate_handshake {
                            match setup_slots.clone().try_acquire_owned() {
                                Ok(permit) => Some(permit),
                                Err(_) => {
                                    warn!("TLS handshake capacity reached, rejecting {addr}");
                                    continue;
                                },
                            }
                        } else {
                            None
                        };
                        let stream_acceptor = stream_acceptor.clone();
                        let clients = clients.clone();
                        let lynn_router = lynn_router.clone();
                        let reactor_event_sender = reactor_event_sender.clone();
                        let states = states.clone();
                        let setup_tasks = tasks.clone();
                        let setup = async move {
                            let _setup_permit = setup_permit;
                            let stream = tokio::select! {
                                biased;
                                _ = setup_tasks.draining() => return,
                                stream = stream_acceptor.accept(socket, addr) => stream,
                            };
                            let Some(stream) = stream else {
                                return;
                            };
                            let last_communicate_time = Arc::new(RwLock::new(SystemTime::now()));
                            let Some((read_half, session)) = add_client(
                                clients.clone(),
                                stream,
                                addr,
                                last_communicate_time.clone(),
                                permit,
                                write_timeout_secs,
                                setup_tasks.clone(),
                                (message_header_mark, message_tail_mark),
                            )
                            .await
                            else {
                                return;
                            };
                            let process_permit =
                                Arc::new(Semaphore::new(server_single_process_permit));
                            setup_tasks.spawn(read_connection(
                                read_half,
                                process_permit,
                                addr,
                                clients,
                                message_header_mark,
                                message_tail_mark,
                                lynn_router,
                                reactor_event_sender,
                                last_communicate_time,
                                states,
                                session,
                                server_single_process_permit,
                                read_timeout_secs,
                            ));
                        };
                        if isolate_handshake {
                            tasks.spawn(setup);
                        } else {
                            setup.await;
                        }
                    },
                    EventType::ExecuteTask(task_body) => {
                        let (task, context, clients, permit, work) = task_body;
                        let request_tasks = tasks.clone();
                        let exec_slots = exec_slots.clone();
                        tasks.spawn(async move {
                            let Ok(_exec_permit) = exec_slots.acquire_owned().await else {
                                return;
                            };
                            let inner_tasks = request_tasks.clone();
                            match request_tasks
                                .spawn(async move {
                                    match task.run(context).await {
                                        Ok(result) => {
                                            check_handler_result(
                                                result,
                                                clients,
                                                message_header_mark,
                                                message_tail_mark,
                                                &inner_tasks,
                                            )
                                            .await;
                                        },
                                        Err(error) => {
                                            METRICS.messages.dropped_total.inc();
                                            error!("Request middleware failed: {error}");
                                            inner_tasks.record_failure();
                                        },
                                    }
                                    drop(permit);
                                    work.complete();
                                })
                                .await
                            {
                                Ok(()) => {},
                                Err(join_error) => {
                                    error!(
                                        "Handler task panicked or was cancelled: {}",
                                        join_error
                                    );
                                },
                            }
                        });
                    },
                }
            }
        });
    }

    pub(crate) fn get_global_queue(&self) -> ReactorEventSender {
        self.global_queue.clone()
    }
}

/// Core reactor - handles TCP connections
pub(crate) struct CoreReactor {
    tasks: ServerTasks,
}

impl CoreReactor {
    pub(crate) fn new(tasks: ServerTasks) -> Self {
        Self { tasks }
    }

    pub(crate) async fn run(
        &self,
        tcp_listener: TcpListener,
        allow_max_connections: Option<&usize>,
        global_queue: ReactorEventSender,
        connection_limiter: Option<(
            &u64,   // rate_limit
            &usize, // max_connections_per_ip
            Arc<ConnectionLimiter>,
        )>,
        tcp_config: TcpSocketConfig,
    ) {
        let connection_count = Arc::new(AtomicUsize::new(0));
        loop {
            let client_result = tcp_listener.accept().await;
            if let Ok((mut socket, addr)) = client_result {
                let mut socket_permit = true;
                let mut permit = ConnectionPermits {
                    observation: Some(ConnectionObservation::accepted()),
                    global: None,
                    per_ip: None,
                };

                if let Some(max_connections) = allow_max_connections {
                    if connection_count
                        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                            (count < *max_connections).then(|| count + 1)
                        })
                        .is_err()
                    {
                        warn!("Global connection limit reached, rejecting {addr}");
                        continue;
                    }
                    permit.global = Some(connection_count.clone());
                }

                if let Err(e) = socket.set_nodelay(tcp_config.nodelay) {
                    warn!(
                        "Failed to set TCP_NODELAY for {}: {}, using default",
                        addr, e
                    );
                }

                if tcp_config.keepalive_enabled
                    || tcp_config.recv_buffer_size > 0
                    || tcp_config.send_buffer_size > 0
                {
                    let sock_ref = socket2::SockRef::from(&socket);
                    if tcp_config.keepalive_enabled {
                        let ka = socket2::TcpKeepalive::new().with_time(
                            std::time::Duration::from_secs(tcp_config.keepalive_time_secs),
                        );
                        if let Err(e) = sock_ref.set_tcp_keepalive(&ka) {
                            warn!(
                                "Failed to set keep-alive for {}: {}, using default",
                                addr, e
                            );
                        }
                    }
                    if tcp_config.recv_buffer_size > 0
                        && let Err(e) = sock_ref.set_recv_buffer_size(tcp_config.recv_buffer_size)
                    {
                        warn!(
                            "Failed to set recv buffer size for {}: {}, using default",
                            addr, e
                        );
                    }
                    if tcp_config.send_buffer_size > 0
                        && let Err(e) = sock_ref.set_send_buffer_size(tcp_config.send_buffer_size)
                    {
                        warn!(
                            "Failed to set send buffer size for {}: {}, using default",
                            addr, e
                        );
                    }
                }

                if let Some((_, _, limiter)) = &connection_limiter {
                    permit.per_ip = limiter.acquire(addr.ip()).await;
                    if permit.per_ip.is_none() {
                        socket_permit = false;
                        warn!(
                            "Connection from {} rejected by connection limiter (rate limit or per-IP limit exceeded)",
                            addr
                        );
                    }
                }

                if socket_permit {
                    let Some(_admission) = self.tasks.try_admit() else {
                        continue;
                    };
                    info!("Accepted connection from: {}", addr);
                    global_queue.push(ReactorEvent::crate_new_socket_event(
                        LynnStream::Plain(socket),
                        addr,
                        permit,
                    ));
                } else {
                    let _ = socket.shutdown().await;
                }
            } else if let Err(e) = client_result {
                warn!(
                    "Failed to accept connection, server run next, e :{}",
                    e.to_string()
                );
            }
        }
    }
}

/// TcpReactor - the main reactor struct
pub(crate) struct TcpReactor {
    core_reactor: CoreReactor,
    event_manager: EventManager,
}

impl TcpReactor {
    pub(crate) fn new(states: Arc<StateRegistry>, tasks: ServerTasks) -> Self {
        Self {
            core_reactor: CoreReactor::new(tasks.clone()),
            event_manager: EventManager::new(states, tasks),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Transport orchestration passes independent connection resources explicitly"
    )]
    pub(crate) async fn start(
        &self,
        clients: ClientsStructType,
        server_single_process_permit: &usize,
        message_header_mark: u16,
        message_tail_mark: u16,
        lynn_router: Arc<LynnRouter>,
        listener: crate::infrastructure::tcp::listener::TransportListener,
        allow_max_connections: Option<&usize>,
        server_max_reactor_taskpool_size: &usize,
        connection_limiter: Option<(
            &u64,   // rate_limit
            &usize, // max_connections_per_ip
            Arc<ConnectionLimiter>,
        )>,
        tcp_config: TcpSocketConfig,
        stream_acceptor: Arc<StreamAcceptor>,
        on_ready: impl FnOnce(),
    ) {
        self.event_manager.run(
            clients.clone(),
            server_single_process_permit,
            message_header_mark,
            message_tail_mark,
            lynn_router,
            self.event_manager.get_global_queue(),
            server_max_reactor_taskpool_size,
            stream_acceptor.clone(),
            tcp_config.read_timeout_secs,
            tcp_config.write_timeout_secs,
        );

        // Spawn cleanup task for connection limiter if rate limiting is enabled
        if let Some((rate_limit, _, limiter)) = &connection_limiter {
            if **rate_limit > 0 {
                self.event_manager.tasks.spawn(limiter.clone().cleanup());
            }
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
                        connection_limiter.map(|(_, _, limiter)| limiter),
                        self.event_manager.get_global_queue(),
                        #[cfg(feature = "kcp-tls")]
                        stream_acceptor,
                        self.event_manager.tasks.clone(),
                        #[cfg(feature = "kcp-tls")]
                        *server_max_reactor_taskpool_size,
                    )
                    .await;
                return;
            },
            #[cfg(feature = "spate")]
            crate::infrastructure::tcp::listener::TransportListener::Spate(listener) => {
                listener
                    .run(
                        allow_max_connections.copied(),
                        connection_limiter.map(|(_, _, limiter)| limiter),
                        self.event_manager.get_global_queue(),
                        self.event_manager.tasks.clone(),
                        *server_max_reactor_taskpool_size,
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
