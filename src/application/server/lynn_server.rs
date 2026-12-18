use std::{
    future::Future,
    net::{SocketAddr, ToSocketAddrs},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crossbeam_deque::{Injector, Steal};
use dashmap::DashMap;
use tokio::sync::{Notify, OwnedSemaphorePermit};
use tracing::{Level, error, info, warn};
use tracing_subscriber::fmt;

use crate::application::server::broadcast::BroadcastHandle;
use crate::application::server::server_common::spawn_check_heart;
use crate::application::server::server_config::LynnServerConfig;
use crate::application::server::server_ready::{ServerReady, ServerStartupError, StartupResult};
use crate::application::server::server_shutdown::ShutdownOutcome;
use crate::application::server::server_tasks::{RequestWork, ServerTasks};
use crate::domain::handler::handler_system::{HandlerContext, IntoSystem};
use crate::domain::handler::middleware::{MiddlewareChain, Next};
use crate::domain::handler::request_context::MiddlewareRequest;
use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::lynn_user::{ClientsStruct, ClientsStructType, LynnUser};
use crate::domain::routing::router::{LynnRouter, Route};
use crate::domain::state::state_registry::StateRegistry;
use crate::infrastructure::connection::connection_limiter::ConnectionLimiter;
use crate::infrastructure::tcp::reactor::{ReactorEvent, TcpReactor};
use crate::infrastructure::tcp::stream::StreamAcceptor;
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

/// Queued handler, context, clients, processing permit and drain accounting.
pub(crate) type TaskBodyOutChannel = (
    Arc<Route>,
    HandlerContext,
    ClientsStructType,
    OwnedSemaphorePermit,
    RequestWork,
);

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
    /// Creates a new instance of `LynnServer` with default configuration.
    ///
    /// # Returns
    ///
    /// A new instance of `LynnServer`.
    pub async fn new() -> Self {
        let lynn_config = LynnServerConfig::default();
        let state_registry = Arc::new(StateRegistry::new());
        let (task_owner, tasks) = ServerTasks::new();
        Self {
            clients: ClientsStruct(Arc::new(DashMap::new())),
            lynn_router: Arc::new(LynnRouter::new()),
            middleware: MiddlewareChain::new(),
            lynn_config,
            reactor: TcpReactor::new(state_registry.clone(), tasks.clone()),
            state_registry,
            _task_owner: task_owner,
            tasks,
            started: Arc::new(AtomicBool::new(false)),
            startup: tokio::sync::watch::channel(None).0,
        }
    }

    /// Creates a new instance of `LynnServer` with a specified IPv4 address.
    ///
    /// # Parameters
    ///
    /// * `ipv4` - The IPv4 address to bind the server to.
    ///
    /// # Returns
    ///
    /// A new instance of `LynnServer`.
    #[deprecated(note = "use `new_with_addr`", since = "1.1.7")]
    pub async fn new_with_ipv4(ipv4: &'a str) -> Self {
        let mut app = Self::new().await;
        match ipv4.to_socket_addrs() {
            Ok(mut addrs) => {
                if let Some(addr) = addrs.next() {
                    app.lynn_config.server_addr = addr;
                } else {
                    error!("Invalid IPv4 address: {}", ipv4);
                    panic!("Invalid IPv4 address: {}", ipv4);
                }
            },
            Err(e) => {
                error!("Failed to parse IPv4 address '{}': {}", ipv4, e);
                panic!("Failed to parse IPv4 address '{}': {}", ipv4, e);
            },
        }
        app
    }

    /// Creates a new instance of `LynnServer` with a specified address.
    ///
    /// # Parameters
    ///
    /// * `addr` - The address to bind the server to(IPV4,IPV6).
    ///
    /// # Returns
    ///
    /// A new instance of `LynnServer`.
    pub async fn new_with_addr<T>(addr: T) -> Self
    where
        T: ToSocketAddrs,
    {
        let mut app = Self::new().await;
        match addr.to_socket_addrs() {
            Ok(mut addrs) => {
                if let Some(socket_addr) = addrs.next() {
                    app.lynn_config.server_addr = socket_addr;
                } else {
                    error!("No valid addresses found");
                    panic!("No valid addresses found");
                }
            },
            Err(e) => {
                error!("Failed to parse address: {}", e);
                panic!("Failed to parse address: {}", e);
            },
        }
        app
    }

    /// Creates a new instance of `LynnServer` with a specified configuration.
    ///
    /// # Parameters
    ///
    /// * `lynn_config` - The configuration for the server.
    ///
    /// # Returns
    ///
    /// A new instance of `LynnServer`.
    pub async fn new_with_config(lynn_config: LynnServerConfig<'a>) -> Self {
        let mut app = Self::new().await;
        app.lynn_config = lynn_config;
        app
    }

    /// Adds a route to the server.
    ///
    /// # Parameters
    ///
    /// * `method_id` - The ID of the method to route.
    /// * `handler` - The service handler for the method.
    ///
    /// # Returns
    ///
    /// The modified `LynnServer` instance.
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
                *self.lynn_config.get_message_header_mark(),
                *self.lynn_config.get_message_tail_mark(),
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

    /// Registers a shared state value that handlers can extract through
    /// `AppState<T>` parameters (like axum's `State<T>`).
    ///
    /// One value per type: registering the same type again replaces the
    /// previous value. Multiple different types can coexist. Registration
    /// order relative to `add_router` does not matter — the value is read
    /// when a request is handled, so it only needs to be registered before
    /// `start()`.
    ///
    /// # Parameters
    ///
    /// * `state` - The state value to share with all handlers.
    ///
    /// # Returns
    ///
    /// The modified `LynnServer` instance.
    pub fn with_state<T: Send + Sync + 'static>(self, state: T) -> Self {
        self.state_registry.set(state);
        self
    }

    /// Registers an already shared `Arc<T>` as server state.
    ///
    /// # Parameters
    ///
    /// * `state` - The shared state value.
    ///
    /// # Returns
    ///
    /// The modified `LynnServer` instance.
    pub fn with_state_arc<T: Send + Sync + 'static>(self, state: Arc<T>) -> Self {
        self.state_registry.set_arc(state);
        self
    }

    /// Registers a SeaORM database connection as the `AppState<DatabaseConnection>`
    /// state, so handlers can take a `lynn_seaorm::DbConn` parameter directly.
    ///
    /// Requires the optional `seaorm` feature.
    ///
    /// # Parameters
    ///
    /// * `db` - A connected SeaORM `DatabaseConnection`.
    ///
    /// # Returns
    ///
    /// The modified `LynnServer` instance.
    #[cfg(feature = "seaorm")]
    pub fn with_db(self, db: sea_orm::DatabaseConnection) -> Self {
        self.with_state(db)
    }

    /// Checks the heartbeat of connected clients and removes those that have not sent messages for a long time.
    async fn check_heart(&self) {
        let clients = self.clients.0.clone();
        let server_check_heart_interval = *self.lynn_config.get_server_check_heart_interval();
        let server_check_heart_timeout_time =
            *self.lynn_config.get_server_check_heart_timeout_time();
        self.tasks.spawn(spawn_check_heart(
            server_check_heart_interval,
            server_check_heart_timeout_time,
            clients,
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
        if *self.lynn_config.get_server_max_reactor_taskpool_size() == 0 {
            return Err(crate::LynnError::config(
                "server taskpool size must be greater than zero",
            ));
        }
        // Binds the selected transport to the local address.
        let listener =
            crate::infrastructure::tcp::listener::TransportListener::bind(&self.lynn_config)
                .await?;
        let local_addr = listener.local_addr()?;

        // Create connection limiter if rate limiting or per-IP limiting is enabled
        let rate_limit = *self.lynn_config.get_server_connection_rate_limit();
        let max_connections_per_ip = *self.lynn_config.get_server_max_connections_per_ip();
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
            nodelay: *self.lynn_config.get_tcp_nodelay(),
            keepalive_enabled: *self.lynn_config.get_tcp_keepalive_enabled(),
            keepalive_time_secs: *self.lynn_config.get_tcp_keepalive_time_secs(),
            recv_buffer_size: *self.lynn_config.get_recv_buffer_size(),
            send_buffer_size: *self.lynn_config.get_send_buffer_size(),
            read_timeout_secs: *self.lynn_config.get_read_timeout_secs(),
            write_timeout_secs: *self.lynn_config.get_write_timeout_secs(),
        };

        // Build the transport acceptor: plain TCP, or TLS 1.3 when configured
        // (requires the `tls` feature and a valid certificate/key pair).
        #[cfg(feature = "tls")]
        let stream_acceptor = match self.lynn_config.get_tls() {
            Some(tls_config) => {
                #[cfg(not(feature = "kcp-tls"))]
                let secure_kcp = false;
                #[cfg(feature = "kcp-tls")]
                let secure_kcp = self.lynn_config.kcp.is_some();
                let acceptor = Arc::new(
                    crate::infrastructure::tls::tls_provider::build_server_acceptor_mode(
                        tls_config, secure_kcp,
                    )?,
                );
                #[cfg(feature = "kcp-tls")]
                if secure_kcp {
                    Arc::new(StreamAcceptor::KcpTls(acceptor))
                } else {
                    Arc::new(StreamAcceptor::Tls(acceptor))
                }
                #[cfg(not(feature = "kcp-tls"))]
                Arc::new(StreamAcceptor::Tls(acceptor))
            },
            None => Arc::new(StreamAcceptor::Plain),
        };
        #[cfg(not(feature = "tls"))]
        let stream_acceptor = Arc::new(StreamAcceptor::Plain);

        self.check_heart().await;

        self.reactor
            .start(
                self.clients.0.clone(),
                self.lynn_config.get_server_single_process_permit(),
                *self.lynn_config.get_message_header_mark(),
                *self.lynn_config.get_message_tail_mark(),
                self.lynn_router.clone(),
                listener,
                self.lynn_config.get_server_max_connections(),
                self.lynn_config.get_server_max_reactor_taskpool_size(),
                connection_limiter.as_ref().map(|limiter| {
                    (
                        self.lynn_config.get_server_connection_rate_limit(),
                        self.lynn_config.get_server_max_connections_per_ip(),
                        limiter.clone(),
                    )
                }),
                tcp_config,
                stream_acceptor,
                || {
                    self.started.store(true, Ordering::Release);
                    self.startup.send_replace(Some(Ok(local_addr)));
                    info!(
                        "Server - [Main-LynnServer] start success!!! with [server_addr:{}]{}",
                        local_addr,
                        tls_state_note(&self.lynn_config)
                    );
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

/// Human-readable note about the TLS state for the startup log line.
#[cfg(feature = "tls")]
fn tls_state_note(config: &LynnServerConfig<'_>) -> String {
    if config.get_tls().is_some() {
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
        assert_eq!(app.lynn_config.get_server_addr(), "127.0.0.1:9199");
    }

    #[tokio::test]
    async fn default_server_uses_the_default_address() {
        let app = LynnServer::new().await;
        assert_eq!(app.lynn_config.get_server_addr(), "0.0.0.0:9177");
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn new_with_ipv4_still_resolves() {
        let app = LynnServer::new_with_ipv4("127.0.0.1:9198").await;
        assert_eq!(app.lynn_config.get_server_addr(), "127.0.0.1:9198");
    }

    #[test]
    fn log_server_does_not_panic_on_repeated_init() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let app = rt.block_on(LynnServer::new());
        app.log_server(); // first call may succeed...
        app.log_server(); // ...second call must hit the warn branch, not panic
    }
}
