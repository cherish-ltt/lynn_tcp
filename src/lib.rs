#![allow(unused)]
#![allow(private_interfaces)]
#![allow(private_bounds)]
#![allow(non_snake_case)]
#![allow(deprecated)]
// Clippy: allow style warnings that don't affect correctness
#![allow(
    clippy::module_inception,
    reason = "DDD layers retain their established module paths"
)]
#![allow(
    clippy::doc_lazy_continuation,
    reason = "Retain the existing public API documentation layout"
)]
#![allow(
    clippy::too_many_arguments,
    reason = "Transport orchestration passes independent connection resources explicitly"
)]
#![allow(
    clippy::declare_interior_mutable_const,
    reason = "Default atomics are templates for independent owned configuration values"
)]
#![allow(
    clippy::borrow_interior_mutable_const,
    reason = "Builders snapshot default atomic templates rather than sharing mutable globals"
)]
#![allow(
    clippy::new_without_default,
    reason = "Existing constructors include async and lifetime-bound initialization"
)]
#![allow(
    clippy::let_underscore_future,
    reason = "Background Tokio tasks intentionally outlive their detached join handles"
)]
#![allow(
    clippy::redundant_guards,
    reason = "Protocol branches retain explicit guards for readability"
)]
#![allow(
    clippy::collapsible_if,
    reason = "Nested protocol checks keep validation and recovery stages distinct"
)]
#![allow(
    clippy::unused_unit,
    reason = "System parameter macros support the zero-argument handler case"
)]
#![allow(
    clippy::unnecessary_cast,
    reason = "Platform-dependent socket and benchmark types use explicit conversions"
)]
//! # Lynn_tcp
//! `Lynn_tcp` is a lightweight TCP server framework
//! ## Keywords
//! **Lightweight**: concise code that is easier to learn and use
//!
//! **Concurrent and Performance**: Based on Tokio's excellent asynchronous performance, it is easy to achieve concurrent processing capabilities for multi-user links
//!
//! **Lower latency**: Design with read and write separation to achieve lower latency
//!
//! **Security**: Code written with strong typing and memory safety in Rust
//! ## Features
//! - **server**: Provide customizable TCP services that can easily achieve multi-user long connections and concurrent processing capabilities, with services for different routes
//! - **client**: Provides a custom TCP client that sends and receives messages to and from a TCP server
//! ## Server
//! Represents a server for the Lynn application.
//!
//! The `LynnServer` struct holds information about the server, including its configuration,
//! client list, router map, and thread pool.
//!
//! ### Example
//! Use default config
//! ```rust,no_run
//! # #[cfg(feature = "server")]
//! # mod example {
//! use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     LynnServer::new()
//!         .await
//!         .add_router(1, my_service)
//!         .add_router(2, my_service_with_buf)
//!         .add_router(3, my_service_with_clients)
//!         .start()
//!         .await?;
//!     Ok(())
//! }
//!
//! pub async fn my_service() -> HandlerResult {
//!     HandlerResult::new_without_send()
//! }
//! pub async fn my_service_with_buf(input_buf_vo: InputBufVO) -> HandlerResult {
//!     println!(
//!         "service read from :{}",
//!         input_buf_vo.get_input_addr().unwrap()
//!     );
//!     HandlerResult::new_without_send()
//! }
//! pub async fn my_service_with_clients(clients_context: ClientsContext) -> HandlerResult {
//!     HandlerResult::new_with_send(1, "hello lynn".into(), clients_context.get_all_clients_addrs().await).expect("payload fits the protocol limit")
//! }
//! # }
//! ```
//! ### Example
//! Use customized config
//! ```rust,no_run
//! # #[cfg(feature = "server")]
//! # mod example {
//! use lynn_tcp::{lynn_server::*, lynn_tcp_dependents::*};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     LynnServer::new_with_config(
//!         LynnServerConfigBuilder::new()
//!             .with_addr("0.0.0.0:9177").unwrap()
//!             .with_server_max_connections(Some(&200))
//!             // Suggestion 256-512
//!             .with_server_max_taskpool_size(&512)
//!             // ...more
//!             .build(),
//!         )
//!         .await
//!         .add_router(1, my_service)
//!         .add_router(2, my_service_with_buf)
//!         .add_router(3, my_service_with_clients)
//!         .start()
//!         .await?;
//!     Ok(())
//! }
//!
//! pub async fn my_service() -> HandlerResult {
//!     HandlerResult::new_without_send()
//! }
//! pub async fn my_service_with_buf(input_buf_vo: InputBufVO) -> HandlerResult {
//!     println!(
//!         "service read from :{}",
//!         input_buf_vo.get_input_addr().unwrap()
//!     );
//!     HandlerResult::new_without_send()
//! }
//! pub async fn my_service_with_clients(clients_context: ClientsContext) -> HandlerResult {
//!     HandlerResult::new_with_send(1, "hello lynn".into(), clients_context.get_all_clients_addrs().await).expect("payload fits the protocol limit")
//! }
//! # }
//! ```
//! ## Client
//! A client for communicating with a server over TCP.
//!
//! The `LynnClient` struct represents a client that can connect to a server, send data, and receive data.
//! It uses a configuration object to specify the server's IP address and other settings.
//! The client runs in a separate task and uses channels to communicate with the main task.
//! ### Example
//! Use default config (If you want to use custom configuration, please use `LynnClientConfigBuilder`)
//! ```rust,no_run
//! # #[cfg(feature = "client")]
//! # mod example {
//! use lynn_tcp::{
//!     lynn_client::LynnClient,
//!     lynn_tcp_dependents::*,
//! };
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let mut client = LynnClient::new_with_ipv4("127.0.0.1:9177")
//!             .await
//!             .start()
//!             .await;
//!     let _ = client.send_data(HandlerResult::new_with_send_to_server(1, "hello".into()).expect("payload fits the protocol limit")).await;
//!     let input_buf_vo = client.get_receive_data().await.unwrap();
//!     Ok(())
//! }
//! # }
//! ```

