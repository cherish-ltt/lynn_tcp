use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::Semaphore,
};
use tracing::{error, info, warn};

use crate::application::server::server_common::{
    add_client, check_handler_result, read_connection,
};
use crate::application::server::server_tasks::ServerTasks;
use crate::application::server::{
    backpressure::Backpressure,
    lynn_server::{ReactorEventSender, TaskBodyOutChannel},
};
use crate::domain::model::lynn_user::{ClientsStructType, new_last_active};
use crate::domain::routing::router::LynnRouter;
use crate::domain::state::state_registry::StateRegistry;
use crate::infrastructure::connection::connection_limiter::{ConnectionLimiter, ConnectionPermits};
use crate::infrastructure::metrics::{metrics::METRICS, transport::ConnectionObservation};
use crate::infrastructure::tcp::stream::{LynnStream, StreamAcceptor};
use crate::infrastructure::tcp::tcp_socket_config::TcpSocketConfig;

#[cfg(test)]
#[path = "reactor_middleware_tests.rs"]
mod middleware_tests;

enum EventType {
    NewSocket((LynnStream, SocketAddr, ConnectionPermits)),
    ExecuteTask(TaskBodyOutChannel),
}

pub(crate) struct ReactorEvent {
    event_type: EventType,
}

impl ReactorEvent {
    #[inline(always)]
    pub(crate) fn crate_new_socket_event(
        socket: LynnStream,
        addr: SocketAddr,
        permit: ConnectionPermits,
    ) -> Self {
        Self {
            event_type: EventType::NewSocket((socket, addr, permit)),
        }
    }

    #[inline(always)]
    pub(crate) fn crate_execute_task_event(task_body: TaskBodyOutChannel) -> Self {
        Self {
            event_type: EventType::ExecuteTask(task_body),
        }
    }
}

pub(crate) struct ReactorParams {
    pub(crate) clients: ClientsStructType,
    pub(crate) process_limit: usize,
    pub(crate) marks: (u16, u16),
    pub(crate) router: Arc<LynnRouter>,
    pub(crate) taskpool_size: usize,
    pub(crate) acceptor: Arc<StreamAcceptor>,
    pub(crate) read_timeout_secs: u64,
    pub(crate) write_timeout_secs: u64,
    pub(crate) max_receive_bytes_size: usize,
    pub(crate) system_channel_size: usize,
    pub(crate) backpressure: Backpressure,
}

/// Event-driven dispatcher for accepted sockets and queued handler tasks.
pub(crate) struct EventManager {
    global_queue: ReactorEventSender,
    states: Arc<StateRegistry>,
    tasks: ServerTasks,
}

impl EventManager {
    pub(crate) fn new(states: Arc<StateRegistry>, tasks: ServerTasks) -> Self {
        Self {
            global_queue: ReactorEventSender::new(),
            states,
            tasks,
        }
    }

