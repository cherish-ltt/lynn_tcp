use std::borrow::Borrow;
use std::marker::PhantomData;
use std::net::{SocketAddr, ToSocketAddrs};

use crate::application::server::backpressure::BackpressurePolicy;
use crate::const_config::*;
use crate::domain::model::message_validation::MAX_MESSAGE_SIZE;
use crate::{LynnError, Result};

mod sealed {
    pub trait Sealed {}
    impl Sealed for Option<usize> {}
    impl Sealed for Option<&usize> {}
    impl Sealed for usize {}
    impl Sealed for &usize {}
}

/// Converts owned or borrowed optional connection limits into `Option<usize>`.
///
/// Implemented for `Option<usize>`, `Option<&usize>`, `usize`, and `&usize` so
/// legacy callers (`Some(&MAX)`) and value-based callers (`Some(32768)` / `32768`)
/// both compile without changes. To disable the limit, pass `None::<usize>` or
/// call [`LynnServerConfigBuilder::without_server_max_connections`].
#[cfg(feature = "server")]
pub trait IntoOptionalLimit: sealed::Sealed {
    fn into_optional_limit(self) -> Option<usize>;
}

#[cfg(feature = "server")]
impl IntoOptionalLimit for Option<usize> {
    #[inline]
    fn into_optional_limit(self) -> Option<usize> {
        self
    }
}

#[cfg(feature = "server")]
impl IntoOptionalLimit for Option<&usize> {
    #[inline]
    fn into_optional_limit(self) -> Option<usize> {
        self.copied()
    }
}

#[cfg(feature = "server")]
impl IntoOptionalLimit for usize {
    #[inline]
    fn into_optional_limit(self) -> Option<usize> {
        Some(self)
    }
}

#[cfg(feature = "server")]
impl IntoOptionalLimit for &usize {
    #[inline]
    fn into_optional_limit(self) -> Option<usize> {
        Some(*self)
    }
}

/// Configuration for the Lynn server.
#[cfg(feature = "server")]
pub struct LynnServerConfig<'a> {
    pub(crate) server_addr: SocketAddr,
    pub(crate) server_max_connections: Option<usize>,
    pub(crate) server_max_reactor_taskpool_size: usize,
    pub(crate) server_single_process_permit: usize,
    pub(crate) server_check_heart_interval: u64,
    pub(crate) server_check_heart_timeout_time: u64,
    pub(crate) message_header_mark: u16,
    pub(crate) message_tail_mark: u16,
    pub(crate) server_max_connections_per_ip: usize,
    pub(crate) server_connection_rate_limit: u64,
    pub(crate) tcp_nodelay: bool,
    pub(crate) tcp_keepalive_enabled: bool,
    pub(crate) tcp_keepalive_time_secs: u64,
    pub(crate) read_timeout_secs: u64,
    pub(crate) write_timeout_secs: u64,
    pub(crate) recv_buffer_size: usize,
    pub(crate) send_buffer_size: usize,
    pub(crate) max_receive_bytes_size: usize,
    pub(crate) server_system_channel_size: usize,
    pub(crate) backpressure_policy: BackpressurePolicy,
    pub(crate) backpressure_timeout_secs: u64,
    pub(crate) server_single_response_base_bytes: usize,
    pub(crate) server_single_response_max_bytes: usize,
    pub(crate) server_global_response_bytes: usize,
    #[cfg(feature = "tls")]
    pub(crate) tls: Option<crate::infrastructure::tls::tls_config::TlsServerConfig>,
    #[cfg(feature = "kcp")]
    pub(crate) kcp: Option<crate::infrastructure::kcp::KcpConfig>,
    #[cfg(feature = "spate")]
    pub(crate) spate: Option<crate::infrastructure::spate::SpateConfig>,
    _marker: PhantomData<&'a ()>,
}