// 分层架构模块注册

/// 应用层（编排层）
pub(crate) mod application;
/// 常量配置模块
mod const_config;
/// 领域层（纯业务逻辑）
pub(crate) mod domain;
/// 错误类型模块
mod error;
/// 基础设施层（TCP/事件循环/指标/限流等具体实现）
pub(crate) mod infrastructure;

pub extern crate bytes;
pub extern crate tokio;
pub extern crate tracing;
pub extern crate tracing_subscriber;

/// Re-export common error types
pub use error::{LynnError, Result};

/// Metrics module for monitoring
#[cfg(feature = "metrics")]
pub mod lynn_metrics {
    /// Re-export metrics collection
    pub use super::infrastructure::metrics::metrics::{METRICS, Metrics, Timer, export_metrics};
    /// Re-export metrics server
    pub use super::infrastructure::metrics::metrics_server::{
        MetricsServerConfig, serve_metrics, spawn_metrics_server,
    };
    /// Re-export prometheus for advanced usage
    pub use prometheus;
}

/// The server module, containing the server configuration API and server implementation.
#[cfg(feature = "server")]
pub mod lynn_server {
    pub use super::application::server::broadcast::{BroadcastHandle, BroadcastReport};
    /// The server implementation, handling incoming connections and requests.
    pub use super::application::server::lynn_server::LynnServer;
    /// The server configuration API, providing methods to configure the server.
    pub use super::application::server::server_config::LynnServerConfig;
    /// The server configuration builder, providing a fluent interface to build server configurations.
    pub use super::application::server::server_config::LynnServerConfigBuilder;
    pub use super::application::server::server_ready::{ServerReady, ServerStartupError};
    pub use super::application::server::server_shutdown::ShutdownOutcome;
    /// The `ClientsContext` struct is used to manage the state and context of connected clients.
    pub use super::domain::handler::handler_system::ClientsContext;
    pub use super::domain::model::session::{
        SessionHandle, SessionId, SessionObserver, SessionSendOutcome,
    };
}

/// Asynchronous middleware for matched server business requests.
#[cfg(feature = "server")]
pub mod lynn_middleware {
    pub use super::domain::handler::middleware::{MiddlewareChain, Next};
    pub use super::domain::handler::request_context::{MiddlewareRequest, RequestContext};
    pub use super::domain::model::handler_result::ResponseView;
}