    pub(crate) fn run(&self, params: ReactorParams) {
        let ReactorParams {
            clients,
            process_limit,
            marks: (message_header_mark, message_tail_mark),
            router: lynn_router,
            taskpool_size,
            acceptor: stream_acceptor,
            read_timeout_secs,
            write_timeout_secs,
            max_receive_bytes_size,
            system_channel_size,
            backpressure,
        } = params;
        let setup_slots = Arc::new(Semaphore::new(taskpool_size));
        let exec_slots = Arc::new(Semaphore::new(taskpool_size));
        let global_queue = self.global_queue.clone();
        let states = self.states.clone();
        let tasks = self.tasks.clone();

        self.tasks.spawn(async move {
            loop {
                match global_queue.pop().await.event_type {
                    EventType::NewSocket((socket, addr, permit)) => {
                        if tasks.is_draining() {
                            continue;
                        }
                        #[cfg(feature = "tls")]
                        let isolate_handshake =
                            matches!(stream_acceptor.as_ref(), StreamAcceptor::Tls { .. });
                        #[cfg(not(feature = "tls"))]
                        let isolate_handshake = false;
                        let setup_permit = if isolate_handshake {
                            match setup_slots.clone().try_acquire_owned() {
                                Ok(p) => Some(p),
                                Err(_) => {
                                    warn!("TLS handshake capacity reached, rejecting {addr}");
                                    continue;
                                },
                            }
                        } else {
                            None
                        };
                        let (acceptor, clients, router, task_slots, states, setup_tasks) = (
                            stream_acceptor.clone(),
                            clients.clone(),
                            lynn_router.clone(),
                            exec_slots.clone(),
                            states.clone(),
                            tasks.clone(),
                        );
                        let setup_backpressure = backpressure.clone();
                        let setup = async move {
                            let _setup_permit = setup_permit;
                            let stream = tokio::select! {
                                biased;
                                _ = setup_tasks.draining() => return,
                                s = acceptor.accept(socket, addr) => s,
                            };
                            let Some(stream) = stream else { return };
                            let last_active = new_last_active();
                            let Some((read_half, _self_tx, session)) = add_client(
                                clients.clone(),
                                stream,
                                addr,
                                last_active.clone(),
                                permit,
                                write_timeout_secs,
                                system_channel_size,
                                setup_tasks.clone(),
                                (message_header_mark, message_tail_mark),
                                setup_backpressure.clone(),
                            )
                            .await
                            else {
                                return;
                            };
                            setup_tasks.spawn(read_connection(
                                read_half,
                                Arc::new(Semaphore::new(process_limit)),
                                addr,
                                clients,
                                message_header_mark,
                                message_tail_mark,
                                router,
                                task_slots,
                                last_active,
                                states,
                                session,
                                process_limit,
                                read_timeout_secs,
                                max_receive_bytes_size,
                                setup_backpressure,
                            ));
                        };
                        if isolate_handshake {
                            tasks.spawn(setup);
                        } else {
                            setup.await;
                        }
                    },
                    EventType::ExecuteTask((task, context, clients, permit, work)) => {
                        let (request_tasks, exec_slots) = (tasks.clone(), exec_slots.clone());
                        let execute_backpressure = backpressure.clone();
                        tasks.spawn(async move {
                            let Ok(_exec_permit) = exec_slots.acquire_owned().await else {
                                return;
                            };
                            let inner_tasks = request_tasks.clone();
                            if let Err(e) = request_tasks
                                .spawn(async move {
                                    match task.run(context).await {
                                        Ok(res) => {
                                            check_handler_result(
                                                res,
                                                clients,
                                                message_header_mark,
                                                message_tail_mark,
                                                &inner_tasks,
                                                &execute_backpressure,
                                            )
                                            .await;
                                        },
                                        Err(e) => {
                                            METRICS.messages.dropped_total.inc();
                                            error!("Request middleware failed: {e}");
                                            inner_tasks.record_failure();
                                        },
                                    }
                                    drop(permit);
                                    work.complete();
                                })
                                .await
                            {
                                error!("Handler task panicked or was cancelled: {e}");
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
    tasks: ServerTasks,
}

impl CoreReactor {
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
                            continue;
                        }
                        permit.global = Some(connection_count.clone());
                    }
                    configure_accepted_socket(&socket, addr, &tcp_config);
                    if let Some((_, _, limiter)) = &connection_limiter {
                        permit.per_ip = limiter.acquire(addr.ip()).await;
                        if permit.per_ip.is_none() {
                            warn!("Connection from {addr} rejected by connection limiter");
                            let _ = socket.shutdown().await;
                            continue;
                        }
                    }
                    if self.tasks.try_admit().is_none() {
                        continue;
                    }
                    info!("Accepted connection from: {addr}");
                    global_queue.push(ReactorEvent::crate_new_socket_event(
                        LynnStream::Plain(socket),
                        addr,
                        permit,
                    ));
                },
                Err(e) => warn!("Failed to accept connection, server run next, e :{e}"),
            }
        }
    }
}

pub(crate) struct TcpReactor {
    core_reactor: CoreReactor,
    event_manager: EventManager,
}

impl TcpReactor {
    pub(crate) fn new(states: Arc<StateRegistry>, tasks: ServerTasks) -> Self {
        Self {
            core_reactor: CoreReactor {
                tasks: tasks.clone(),
            },
            event_manager: EventManager::new(states, tasks),
        }
    }

    pub(crate) async fn start(
        &self,
        params: ReactorParams,
        listener: crate::infrastructure::tcp::listener::TransportListener,
        allow_max_connections: Option<&usize>,
        connection_limiter: Option<(&u64, &usize, Arc<ConnectionLimiter>)>,
        tcp_config: TcpSocketConfig,
        on_ready: impl FnOnce(),
    ) {
        #[cfg(any(feature = "kcp-tls", feature = "spate-tls"))]
        let stream_acceptor = params.acceptor.clone();
        #[cfg(any(feature = "kcp", feature = "spate"))]
        let taskpool_size = params.taskpool_size;
        self.event_manager.run(params);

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
                        stream_acceptor,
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
                        stream_acceptor,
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
