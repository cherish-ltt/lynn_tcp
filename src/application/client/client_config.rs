use std::borrow::Borrow;
use std::marker::PhantomData;
use std::net::{SocketAddr, ToSocketAddrs};

use crate::const_config::{
    DEFAULT_ADDR, DEFAULT_CHECK_HEART_INTERVAL, DEFAULT_CONNECT_TIMEOUT_SECS,
    DEFAULT_MAX_RECEIVE_BYTES_SIZE, DEFAULT_MESSAGE_HEADER_MARK, DEFAULT_MESSAGE_TAIL_MARK,
    DEFAULT_RECONNECT_INTERVAL_SECS, DEFAULT_RECONNECT_MAX_ATTEMPTS, DEFAULT_SYSTEM_CHANNEL_SIZE,
};
use crate::{LynnError, Result};

/// Configuration for the Lynn client.
#[cfg(feature = "client")]
pub struct LynnClientConfig<'a> {
    pub(crate) server_addr: SocketAddr,
    pub(crate) client_single_channel_size: usize,
    pub(crate) client_check_heart_interval: u64,
    pub(crate) message_header_mark: u16,
    pub(crate) message_tail_mark: u16,
    pub(crate) reconnect_max_attempts: usize,
    pub(crate) reconnect_interval_secs: u64,
    pub(crate) connect_timeout_secs: u64,
    pub(crate) max_receive_bytes_size: usize,
    #[cfg(feature = "tls")]
    pub(crate) tls: Option<crate::infrastructure::tls::tls_config::TlsClientConfig>,
    #[cfg(feature = "kcp")]
    pub(crate) kcp: Option<crate::infrastructure::kcp::KcpConfig>,
    #[cfg(feature = "spate")]
    pub(crate) spate: Option<crate::infrastructure::spate::SpateConfig>,
    _marker: PhantomData<&'a ()>,
}

impl<'a> LynnClientConfig<'a> {
    pub(crate) fn default() -> Self {
        Self {
            server_addr: *DEFAULT_ADDR,
            client_single_channel_size: DEFAULT_SYSTEM_CHANNEL_SIZE,
            client_check_heart_interval: DEFAULT_CHECK_HEART_INTERVAL,
            message_header_mark: DEFAULT_MESSAGE_HEADER_MARK,
            message_tail_mark: DEFAULT_MESSAGE_TAIL_MARK,
            reconnect_max_attempts: DEFAULT_RECONNECT_MAX_ATTEMPTS,
            reconnect_interval_secs: DEFAULT_RECONNECT_INTERVAL_SECS,
            connect_timeout_secs: DEFAULT_CONNECT_TIMEOUT_SECS,
            max_receive_bytes_size: DEFAULT_MAX_RECEIVE_BYTES_SIZE,
            #[cfg(feature = "tls")]
            tls: None,
            #[cfg(feature = "kcp")]
            kcp: None,
            #[cfg(feature = "spate")]
            spate: None,
            _marker: PhantomData,
        }
    }