/// The TCP dependents module, containing common types used by both the server and the client.
#[cfg(any(feature = "server", feature = "client"))]
pub mod lynn_tcp_dependents {
    /// The handler result type, used to represent the result of a request handler.
    pub use super::domain::model::handler_result::HandlerResult;
    /// The input buffer value object, representing the input data received by the server or client.
    pub use super::domain::model::input_buf_vo::InputBufVO;
    /// The input buffer value object trait, defining the behavior of input buffer value objects.
    pub use super::domain::model::input_buf_vo::InputBufVOTrait;
    /// The global state extractor (`AppState<T>`), injected into server handler parameters.
    pub use super::domain::state::app_state::AppState;
    /// Re-export of the state module for convenience.
    pub use super::lynn_state;
}

/// The global state module: shared values injected into server handler
/// parameters through `AppState<T>` (like axum's `State<T>`).
#[cfg(any(feature = "server", feature = "client"))]
pub mod lynn_state {
    /// The global state extractor (`AppState<T>`), injected into server handler parameters.
    pub use super::domain::state::app_state::AppState;
    /// The type-keyed registry holding the shared state values of a server.
    pub use super::domain::state::state_registry::StateRegistry;
}

/// Built-in SeaORM integration: register a database handle with
/// `LynnServer::with_db(...)` (or `with_state`) and extract it in handlers
/// through the [`DbConn`](lynn_seaorm::DbConn) alias. Requires the optional `seaorm` feature.
#[cfg(feature = "seaorm")]
pub mod lynn_seaorm {
    /// Re-export of `sea_orm` for convenient access in handler code.
    pub use sea_orm;
    /// Alias of `AppState<sea_orm::DatabaseConnection>` for handler parameters.
    pub type DbConn = super::domain::state::app_state::AppState<sea_orm::DatabaseConnection>;
}

/// Optional TLS 1.3 transport security (feature `tls`, disabled by default).
///
/// Servers enable TLS through `LynnServerConfigBuilder::with_tls(...)`,
/// clients through `LynnClientConfigBuilder::with_tls(...)`. Both sides are
/// restricted to TLS 1.3 (rustls + ring).
#[cfg(feature = "tls")]
pub mod lynn_tls {
    /// Client-side TLS configuration.
    pub use super::infrastructure::tls::tls_config::TlsClientConfig;
    /// Builder for [`TlsClientConfig`].
    pub use super::infrastructure::tls::tls_config::TlsClientConfigBuilder;
    /// Server-side TLS configuration (certificate chain, private key, optional client CA).
    pub use super::infrastructure::tls::tls_config::TlsServerConfig;
    /// Re-export of `rustls` for advanced TLS customization.
    pub use rustls;
}

/// Optional Spate UDP reliable transport (feature `spate`, disabled by default).
///
/// Servers enable Spate through `LynnServerConfigBuilder::with_spate(...)`,
/// clients through `LynnClientConfigBuilder::with_spate(...)`. Spate is a
/// plaintext transport and cannot be combined with TLS or KCP.
#[cfg(all(feature = "spate", any(feature = "client", feature = "server")))]
pub mod lynn_spate {
    /// Spate adapter configuration.
    pub use crate::infrastructure::spate::SpateConfig;
    /// Re-export of the underlying `spate_udp::EndpointConfig`.
    pub use spate_udp::EndpointConfig as SpateOptions;
}

/// The client module, containing the client configuration and client implementation.
#[cfg(feature = "client")]
pub mod lynn_client {
    /// The client configuration API, providing methods to configure the client.
    pub use super::application::client::client_config::LynnClientConfig;
    /// The client configuration builder, providing a fluent interface to build client configurations.
    pub use super::application::client::client_config::LynnClientConfigBuilder;
    pub use super::application::client::connection_state::ConnectionState;
    /// The client implementation, handling outgoing connections and requests.
    pub use super::application::client::lynn_client::LynnClient;
}

/// Optional plaintext KCP transport settings.
#[cfg(all(feature = "kcp", any(feature = "client", feature = "server")))]
pub mod lynn_kcp {
    pub use crate::infrastructure::kcp::KcpConfig;
    pub use kcp_ovo::KcpConfig as KcpOptions;
}