impl<'a> LynnServerConfig<'a> {
    pub(crate) fn default() -> Self {
        Self {
            server_addr: *DEFAULT_ADDR,
            server_max_connections: Some(DEFAULT_MAX_CONNECTIONS),
            server_max_reactor_taskpool_size: DEFAULT_MAX_REACTOR_TASKPOOL_SIZE,
            server_single_process_permit: DEFAULT_PROCESS_PERMIT_SIZE,
            server_check_heart_interval: DEFAULT_CHECK_HEART_INTERVAL,
            server_check_heart_timeout_time: DEFAULT_CHECK_HEART_TIMEOUT_TIME,
            message_header_mark: DEFAULT_MESSAGE_HEADER_MARK,
            message_tail_mark: DEFAULT_MESSAGE_TAIL_MARK,
            server_max_connections_per_ip: DEFAULT_MAX_CONNECTIONS_PER_IP,
            server_connection_rate_limit: DEFAULT_CONNECTION_RATE_LIMIT,
            tcp_nodelay: DEFAULT_TCP_NODELAY,
            tcp_keepalive_enabled: DEFAULT_TCP_KEEPALIVE_ENABLED,
            tcp_keepalive_time_secs: DEFAULT_TCP_KEEPALIVE_TIME_SECS,
            read_timeout_secs: DEFAULT_READ_TIMEOUT_SECS,
            write_timeout_secs: DEFAULT_WRITE_TIMEOUT_SECS,
            recv_buffer_size: DEFAULT_RECV_BUFFER_SIZE,
            send_buffer_size: DEFAULT_SEND_BUFFER_SIZE,
            max_receive_bytes_size: DEFAULT_MAX_RECEIVE_BYTES_SIZE,
            server_system_channel_size: DEFAULT_SYSTEM_CHANNEL_SIZE,
            backpressure_policy: BackpressurePolicy::Wait,
            backpressure_timeout_secs: DEFAULT_BACKPRESSURE_TIMEOUT_SECS,
            server_single_response_base_bytes: DEFAULT_SINGLE_RESPONSE_BASE_BYTES,
            server_single_response_max_bytes: DEFAULT_SINGLE_RESPONSE_MAX_BYTES,
            server_global_response_bytes: DEFAULT_GLOBAL_RESPONSE_BYTES,
            #[cfg(feature = "tls")]
            tls: None,
            #[cfg(feature = "kcp")]
            kcp: None,
            #[cfg(feature = "spate")]
            spate: None,
            _marker: PhantomData,
        }
    }

    /// Validates static server configuration invariants before startup.
    pub(crate) fn validate(&self) -> Result<()> {
        if self.server_max_reactor_taskpool_size == 0 {
            return Err(LynnError::config(
                "server taskpool size must be greater than zero (got 0; expected >= 1)",
            ));
        }
        if self.max_receive_bytes_size == 0 {
            return Err(LynnError::config(
                "server max_receive_bytes_size must be greater than zero (got 0; expected >= 1)",
            ));
        }
        if self.server_system_channel_size == 0 {
            return Err(LynnError::config(
                "server system channel size must be greater than zero (got 0; expected >= 1)",
            ));
        }
        if self.server_check_heart_interval == 0 {
            return Err(LynnError::config(
                "server check heart interval must be greater than zero (got 0; expected >= 1 second)",
            ));
        }
        let base_limit = self.server_single_response_base_bytes;
        let hard_limit = self.server_single_response_max_bytes;
        let global_limit = self.server_global_response_bytes;
        let max_frame = MAX_MESSAGE_SIZE.saturating_add(10);
        if base_limit == 0 || hard_limit < base_limit || global_limit < hard_limit {
            return Err(LynnError::config(format!(
                "response byte limits must satisfy 0 < base <= hard <= global (got base={base_limit}, hard={hard_limit}, global={global_limit})"
            )));
        }
        if global_limit < max_frame {
            return Err(LynnError::config(format!(
                "global response byte budget must fit one maximum frame (got global={global_limit}; expected >= {max_frame})"
            )));
        }
        #[cfg(feature = "spate")]
        if let Some(spate) = &self.spate {
            spate.validate()?;
            #[cfg(feature = "kcp")]
            if self.kcp.is_some() {
                return Err(LynnError::config("Spate cannot be combined with KCP"));
            }
            #[cfg(all(feature = "tls", not(feature = "spate-tls")))]
            if self.tls.is_some() {
                return Err(LynnError::config("Spate cannot be combined with TLS"));
            }
            #[cfg(feature = "spate-tls")]
            if self.tls.is_some() {
                spate.validate_tls()?;
            }
        }
        #[cfg(feature = "kcp")]
        if let Some(kcp) = &self.kcp {
            kcp.validate()?;
            #[cfg(all(feature = "tls", not(feature = "kcp-tls")))]
            if self.tls.is_some() {
                return Err(LynnError::config("TLS over KCP is not supported"));
            }
        }
        Ok(())
    }
}