    /// Validates static client configuration invariants before startup.
    pub(crate) fn validate(&self) -> Result<()> {
        if self.client_single_channel_size == 0 {
            return Err(LynnError::config(
                "client channel size must be greater than zero",
            ));
        }
        if self.max_receive_bytes_size == 0 {
            return Err(LynnError::config(
                "client max_receive_bytes_size must be greater than zero",
            ));
        }
        if self.client_check_heart_interval == 0 {
            return Err(LynnError::config(
                "client check heart interval must be greater than zero (got 0; expected >= 1 second)",
            ));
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

pub(crate) fn resolve_client_addr<T: ToSocketAddrs>(addr: T) -> Result<SocketAddr> {
    addr.to_socket_addrs()
        .map_err(|e| LynnError::invalid_address(format!("Failed to parse address: {e}")))?
        .next()
        .ok_or_else(|| LynnError::invalid_address("No addresses found"))
}

/// Builder for `LynnClientConfig`.
#[cfg(feature = "client")]
pub struct LynnClientConfigBuilder<'a> {
    pub lynn_config: LynnClientConfig<'a>,
}

macro_rules! client_setters {
    ($($(#[$meta:meta])* $fn_name:ident($field:ident: $ty:ty)),* $(,)?) => {
        impl<'a> LynnClientConfigBuilder<'a> {
            $(
                $(#[$meta])*
                pub fn $fn_name(mut self, val: impl Borrow<$ty>) -> Self {
                    self.lynn_config.$field = *val.borrow();
                    self
                }
            )*
        }
    };
}

client_setters!(
    with_server_single_channel_size(client_single_channel_size: usize),
    /// Sets the idle heartbeat interval in seconds; zero is rejected by `try_build()` / `try_start()`.
    with_server_check_heart_interval(client_check_heart_interval: u64),
    with_message_header_mark(message_header_mark: u16),
    with_message_tail_mark(message_tail_mark: u16),
    with_reconnect_max_attempts(reconnect_max_attempts: usize),
    with_reconnect_interval_secs(reconnect_interval_secs: u64),
    with_connect_timeout_secs(connect_timeout_secs: u64),
    with_max_receive_bytes_size(max_receive_bytes_size: usize),
);

impl<'a> LynnClientConfigBuilder<'a> {
    pub fn new() -> Self {
        Self {
            lynn_config: LynnClientConfig::default(),
        }
    }

    #[deprecated(since = "1.1.7", note = "use `with_server_addr` instead")]
    pub fn with_server_ipv4<T: ToSocketAddrs>(mut self, server_addr: T) -> Result<Self> {
        self.lynn_config.server_addr = resolve_client_addr(server_addr)?;
        Ok(self)
    }

    pub fn with_server_addr<T: ToSocketAddrs>(mut self, server_addr: T) -> Result<Self> {
        self.lynn_config.server_addr = resolve_client_addr(server_addr)?;
        Ok(self)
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

    #[cfg(feature = "tls")]
    pub fn with_tls(
        mut self,
        tls: crate::infrastructure::tls::tls_config::TlsClientConfig,
    ) -> Self {
        self.lynn_config.tls = Some(tls);
        self
    }

    /// Builds the configuration without running eager validation (`start()`/`try_start()` still validates).
    pub fn build(self) -> LynnClientConfig<'a> {
        self.lynn_config
    }

    /// Validates static configuration invariants and returns the built configuration.
    pub fn try_build(self) -> Result<LynnClientConfig<'a>> {
        self.lynn_config.validate()?;
        Ok(self.lynn_config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static CHANNEL: usize = 32;
    static HEART: u64 = 3;
    static HEADER: u16 = 0x1122;
    static TAIL: u16 = 0x3344;
    static ATTEMPTS: usize = 5;
    static INTERVAL: u64 = 7;
    static CONNECT_TIMEOUT: u64 = 9;
    static MAX_RECEIVE: usize = 10;

    #[test]
    fn builder_sets_every_field() {
        let cfg = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9999")
            .expect("valid addr")
            .with_server_single_channel_size(&CHANNEL)
            .with_server_check_heart_interval(&HEART)
            .with_message_header_mark(&HEADER)
            .with_message_tail_mark(&TAIL)
            .with_reconnect_max_attempts(&ATTEMPTS)
            .with_reconnect_interval_secs(&INTERVAL)
            .with_connect_timeout_secs(&CONNECT_TIMEOUT)
            .with_max_receive_bytes_size(&MAX_RECEIVE)
            .build();

        assert_eq!(cfg.server_addr.to_string(), "127.0.0.1:9999");
        assert_eq!(cfg.client_single_channel_size, CHANNEL);
        assert_eq!(cfg.client_check_heart_interval, HEART);
        assert_eq!(cfg.message_header_mark, HEADER);
        assert_eq!(cfg.message_tail_mark, TAIL);
        assert_eq!(cfg.reconnect_max_attempts, ATTEMPTS);
        assert_eq!(cfg.reconnect_interval_secs, INTERVAL);
        assert_eq!(cfg.connect_timeout_secs, CONNECT_TIMEOUT);
        assert_eq!(cfg.max_receive_bytes_size, MAX_RECEIVE);
    }

    #[test]
    fn builder_accepts_owned_values_without_lifetimes() {
        let cfg: LynnClientConfig<'static> = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9999")
            .expect("valid addr")
            .with_server_single_channel_size(64)
            .with_server_check_heart_interval(2)
            .with_reconnect_max_attempts(1)
            .with_connect_timeout_secs(5)
            .try_build()
            .expect("valid config");
        assert_eq!(cfg.client_single_channel_size, 64);
        assert_eq!(cfg.client_check_heart_interval, 2);
        assert_eq!(cfg.reconnect_max_attempts, 1);
        assert_eq!(cfg.connect_timeout_secs, 5);
    }

    #[test]
    fn try_build_rejects_zero_heartbeat_channel_and_receive_size() {
        assert!(matches!(
            LynnClientConfigBuilder::new()
                .with_server_check_heart_interval(0)
                .try_build(),
            Err(LynnError::Config(msg)) if msg.contains("heart interval")
        ));
        assert!(matches!(
            LynnClientConfigBuilder::new()
                .with_server_single_channel_size(0)
                .try_build(),
            Err(LynnError::Config(_))
        ));
        assert!(matches!(
            LynnClientConfigBuilder::new()
                .with_max_receive_bytes_size(0)
                .try_build(),
            Err(LynnError::Config(_))
        ));
    }

    #[test]
    fn defaults_enable_three_reconnect_attempts() {
        let cfg = LynnClientConfig::default();
        assert_eq!(cfg.reconnect_max_attempts, 3);
        assert_eq!(cfg.reconnect_interval_secs, 1);
        assert_eq!(cfg.connect_timeout_secs, 3);
    }

    #[test]
    fn invalid_addr_is_rejected() {
        assert!(
            LynnClientConfigBuilder::new()
                .with_server_addr("??")
                .is_err()
        );
    }

    #[test]
    #[allow(deprecated)]
    fn deprecated_addr_setter_still_applies() {
        let cfg = LynnClientConfigBuilder::new()
            .with_server_ipv4("127.0.0.1:9998")
            .expect("valid addr")
            .build();
        assert_eq!(cfg.server_addr.to_string(), "127.0.0.1:9998");
    }
}
