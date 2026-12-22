use std::net::{SocketAddr, ToSocketAddrs};

use crate::application::server::backpressure::BackpressurePolicy;
use crate::const_config::*;
use crate::{LynnError, Result};

static DEFAULT_BACKPRESSURE_POLICY: BackpressurePolicy = BackpressurePolicy::Wait;

/// Configuration for the Lynn server.
#[cfg(feature = "server")]
pub struct LynnServerConfig<'a> {
    pub(crate) server_addr: SocketAddr,
    pub(crate) server_max_connections: Option<&'a usize>,
    pub(crate) server_max_reactor_taskpool_size: &'a usize,
    pub(crate) server_single_process_permit: &'a usize,
    pub(crate) server_check_heart_interval: &'a u64,
    pub(crate) server_check_heart_timeout_time: &'a u64,
    pub(crate) message_header_mark: &'a u16,
    pub(crate) message_tail_mark: &'a u16,
    pub(crate) server_max_connections_per_ip: &'a usize,
    pub(crate) server_connection_rate_limit: &'a u64,
    pub(crate) tcp_nodelay: &'a bool,
    pub(crate) tcp_keepalive_enabled: &'a bool,
    pub(crate) tcp_keepalive_time_secs: &'a u64,
    pub(crate) read_timeout_secs: &'a u64,
    pub(crate) write_timeout_secs: &'a u64,
    pub(crate) recv_buffer_size: &'a usize,
    pub(crate) send_buffer_size: &'a usize,
    pub(crate) max_receive_bytes_size: &'a usize,
    pub(crate) server_system_channel_size: &'a usize,
    pub(crate) backpressure_policy: &'a BackpressurePolicy,
    pub(crate) backpressure_timeout_secs: &'a u64,
    pub(crate) server_single_response_base_bytes: &'a usize,
    pub(crate) server_single_response_max_bytes: &'a usize,
    pub(crate) server_global_response_bytes: &'a usize,
    #[cfg(feature = "tls")]
    pub(crate) tls: Option<crate::infrastructure::tls::tls_config::TlsServerConfig>,
    #[cfg(feature = "kcp")]
    pub(crate) kcp: Option<crate::infrastructure::kcp::KcpConfig>,
    #[cfg(feature = "spate")]
    pub(crate) spate: Option<crate::infrastructure::spate::SpateConfig>,
}

