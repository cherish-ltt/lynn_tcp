use std::{collections::BTreeMap, time::Duration};

use spate_udp::EndpointConfig;

const DEFAULT_HANDSHAKE_TIMEOUT_SECS: u64 = 10;

/// Optional Spate UDP session settings. Plain Spate is unauthenticated; with
/// the `spate-tls` feature and TLS configured it runs over TLS 1.3. Plaintext
/// mode must only be deployed on trusted networks.
#[derive(Clone, Debug)]
pub struct SpateConfig {
    /// Underlying spate-udp endpoint settings.
    pub endpoint: EndpointConfig,
    /// Bound for acknowledging queued stream data and FIN; `None` waits forever.
    pub flush_timeout: Option<Duration>,
    /// Default stream id used for HELLO and frames without an explicit route.
    pub stream_id: u64,
    /// Optional per-method stream routing (`method_id` -> `stream_id`).
    pub stream_routes: BTreeMap<u16, u64>,
    /// Server handshake deadline in seconds, counted from connection admission.
    pub handshake_timeout_secs: u64,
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
            stream_id: 1,
            stream_routes: BTreeMap::new(),
            handshake_timeout_secs: DEFAULT_HANDSHAKE_TIMEOUT_SECS,
        }
    }
}

impl SpateConfig {
    /// Sets the default stream id used for HELLO and unrouted frames.
    pub fn with_stream_id(mut self, stream_id: u64) -> Self {
        self.stream_id = stream_id;
        self
    }

    /// Routes frames with `method_id` to `stream_id`.
    pub fn with_stream_route(mut self, method_id: u16, stream_id: u64) -> Self {
        self.stream_routes.insert(method_id, stream_id);
        self
    }

    /// Sets the server handshake deadline in seconds; zero is rejected.
    pub fn with_handshake_timeout_secs(mut self, handshake_timeout_secs: u64) -> Self {
        self.handshake_timeout_secs = handshake_timeout_secs;
        self
    }

    fn distinct_stream_count(&self) -> usize {
        let mut ids = std::collections::BTreeSet::new();
        ids.insert(self.stream_id);
        ids.extend(self.stream_routes.values().copied());
        ids.len()
    }

    pub(crate) fn validate(&self) -> crate::Result<()> {
        self.endpoint.validate().map_err(|error| {
            crate::LynnError::config(format!("invalid Spate endpoint: {error}"))
        })?;
        if self.flush_timeout.is_some_and(|timeout| timeout.is_zero()) {
            return Err(crate::LynnError::config(
                "Spate flush_timeout must be greater than zero when enabled",
            ));
        }
        if self.handshake_timeout_secs == 0 {
            return Err(crate::LynnError::config(
                "Spate handshake_timeout_secs must be greater than zero",
            ));
        }
        let required = self.distinct_stream_count();
        if required > self.endpoint.max_concurrent_streams {
            return Err(crate::LynnError::config(format!(
                "Spate stream routing uses {required} distinct stream ids but max_concurrent_streams is {}",
                self.endpoint.max_concurrent_streams
            )));
        }
        Ok(())
    }

    /// TLS over Spate carries one TLS byte stream and therefore only one Spate stream.
    #[cfg(feature = "spate-tls")]
    pub(crate) fn validate_tls(&self) -> crate::Result<()> {
        if self.endpoint.max_concurrent_streams != 1 || self.distinct_stream_count() != 1 {
            return Err(crate::LynnError::config(
                "TLS over Spate requires max_concurrent_streams = 1 and a single stream id",
            ));
        }
        Ok(())
    }
}