pub(crate) fn resolve_socket_addr<T: ToSocketAddrs>(addr: T) -> Result<SocketAddr> {
    addr.to_socket_addrs()
        .map_err(|e| LynnError::invalid_address(format!("Failed to parse address: {e}")))?
        .next()
        .ok_or_else(|| LynnError::invalid_address("No addresses found"))
}

/// Builder for creating a `LynnServerConfig` instance.
#[cfg(feature = "server")]
pub struct LynnServerConfigBuilder<'a> {
    pub lynn_config: LynnServerConfig<'a>,
}

macro_rules! server_setters {
    ($($(#[$meta:meta])* fn $method:ident($field:ident: $ty:ty)),* $(,)?) => {
        impl<'a> LynnServerConfigBuilder<'a> {
            $(
                $(#[$meta])*
                pub fn $method(mut self, val: impl Borrow<$ty>) -> Self {
                    self.lynn_config.$field = *val.borrow();
                    self
                }
            )*
        }
    };
}

server_setters!(
    fn with_server_single_process_permit(server_single_process_permit: usize),
    /// Sets the server heartbeat check interval in seconds; zero is rejected by `try_build()` / `LynnServer::start()`.
    fn with_server_check_heart_interval(server_check_heart_interval: u64),
    fn with_server_check_heart_timeout_time(server_check_heart_timeout_time: u64),
    #[deprecated(note = "use `with_server_max_taskpool_size`", since = "1.1.12")]
    fn with_server_max_threadpool_size(server_max_reactor_taskpool_size: usize),
    /// Sets the maximum taskpool size; zero is rejected by `LynnServer::start()`.
    fn with_server_max_taskpool_size(server_max_reactor_taskpool_size: usize),
    fn with_message_header_mark(message_header_mark: u16),
    fn with_message_tail_mark(message_tail_mark: u16),
    fn with_max_connections_per_ip(server_max_connections_per_ip: usize),
    fn with_connection_rate_limit(server_connection_rate_limit: u64),
    fn with_tcp_nodelay(tcp_nodelay: bool),
    fn with_tcp_keepalive_enabled(tcp_keepalive_enabled: bool),
    fn with_tcp_keepalive_time_secs(tcp_keepalive_time_secs: u64),
    fn with_read_timeout_secs(read_timeout_secs: u64),
    fn with_write_timeout_secs(write_timeout_secs: u64),
    fn with_recv_buffer_size(recv_buffer_size: usize),
    fn with_send_buffer_size(send_buffer_size: usize),
    /// Sets the per-read socket buffer size in bytes; zero is rejected by `LynnServer::start()`.
    fn with_max_receive_bytes_size(max_receive_bytes_size: usize),
    /// Sets the per-connection response channel capacity; zero is rejected by `LynnServer::start()`.
    fn with_server_system_channel_size(server_system_channel_size: usize),
    /// Sets how full permits and queues are handled; defaults to `Wait`.
    fn with_backpressure_policy(backpressure_policy: BackpressurePolicy),
    /// Sets the backpressure wait timeout in seconds; zero waits without a timeout.
    fn with_backpressure_timeout_secs(backpressure_timeout_secs: u64),
    /// Sets the per-connection response byte baseline.
    fn with_server_single_response_base_bytes(server_single_response_base_bytes: usize),
    /// Sets the per-connection response byte hard limit when borrowing global capacity.
    fn with_server_single_response_max_bytes(server_single_response_max_bytes: usize),
    /// Sets the global response byte budget per server instance.
    fn with_server_global_response_bytes(server_global_response_bytes: usize),
);

impl<'a> LynnServerConfigBuilder<'a> {
    pub fn new() -> Self {
        Self {
            lynn_config: LynnServerConfig::default(),
        }
    }

    #[deprecated(note = "use `with_addr`", since = "1.1.7")]
    pub fn with_server_ipv4(mut self, server_ipv4: &'a str) -> Result<Self> {
        self.lynn_config.server_addr = resolve_socket_addr(server_ipv4)?;
        Ok(self)
    }

    pub fn with_addr<T: ToSocketAddrs>(mut self, addr: T) -> Result<Self> {
        self.lynn_config.server_addr = resolve_socket_addr(addr)?;
        Ok(self)
    }

    /// Sets the global maximum connection limit. Accepts `Some(n)`, `Some(&n)`,
    /// `n`, `&n`, or `None::<usize>`.
    pub fn with_server_max_connections(
        mut self,
        server_max_connections: impl IntoOptionalLimit,
    ) -> Self {
        self.lynn_config.server_max_connections = server_max_connections.into_optional_limit();
        self
    }

    /// Disables the global maximum connection limit.
    pub fn without_server_max_connections(mut self) -> Self {
        self.lynn_config.server_max_connections = None;
        self
    }

    #[cfg(feature = "kcp")]
    pub fn with_kcp(mut self, config: crate::infrastructure::kcp::KcpConfig) -> Self {
        self.lynn_config.kcp = Some(config);
        self
    }

    /// Enables Spate UDP transport. With `spate-tls`, combining this with
    /// `with_tls` runs TLS 1.3 over Spate; Spate cannot be combined with KCP.
    #[cfg(feature = "spate")]
    pub fn with_spate(mut self, config: crate::infrastructure::spate::SpateConfig) -> Self {
        self.lynn_config.spate = Some(config);
        self
    }

    /// Enables TLS 1.3 with the given server-side TLS configuration.
    #[cfg(feature = "tls")]
    pub fn with_tls(
        mut self,
        tls: crate::infrastructure::tls::tls_config::TlsServerConfig,
    ) -> Self {
        self.lynn_config.tls = Some(tls);
        self
    }

    /// Enables TLS 1.3 from PEM file paths.
    #[cfg(feature = "tls")]
    pub fn with_tls_cert_paths(
        mut self,
        cert_path: impl Into<String>,
        key_path: impl Into<String>,
    ) -> Self {
        self.lynn_config.tls =
            Some(crate::infrastructure::tls::tls_config::TlsServerConfig::new(cert_path, key_path));
        self
    }

    /// Builds the configuration without running eager validation (`start()` still validates).
    pub fn build(self) -> LynnServerConfig<'a> {
        self.lynn_config
    }

    /// Validates static configuration invariants and returns the built configuration.
    pub fn try_build(self) -> Result<LynnServerConfig<'a>> {
        self.lynn_config.validate()?;
        Ok(self.lynn_config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static MAX_CONN: usize = 7;
    static POOL: usize = 8;
    static PERMIT: usize = 9;
    static HEART_INTERVAL: u64 = 11;
    static HEART_TIMEOUT: u64 = 12;
    static HEADER: u16 = 0xAABB;
    static TAIL: u16 = 0xCCDD;
    static PER_IP: usize = 15;
    static RATE: u64 = 16;
    static NODELAY: bool = true;
    static KEEPALIVE: bool = true;
    static KEEPALIVE_SECS: u64 = 17;
    static READ_TO: u64 = 18;
    static WRITE_TO: u64 = 19;
    static RECV_BUF: usize = 20;
    static SEND_BUF: usize = 21;
    static MAX_RECEIVE: usize = 22;
    static SYSTEM_CHANNEL: usize = 23;
    static BP_POLICY: BackpressurePolicy = BackpressurePolicy::Drop;
    static BP_TIMEOUT: u64 = 31;
    static BASE_BYTES: usize = 1024;
    static MAX_BYTES: usize = 4096;
    static GLOBAL_BYTES: usize = 1 << 20;

    #[test]
    fn builder_sets_every_field() {
        let cfg = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:9999")
            .expect("valid addr")
            .with_server_max_connections(Some(&MAX_CONN))
            .with_server_max_taskpool_size(&POOL)
            .with_server_single_process_permit(&PERMIT)
            .with_server_check_heart_interval(&HEART_INTERVAL)
            .with_server_check_heart_timeout_time(&HEART_TIMEOUT)
            .with_message_header_mark(&HEADER)
            .with_message_tail_mark(&TAIL)
            .with_max_connections_per_ip(&PER_IP)
            .with_connection_rate_limit(&RATE)
            .with_tcp_nodelay(&NODELAY)
            .with_tcp_keepalive_enabled(&KEEPALIVE)
            .with_tcp_keepalive_time_secs(&KEEPALIVE_SECS)
            .with_read_timeout_secs(&READ_TO)
            .with_write_timeout_secs(&WRITE_TO)
            .with_recv_buffer_size(&RECV_BUF)
            .with_send_buffer_size(&SEND_BUF)
            .with_max_receive_bytes_size(&MAX_RECEIVE)
            .with_server_system_channel_size(&SYSTEM_CHANNEL)
            .with_backpressure_policy(&BP_POLICY)
            .with_backpressure_timeout_secs(&BP_TIMEOUT)
            .with_server_single_response_base_bytes(&BASE_BYTES)
            .with_server_single_response_max_bytes(&MAX_BYTES)
            .with_server_global_response_bytes(&GLOBAL_BYTES)
            .build();

        assert_eq!(cfg.server_addr.to_string(), "127.0.0.1:9999");
        assert_eq!(cfg.server_max_connections, Some(MAX_CONN));
        assert_eq!(cfg.server_max_reactor_taskpool_size, POOL);
        assert_eq!(cfg.server_single_process_permit, PERMIT);
        assert_eq!(cfg.server_check_heart_interval, HEART_INTERVAL);
        assert_eq!(cfg.server_check_heart_timeout_time, HEART_TIMEOUT);
        assert_eq!(cfg.message_header_mark, HEADER);
        assert_eq!(cfg.message_tail_mark, TAIL);
        assert_eq!(cfg.server_max_connections_per_ip, PER_IP);
        assert_eq!(cfg.server_connection_rate_limit, RATE);
        assert_eq!(cfg.tcp_nodelay, NODELAY);
        assert_eq!(cfg.tcp_keepalive_enabled, KEEPALIVE);
        assert_eq!(cfg.tcp_keepalive_time_secs, KEEPALIVE_SECS);
        assert_eq!(cfg.read_timeout_secs, READ_TO);
        assert_eq!(cfg.write_timeout_secs, WRITE_TO);
        assert_eq!(cfg.recv_buffer_size, RECV_BUF);
        assert_eq!(cfg.send_buffer_size, SEND_BUF);
        assert_eq!(cfg.max_receive_bytes_size, MAX_RECEIVE);
        assert_eq!(cfg.server_system_channel_size, SYSTEM_CHANNEL);
        assert_eq!(cfg.backpressure_policy, BP_POLICY);
        assert_eq!(cfg.backpressure_timeout_secs, BP_TIMEOUT);
        assert_eq!(cfg.server_single_response_base_bytes, BASE_BYTES);
        assert_eq!(cfg.server_single_response_max_bytes, MAX_BYTES);
        assert_eq!(cfg.server_global_response_bytes, GLOBAL_BYTES);
    }

    #[test]
    fn builder_accepts_owned_values_without_lifetimes() {
        let cfg: LynnServerConfig<'static> = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:9999")
            .expect("valid addr")
            .with_server_max_connections(32768)
            .with_server_max_taskpool_size(512)
            .with_server_check_heart_interval(5)
            .with_backpressure_policy(BackpressurePolicy::Wait)
            .with_backpressure_timeout_secs(0)
            .try_build()
            .expect("valid config");
        assert_eq!(cfg.server_max_connections, Some(32768));
        assert_eq!(cfg.server_max_reactor_taskpool_size, 512);
        assert_eq!(cfg.server_check_heart_interval, 5);
        assert_eq!(cfg.backpressure_policy, BackpressurePolicy::Wait);
        assert_eq!(cfg.backpressure_timeout_secs, 0);
    }

    #[test]
    fn try_build_rejects_zero_heartbeat_and_invalid_limits() {
        assert!(matches!(
            LynnServerConfigBuilder::new()
                .with_server_check_heart_interval(0)
                .try_build(),
            Err(LynnError::Config(msg)) if msg.contains("heart interval")
        ));
        assert!(matches!(
            LynnServerConfigBuilder::new()
                .with_server_max_taskpool_size(0)
                .try_build(),
            Err(LynnError::Config(_))
        ));
        assert!(matches!(
            LynnServerConfigBuilder::new()
                .with_max_receive_bytes_size(0)
                .try_build(),
            Err(LynnError::Config(_))
        ));
        assert!(matches!(
            LynnServerConfigBuilder::new()
                .with_server_system_channel_size(0)
                .try_build(),
            Err(LynnError::Config(_))
        ));
        assert!(matches!(
            LynnServerConfigBuilder::new()
                .with_server_single_response_base_bytes(0)
                .try_build(),
            Err(LynnError::Config(_))
        ));
    }

    #[test]
    fn defaults_use_wait_policy_and_documented_response_limits() {
        let cfg = LynnServerConfigBuilder::new().build();
        assert_eq!(cfg.backpressure_policy, BackpressurePolicy::Wait);
        assert_eq!(cfg.backpressure_timeout_secs, 30);
        assert_eq!(cfg.server_single_response_base_bytes, 1024 * 1024);
        assert_eq!(cfg.server_single_response_max_bytes, 4 * 1024 * 1024);
        assert_eq!(cfg.server_global_response_bytes, 256 * 1024 * 1024);
    }

    #[test]
    fn max_connections_can_be_disabled() {
        let cfg = LynnServerConfigBuilder::new()
            .with_server_max_connections(None::<usize>)
            .build();
        assert_eq!(cfg.server_max_connections, None);

        let cfg2 = LynnServerConfigBuilder::new()
            .without_server_max_connections()
            .build();
        assert_eq!(cfg2.server_max_connections, None);
    }

    #[test]
    fn invalid_addr_is_rejected() {
        assert!(
            LynnServerConfigBuilder::new()
                .with_addr("not an address")
                .is_err()
        );
    }

    #[test]
    #[allow(deprecated)]
    fn deprecated_setters_still_apply() {
        let cfg = LynnServerConfigBuilder::new()
            .with_server_ipv4("127.0.0.1:9998")
            .expect("valid addr")
            .with_server_max_threadpool_size(&POOL)
            .build();
        assert_eq!(cfg.server_addr.to_string(), "127.0.0.1:9998");
        assert_eq!(cfg.server_max_reactor_taskpool_size, POOL);
    }
}
