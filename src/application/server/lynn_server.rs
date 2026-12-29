use std::{
    future::Future,
    net::{SocketAddr, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dashmap::DashMap;
use tokio::sync::Semaphore;
use tracing::{Level, info, warn};
use tracing_subscriber::fmt;

use crate::application::server::backpressure::Backpressure;
use crate::application::server::broadcast::BroadcastHandle;
use crate::application::server::lynn_user::ClientsStruct;
use crate::application::server::server_common::{
    ServerConnectionContext, add_client, observe_processing_duration_route, read_connection,
    spawn_check_heart,
};
use crate::application::server::server_config::{LynnServerConfig, resolve_socket_addr};
use crate::application::server::server_ready::{ServerReady, ServerStartupError, StartupResult};
use crate::application::server::server_shutdown::ShutdownOutcome;
use crate::application::server::server_tasks::ServerTasks;
use crate::domain::handler::handler_system::IntoSystem;
use crate::domain::handler::middleware::{MiddlewareChain, Next};
use crate::domain::handler::request_context::MiddlewareRequest;
use crate::domain::model::handler_result::HandlerResult;
use crate::domain::routing::router::LynnRouter;
use crate::domain::state::state_registry::StateRegistry;
use crate::infrastructure::connection::connection_limiter::{ConnectionLimiter, ConnectionPermits};
use crate::infrastructure::tcp::listener::{ListenerBindConfig, TransportListener};
use crate::infrastructure::tcp::reactor::TcpReactor;
use crate::infrastructure::tcp::stream::{LynnStream, StreamAcceptor};
use crate::infrastructure::tcp::tcp_socket_config::TcpSocketConfig;

#[cfg(all(test, feature = "kcp"))]
#[path = "server_shutdown_kcp_tests.rs"]
mod shutdown_kcp_tests;
#[cfg(all(test, feature = "spate"))]
#[path = "server_shutdown_spate_tests.rs"]
mod shutdown_spate_tests;
#[cfg(test)]
#[path = "server_shutdown_tests.rs"]
mod shutdown_tests;

#[cfg(test)]
pub(crate) use crate::infrastructure::tcp::reactor::ReactorEventSender;

/// Represents a server for the Lynn application.
///
/// The `LynnServer` struct holds information about the server, including its configuration,
/// client list, router map, and thread pool.
///
/// # Example
/// Use default config
/// ```rust,no_run
/// use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // Initialize tracing or use app.logserver()
///     tracing_subscriber::fmt::init();
///     LynnServer::new()
///         .await
///         .add_router(1, my_service)
///         .add_router(2, my_service_with_buf)
///         .add_router(3, my_service_with_clients)
///         .start()
///         .await?;
///     Ok(())
/// }
///
/// pub async fn my_service() -> HandlerResult {
///     HandlerResult::new_without_send()
/// }
/// pub async fn my_service_with_buf(input_buf_vo: InputBufVO) -> HandlerResult {
///     println!(
///         "service read from :{}",
///         input_buf_vo.get_input_addr().unwrap()
///     );
///     HandlerResult::new_without_send()
/// }
/// pub async fn my_service_with_clients(clients_context: ClientsContext) -> HandlerResult {
///     HandlerResult::new_with_send(1, "hello lynn".into(), clients_context.get_all_clients_addrs().await).expect("payload fits the protocol limit")
/// }
/// ```
/// # Example
/// Use customized config
/// ```rust,no_run
/// use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // Initialize tracing or use app.logserver()
///     tracing_subscriber::fmt::init();
///     LynnServer::new_with_config(
///         LynnServerConfigBuilder::new()
///             .with_addr("0.0.0.0:9177").unwrap()
///             .with_server_max_connections(Some(&200))
///             // Suggestion 256-512
///             .with_server_max_taskpool_size(&512)
///             // ...more
///             .build(),
///         )
///         .await
///         .add_router(1, my_service)
///         .add_router(2, my_service_with_buf)
///         .add_router(3, my_service_with_clients)
///         .start()
///         .await?;
///     Ok(())
/// }
///
/// pub async fn my_service() -> HandlerResult {
///     HandlerResult::new_without_send()
/// }
/// pub async fn my_service_with_buf(input_buf_vo: InputBufVO) -> HandlerResult {
///     println!(
///         "service read from :{}",
///         input_buf_vo.get_input_addr().unwrap()
///     );
///     HandlerResult::new_without_send()
/// }
/// pub async fn my_service_with_clients(clients_context: ClientsContext) -> HandlerResult {
///     HandlerResult::new_with_send(1, "hello lynn".into(), clients_context.get_all_clients_addrs().await).expect("payload fits the protocol limit")
/// }
/// ```
#[cfg(feature = "server")]
pub struct LynnServer<'a> {
    /// A map of connected clients, where the key is the client's address and the value is a `LynnUser` instance.
    clients: ClientsStruct,
    /// A map of routes, where the key is a method ID and the value is a service handler.
    lynn_router: Arc<LynnRouter>,
    middleware: MiddlewareChain,
    /// The configuration for the server.
    lynn_config: LynnServerConfig<'a>,
    /// reactor
    reactor: TcpReactor,
    /// Type-keyed shared state injected into handlers through `AppState<T>`.
    state_registry: Arc<StateRegistry>,
    _task_owner: tokio::sync::watch::Sender<()>,
    tasks: ServerTasks,
    started: Arc<AtomicBool>,
    startup: tokio::sync::watch::Sender<StartupResult>,
}

/// Implementation of methods for the LynnServer struct.
impl<'a> LynnServer<'a> {
    /// Creates a new `LynnServer` with default configuration.
    pub async fn new() -> Self {
        Self::new_with_config(LynnServerConfig::default()).await
    }

    #[deprecated(note = "use `new_with_addr`", since = "1.1.7")]
    pub async fn new_with_ipv4(ipv4: &'a str) -> Self {
        Self::new_with_addr(ipv4).await
    }

    /// Creates a `LynnServer` bound to the given address.
    pub async fn new_with_addr<T: ToSocketAddrs>(addr: T) -> Self {
        let mut config = LynnServerConfig::default();
        // `new_with_addr` returns `Self` for compatibility; an invalid address fails fast at startup.
        // ast-grep-ignore: rust-no-panicking-fallback
        config.server_addr = resolve_socket_addr(addr).unwrap_or_else(|e| panic!("{e}"));
        Self::new_with_config(config).await
    }

    /// Creates a `LynnServer` with the specified configuration.
    pub async fn new_with_config(lynn_config: LynnServerConfig<'a>) -> Self {
        let state_registry = Arc::new(StateRegistry::new());
        let (task_owner, tasks) = ServerTasks::new();
        Self {
            clients: ClientsStruct(Arc::new(DashMap::new())),
            lynn_router: Arc::new(LynnRouter::with_duration_observer(
                observe_processing_duration_route,
            )),
            middleware: MiddlewareChain::new(),
            lynn_config,
            reactor: TcpReactor::new(tasks.clone()),
            state_registry,
            _task_owner: task_owner,
            tasks,
            started: Arc::new(AtomicBool::new(false)),
            startup: tokio::sync::watch::channel(None).0,
        }
    }

    /// Registers a service handler for `method_id`.
    pub fn add_router<Param>(mut self, method_id: u16, handler: impl IntoSystem<Param>) -> Self {
        self.lynn_router.add_router(method_id, handler);
        self
    }

    /// Returns a clonable background broadcast handle before consuming `self` in `start`.
    /// The handle does not own server tasks; calls before startup or after shutdown fail.
    pub fn broadcast_handle(&self) -> BroadcastHandle {
        BroadcastHandle::new(
            &self.clients.0,
            self.started.clone(),
            self.tasks.clone(),
            (
                self.lynn_config.message_header_mark,
                self.lynn_config.message_tail_mark,
            ),
        )
    }

    /// Observes initialization and the actual bound address without owning the server.
    pub fn startup_handle(&self) -> ServerReady {
        ServerReady(self.startup.subscribe())
    }

    /// Appends a global middleware, wrapping every route regardless of registration order.
    pub fn with_middleware<F, Fut>(mut self, middleware: F) -> Self
    where
        F: Fn(MiddlewareRequest, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::Result<HandlerResult>> + Send + 'static,
    {
        self.middleware = self.middleware.with(middleware);
        self
    }

    /// Registers a handler and its local chain together, replacing both on duplicate IDs.
    pub fn add_router_with_middleware<Param>(
        self,
        method_id: u16,
        handler: impl IntoSystem<Param>,
        chain: MiddlewareChain,
    ) -> Self {
        self.lynn_router
            .add_router_with_middleware(method_id, handler, chain);
        self
    }

    /// Registers shared server state extractable via `AppState<T>`.
    pub fn with_state<T: Send + Sync + 'static>(self, state: T) -> Self {
        self.state_registry.set(state);
        self
    }

    /// Registers an already shared `Arc<T>` as server state.
    pub fn with_state_arc<T: Send + Sync + 'static>(self, state: Arc<T>) -> Self {
        self.state_registry.set_arc(state);
        self
    }

    /// Registers a SeaORM connection (`lynn_seaorm::DbConn`).
    #[cfg(feature = "seaorm")]
    pub fn with_db(self, db: sea_orm::DatabaseConnection) -> Self {
        self.with_state(db)
    }

    async fn check_heart(&self) {
        self.tasks.spawn(spawn_check_heart(
            self.lynn_config.server_check_heart_interval,
            self.lynn_config.server_check_heart_timeout_time,
            self.clients.0.clone(),
        ));
    }

    /// Runs the server until cancelled, returning initialization or transport errors.
    pub async fn start(self) -> crate::Result<()> {
        self.start_with_shutdown(std::future::pending(), Duration::ZERO)
            .await
            .map(|_| ())
    }

    /// Runs until the application signal resolves, then drains within one total grace period.
    ///
    /// Initialization finishes before observing the signal; startup errors retain their
    /// original type. The boundary stops new sessions, requests and background sends.
    /// Accepted handlers (including middleware) finish before any draining writer closes.
    /// Zero grace forces cancellation. Cancelling this future keeps `start()`'s immediate
    /// cancellation behavior. Synchronous code that never yields cannot be preempted.
    pub async fn start_with_shutdown(
        mut self,
        signal: impl Future<Output = ()>,
        grace: Duration,
    ) -> crate::Result<ShutdownOutcome> {
        self.lynn_router
            .freeze(std::mem::take(&mut self.middleware));
        let tasks = self.tasks.clone();
        let ready = self.startup_handle();
        let mut deadline = None;
        let result = {
            let run = self.run();
            tokio::pin!(run);
            tokio::select! {
                biased;
                result = &mut run => result.map(|()| ShutdownOutcome::Drained),
                _ = async { let _ = ready.wait().await; signal.await } => {
                    let end = tokio::time::Instant::now() + grace;
                    deadline = Some(end);
                    tasks.begin_draining();
                    tokio::select! {
                        biased;
                        result = &mut run => result.map(|()| ShutdownOutcome::Drained),
                        result = tokio::time::timeout_at(end, tasks.drained()) => {
                            Ok(if result.is_err() || tokio::time::Instant::now() >= end {
                                ShutdownOutcome::TimedOut
                            } else {
                                ShutdownOutcome::Drained
                            })
                        },
                    }
                },
            }
        };
        if result.is_err() && self.startup.borrow().is_none() {
            self.startup
                .send_replace(Some(Err(ServerStartupError::Failed)));
        }
        // Notify first so workers cannot accept more work while owner fields are dropped.
        self._task_owner.send_replace(());
        drop(self);
        let mut result = result;
        if let Some(end) = deadline
            && result
                .as_ref()
                .is_ok_and(|outcome| *outcome != ShutdownOutcome::TimedOut)
            && (tokio::time::timeout_at(end, tasks.finished())
                .await
                .is_err()
                || tokio::time::Instant::now() >= end)
        {
            result = Ok(ShutdownOutcome::TimedOut);
        }
        tasks.finished().await;
        result.map(|outcome| {
            if outcome == ShutdownOutcome::Drained && tasks.has_failed() {
                ShutdownOutcome::Incomplete
            } else {
                outcome
            }
        })
    }

    /// Starts the server and begins listening for client connections.
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` if the server starts successfully, otherwise returns an error.
    async fn run(&self) -> crate::Result<()> {
        self.lynn_config.validate()?;
        let base_limit = self.lynn_config.server_single_response_base_bytes;
        let hard_limit = self.lynn_config.server_single_response_max_bytes;
        let global_limit = self.lynn_config.server_global_response_bytes;
        // Binds the selected transport to the local address.
        let bind_config = ListenerBindConfig {
            addr: self.lynn_config.server_addr,
            #[cfg(feature = "spate")]
            max_connections: self.lynn_config.server_max_connections,
            #[cfg(feature = "spate")]
            marks: (
                self.lynn_config.message_header_mark,
                self.lynn_config.message_tail_mark,
            ),
            #[cfg(all(feature = "tls", any(feature = "kcp", feature = "spate")))]
            has_tls: self.lynn_config.tls.is_some(),
            #[cfg(all(not(feature = "tls"), any(feature = "kcp", feature = "spate")))]
            has_tls: false,
            #[cfg(feature = "spate-tls")]
            tls: self.lynn_config.tls.as_ref(),
            #[cfg(feature = "kcp")]
            kcp: self.lynn_config.kcp.as_ref(),
            #[cfg(feature = "spate")]
            spate: self.lynn_config.spate.as_ref(),
            #[cfg(not(any(feature = "kcp", feature = "spate")))]
            _marker: std::marker::PhantomData,
        };
        let listener = TransportListener::bind(&bind_config).await?;
        let local_addr = listener.local_addr()?;

        // Create connection limiter if rate limiting or per-IP limiting is enabled
        let rate_limit = self.lynn_config.server_connection_rate_limit;
        let max_connections_per_ip = self.lynn_config.server_max_connections_per_ip;
        let connection_limiter = if rate_limit > 0 || max_connections_per_ip > 0 {
            Some(Arc::new(ConnectionLimiter::new(
                rate_limit,
                max_connections_per_ip,
            )))
        } else {
            None
        };

        // Create TCP socket configuration
        let tcp_config = TcpSocketConfig {
            nodelay: self.lynn_config.tcp_nodelay,
            keepalive_enabled: self.lynn_config.tcp_keepalive_enabled,
            keepalive_time_secs: self.lynn_config.tcp_keepalive_time_secs,
            recv_buffer_size: self.lynn_config.recv_buffer_size,
            send_buffer_size: self.lynn_config.send_buffer_size,
            read_timeout_secs: self.lynn_config.read_timeout_secs,
            write_timeout_secs: self.lynn_config.write_timeout_secs,
        };

        // Build the transport acceptor: plain TCP, or TLS 1.3 when configured
        // (requires the `tls` feature and a valid certificate/key pair).
        #[cfg(feature = "tls")]
        let stream_acceptor = match self.lynn_config.tls.as_ref() {
            Some(tls_config) => {
                #[cfg(feature = "spate-tls")]
                if self.lynn_config.spate.is_some() {
                    Arc::new(StreamAcceptor::Plain)
                } else {
                    #[cfg(not(feature = "kcp-tls"))]
                    let secure_kcp = false;
                    #[cfg(feature = "kcp-tls")]
                    let secure_kcp = self.lynn_config.kcp.is_some();
                    let acceptor = Arc::new(
                        crate::infrastructure::tls::tls_provider::build_server_acceptor_mode(
                            tls_config, secure_kcp,
                        )?,
                    );
                    tls_acceptor_variant(acceptor, secure_kcp, tls_config.handshake_timeout_secs)
                }
                #[cfg(not(feature = "spate-tls"))]
                {
                    #[cfg(not(feature = "kcp-tls"))]
                    let secure_kcp = false;
                    #[cfg(feature = "kcp-tls")]
                    let secure_kcp = self.lynn_config.kcp.is_some();
                    let acceptor = Arc::new(
                        crate::infrastructure::tls::tls_provider::build_server_acceptor_mode(
                            tls_config, secure_kcp,
                        )?,
                    );
                    tls_acceptor_variant(acceptor, secure_kcp, tls_config.handshake_timeout_secs)
                }
            },
            None => Arc::new(StreamAcceptor::Plain),
        };
        #[cfg(not(feature = "tls"))]
        let stream_acceptor = Arc::new(StreamAcceptor::Plain);

        self.check_heart().await;

        let backpressure = Backpressure::new(
            self.lynn_config.backpressure_policy,
            self.lynn_config.backpressure_timeout_secs,
            base_limit,
            hard_limit,
            global_limit,
        );
        let clients = self.clients.0.clone();
        let router = self.lynn_router.clone();
        let states = self.state_registry.clone();
        let setup_tasks = self.tasks.clone();
        let process_limit = self.lynn_config.server_single_process_permit;
        let marks = (
            self.lynn_config.message_header_mark,
            self.lynn_config.message_tail_mark,
        );
        let read_timeout_secs = tcp_config.read_timeout_secs;
        let write_timeout_secs = tcp_config.write_timeout_secs;
        let max_receive_bytes_size = self.lynn_config.max_receive_bytes_size;
        let system_channel_size = self.lynn_config.server_system_channel_size;
        let shared_ctx: std::sync::OnceLock<Arc<ServerConnectionContext>> =
            std::sync::OnceLock::new();
        self.reactor
            .start(
                stream_acceptor,
                self.lynn_config.server_max_reactor_taskpool_size,
                listener,
                self.lynn_config.server_max_connections.as_ref(),
                connection_limiter.as_ref().map(|limiter| {
                    (
                        &self.lynn_config.server_connection_rate_limit,
                        &self.lynn_config.server_max_connections_per_ip,
                        limiter.clone(),
                    )
                }),
                tcp_config,
                || {
                    self.started.store(true, Ordering::Release);
                    self.startup.send_replace(Some(Ok(local_addr)));
                    info!(
                        "Server - [Main-LynnServer] start success!!! with [server_addr:{}]{}",
                        local_addr,
                        tls_state_note(&self.lynn_config)
                    );
                },
                move |stream: LynnStream,
                      addr: SocketAddr,
                      permit: ConnectionPermits,
                      task_slots: Arc<Semaphore>| {
                    let ctx = Arc::clone(shared_ctx.get_or_init(|| {
                        Arc::new(ServerConnectionContext {
                            clients: clients.clone(),
                            lynn_router: router.clone(),
                            states: states.clone(),
                            task_slots,
                            tasks: setup_tasks.clone(),
                            backpressure: backpressure.clone(),
                            process_limit,
                            read_timeout_secs,
                            max_receive_bytes_size,
                            message_header_mark: marks.0,
                            message_tail_mark: marks.1,
                        })
                    }));
                    async move {
                        let Some((read_half, self_target, session)) = add_client(
                            ctx.clients.clone(),
                            stream,
                            addr,
                            permit,
                            write_timeout_secs,
                            system_channel_size,
                            ctx.tasks.clone(),
                            (ctx.message_header_mark, ctx.message_tail_mark),
                            &ctx.backpressure,
                        )
                        .await
                        else {
                            return;
                        };
                        let tasks = ctx.tasks.clone();
                        tasks.spawn(read_connection(
                            read_half,
                            self_target,
                            Arc::new(Semaphore::new(ctx.process_limit)),
                            ctx,
                            session,
                        ));
                    }
                },
            )
            .await;
        Ok(())
    }

    /// Logs server information.
    /// since v1.1.8 Users need to manually activate it
    #[cfg(feature = "server")]
    pub fn log_server(&self) {
        let subscriber = fmt::Subscriber::builder()
            .with_max_level(Level::INFO)
            .finish();
        match tracing::subscriber::set_global_default(subscriber) {
            Ok(_) => {
                info!("Server - [log server] start success!!!")
            },
            Err(e) => {
                warn!("set_global_default failed - e: {:?}", e.to_string())
            },
        }
    }
}

/// Chooses the TLS acceptor variant for TCP or KCP; Spate-TLS is selected by
/// the caller before reaching this helper.
#[cfg(feature = "tls")]
fn tls_acceptor_variant(
    acceptor: Arc<tokio_rustls::TlsAcceptor>,
    secure_kcp: bool,
    handshake_timeout_secs: u64,
) -> Arc<StreamAcceptor> {
    #[cfg(feature = "kcp-tls")]
    if secure_kcp {
        return Arc::new(StreamAcceptor::KcpTls {
            acceptor,
            handshake_timeout_secs,
        });
    }
    let _ = (secure_kcp, handshake_timeout_secs);
    Arc::new(StreamAcceptor::Tls {
        acceptor,
        handshake_timeout_secs,
    })
}

/// Human-readable note about the TLS state for the startup log line.
#[cfg(feature = "tls")]
fn tls_state_note(config: &LynnServerConfig<'_>) -> String {
    if config.tls.is_some() {
        " [tls:TLS1.3 enabled]".to_string()
    } else {
        " [tls:disabled]".to_string()
    }
}

#[cfg(not(feature = "tls"))]
fn tls_state_note(_config: &LynnServerConfig<'_>) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn new_with_addr_resolves_the_address() {
        let app = LynnServer::new_with_addr("127.0.0.1:9199").await;
        assert_eq!(app.lynn_config.server_addr.to_string(), "127.0.0.1:9199");
    }

    #[tokio::test]
    async fn default_server_uses_the_default_address() {
        let app = LynnServer::new().await;
        assert_eq!(app.lynn_config.server_addr.to_string(), "0.0.0.0:9177");
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn new_with_ipv4_still_resolves() {
        let app = LynnServer::new_with_ipv4("127.0.0.1:9198").await;
        assert_eq!(app.lynn_config.server_addr.to_string(), "127.0.0.1:9198");
    }

    #[test]
    fn log_server_does_not_panic_on_repeated_init() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let app = rt.block_on(LynnServer::new());
        app.log_server(); // first call may succeed...
        app.log_server(); // ...second call must hit the warn branch, not panic
    }
}
