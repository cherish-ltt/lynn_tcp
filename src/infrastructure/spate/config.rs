use std::time::Duration;

use spate_udp::EndpointConfig;

/// Optional Spate UDP session settings. Plain Spate is unauthenticated; with
/// the `spate-tls` feature and TLS configured it runs over TLS 1.3. Plaintext
/// mode must only be deployed on trusted networks.
#[derive(Clone, Debug)]
pub struct SpateConfig {
    /// Underlying spate-udp endpoint settings.
    pub endpoint: EndpointConfig,
    /// Bound for acknowledging queued stream data and FIN; `None` waits forever.
    pub flush_timeout: Option<Duration>,
}

impl Default for SpateConfig {
    fn default() -> Self {
        Self {
            endpoint: EndpointConfig {
                max_concurrent_streams: 1,
                log_migrations: false,
                idle_timeout: Some(Duration::from_secs(60)),
                ..EndpointConfig::default()
            },
            flush_timeout: Some(Duration::from_secs(30)),
        }
    }
}

impl SpateConfig {
    pub(crate) fn validate(&self) -> crate::Result<()> {
        self.endpoint.validate().map_err(|error| {
            crate::LynnError::config(format!("invalid Spate endpoint: {error}"))
        })?;
        if self.endpoint.max_concurrent_streams != 1 {
            return Err(crate::LynnError::config(
                "Spate requires max_concurrent_streams = 1",
            ));
        }
        if self.flush_timeout.is_some_and(|timeout| timeout.is_zero()) {
            return Err(crate::LynnError::config(
                "Spate flush_timeout must be greater than zero when enabled",
            ));
        }
        Ok(())
    }
}