impl<'a> LynnServerConfig<'a> {
    pub(crate) fn default() -> Self {
        Self {
            server_addr: *DEFAULT_ADDR,
            server_max_connections: Some(&DEFAULT_MAX_CONNECTIONS),
            server_max_reactor_taskpool_size: &DEFAULT_MAX_REACTOR_TASKPOOL_SIZE,
            server_single_process_permit: &DEFAULT_PROCESS_PERMIT_SIZE,
            server_check_heart_interval: &DEFAULT_CHECK_HEART_INTERVAL,
            server_check_heart_timeout_time: &DEFAULT_CHECK_HEART_TIMEOUT_TIME,
            message_header_mark: &DEFAULT_MESSAGE_HEADER_MARK,
            message_tail_mark: &DEFAULT_MESSAGE_TAIL_MARK,
            server_max_connections_per_ip: &DEFAULT_MAX_CONNECTIONS_PER_IP,
            server_connection_rate_limit: &DEFAULT_CONNECTION_RATE_LIMIT,
            tcp_nodelay: &DEFAULT_TCP_NODELAY,
            tcp_keepalive_enabled: &DEFAULT_TCP_KEEPALIVE_ENABLED,
            tcp_keepalive_time_secs: &DEFAULT_TCP_KEEPALIVE_TIME_SECS,
            read_timeout_secs: &DEFAULT_READ_TIMEOUT_SECS,
            write_timeout_secs: &DEFAULT_WRITE_TIMEOUT_SECS,
            recv_buffer_size: &DEFAULT_RECV_BUFFER_SIZE,
            send_buffer_size: &DEFAULT_SEND_BUFFER_SIZE,
            max_receive_bytes_size: &DEFAULT_MAX_RECEIVE_BYTES_SIZE,
            server_system_channel_size: &DEFAULT_SYSTEM_CHANNEL_SIZE,
            backpressure_policy: &DEFAULT_BACKPRESSURE_POLICY,
            backpressure_timeout_secs: &DEFAULT_BACKPRESSURE_TIMEOUT_SECS,
            server_single_response_base_bytes: &DEFAULT_SINGLE_RESPONSE_BASE_BYTES,
            server_single_response_max_bytes: &DEFAULT_SINGLE_RESPONSE_MAX_BYTES,
            server_global_response_bytes: &DEFAULT_GLOBAL_RESPONSE_BYTES,
            #[cfg(feature = "tls")]
            tls: None,
            #[cfg(feature = "kcp")]
            kcp: None,
            #[cfg(feature = "spate")]
            spate: None,
        }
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
    ($($(#[$meta:meta])* fn $method:ident($field:ident: &'a $ty:ty)),* $(,)?) => {
        impl<'a> LynnServerConfigBuilder<'a> {
            $(
                $(#[$meta])*
                pub fn $method(mut self, val: &'a $ty) -> Self {
                    self.lynn_config.$field = val;
                    self
                }
            )*
        }
    };
}

server_setters!(
    fn with_server_single_process_permit(server_single_process_permit: &'a usize),
    fn with_server_check_heart_interval(server_check_heart_interval: &'a u64),
    fn with_server_check_heart_timeout_time(server_check_heart_timeout_time: &'a u64),
    #[deprecated(note = "use `with_server_max_taskpool_size`", since = "1.1.12")]
    fn with_server_max_threadpool_size(server_max_reactor_taskpool_size: &'a usize),
    /// Sets the maximum taskpool size; zero is rejected by `LynnServer::start()`.
    fn with_server_max_taskpool_size(server_max_reactor_taskpool_size: &'a usize),
    fn with_message_header_mark(message_header_mark: &'a u16),
    fn with_message_tail_mark(message_tail_mark: &'a u16),
    fn with_max_connections_per_ip(server_max_connections_per_ip: &'a usize),
    fn with_connection_rate_limit(server_connection_rate_limit: &'a u64),
    fn with_tcp_nodelay(tcp_nodelay: &'a bool),
    fn with_tcp_keepalive_enabled(tcp_keepalive_enabled: &'a bool),
    fn with_tcp_keepalive_time_secs(tcp_keepalive_time_secs: &'a u64),
    fn with_read_timeout_secs(read_timeout_secs: &'a u64),
    fn with_write_timeout_secs(write_timeout_secs: &'a u64),
    fn with_recv_buffer_size(recv_buffer_size: &'a usize),
    fn with_send_buffer_size(send_buffer_size: &'a usize),
    /// Sets the per-read socket buffer size in bytes; zero is rejected by `LynnServer::start()`.
    fn with_max_receive_bytes_size(max_receive_bytes_size: &'a usize),
    /// Sets the per-connection response channel capacity; zero is rejected by `LynnServer::start()`.
    fn with_server_system_channel_size(server_system_channel_size: &'a usize),
    /// Sets how full permits and queues are handled; defaults to `Wait`.
    fn with_backpressure_policy(backpressure_policy: &'a BackpressurePolicy),
    /// Sets the backpressure wait timeout in seconds; zero waits without a timeout.
    fn with_backpressure_timeout_secs(backpressure_timeout_secs: &'a u64),
    /// Sets the per-connection response byte baseline.
    fn with_server_single_response_base_bytes(server_single_response_base_bytes: &'a usize),
    /// Sets the per-connection response byte hard limit when borrowing global capacity.
    fn with_server_single_response_max_bytes(server_single_response_max_bytes: &'a usize),
    /// Sets the global response byte budget per server instance.
    fn with_server_global_response_bytes(server_global_response_bytes: &'a usize),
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

    pub fn with_server_max_connections(
        mut self,
        server_max_connections: Option<&'a usize>,
    ) -> Self {
        self.lynn_config.server_max_connections = server_max_connections;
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

    pub fn build(self) -> LynnServerConfig<'a> {
        self.lynn_config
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
        assert_eq!(cfg.server_max_connections, Some(&MAX_CONN));
        assert_eq!(cfg.server_max_reactor_taskpool_size, &POOL);
        assert_eq!(cfg.server_single_process_permit, &PERMIT);
        assert_eq!(cfg.server_check_heart_interval, &HEART_INTERVAL);
        assert_eq!(cfg.server_check_heart_timeout_time, &HEART_TIMEOUT);
        assert_eq!(cfg.message_header_mark, &HEADER);
        assert_eq!(cfg.message_tail_mark, &TAIL);
        assert_eq!(cfg.server_max_connections_per_ip, &PER_IP);
        assert_eq!(cfg.server_connection_rate_limit, &RATE);
        assert_eq!(cfg.tcp_nodelay, &NODELAY);
        assert_eq!(cfg.tcp_keepalive_enabled, &KEEPALIVE);
        assert_eq!(cfg.tcp_keepalive_time_secs, &KEEPALIVE_SECS);
        assert_eq!(cfg.read_timeout_secs, &READ_TO);
        assert_eq!(cfg.write_timeout_secs, &WRITE_TO);
        assert_eq!(cfg.recv_buffer_size, &RECV_BUF);
        assert_eq!(cfg.send_buffer_size, &SEND_BUF);
        assert_eq!(cfg.max_receive_bytes_size, &MAX_RECEIVE);
        assert_eq!(cfg.server_system_channel_size, &SYSTEM_CHANNEL);
        assert_eq!(cfg.backpressure_policy, &BP_POLICY);
        assert_eq!(cfg.backpressure_timeout_secs, &BP_TIMEOUT);
        assert_eq!(cfg.server_single_response_base_bytes, &BASE_BYTES);
        assert_eq!(cfg.server_single_response_max_bytes, &MAX_BYTES);
        assert_eq!(cfg.server_global_response_bytes, &GLOBAL_BYTES);
    }

    #[test]
    fn defaults_use_wait_policy_and_documented_response_limits() {
        let cfg = LynnServerConfigBuilder::new().build();
        assert_eq!(cfg.backpressure_policy, &BackpressurePolicy::Wait);
        assert_eq!(cfg.backpressure_timeout_secs, &30);
        assert_eq!(cfg.server_single_response_base_bytes, &(1024 * 1024));
        assert_eq!(cfg.server_single_response_max_bytes, &(4 * 1024 * 1024));
        assert_eq!(cfg.server_global_response_bytes, &(256 * 1024 * 1024));
    }

    #[test]
    fn max_connections_can_be_disabled() {
        let cfg = LynnServerConfigBuilder::new()
            .with_server_max_connections(None)
            .build();
        assert_eq!(cfg.server_max_connections, None);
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
        assert_eq!(cfg.server_max_reactor_taskpool_size, &POOL);
    }
}
