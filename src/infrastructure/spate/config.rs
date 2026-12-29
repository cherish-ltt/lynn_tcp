use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use spate_udp::EndpointConfig;

const DEFAULT_HANDSHAKE_TIMEOUT_SECS: u64 = 10;

/// Maximum distinct Spate streams allowed on a single TLS-over-Spate connection.
#[cfg(feature = "spate-tls")]
pub(crate) const MAX_TLS_MUX_STREAMS: usize = 16;

/// Optional Spate UDP session settings.
///
/// Plain Spate runs over `spate-udp`'s QUIC v1 transport without peer identity
/// verification unless `endpoint.server_tls` / `endpoint.client_tls` are
/// explicitly supplied; deploy plain Spate only on trusted networks. With the
/// `spate-tls` feature and `with_tls(...)` configured on both peers, strict
/// TLS 1.3 authentication (CA, SNI/IP SAN, optional mTLS) is enforced directly
/// by QUIC's native TLS 1.3 layer.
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
            stream_id: 0,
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

    pub(crate) fn distinct_stream_ids(&self) -> BTreeSet<u64> {
        let mut ids = BTreeSet::new();
        ids.insert(self.stream_id);
        ids.extend(self.stream_routes.values().copied());
        ids
    }

    fn distinct_stream_count(&self) -> usize {
        self.distinct_stream_ids().len()
    }

    /// Selects single-stream TLS (`/2`) when only one distinct stream id is
    /// configured, and multi-stream TLS (`/3`) when more than one stream id is
    /// configured.
    #[cfg(feature = "spate-tls")]
    pub(crate) fn tls_mode(&self) -> super::Mode {
        if self.distinct_stream_count() > 1 {
            super::Mode::TlsMux
        } else {
            super::Mode::Tls
        }
    }

    /// Returns the endpoint config passed to `spate-udp`. Single-stream TLS
    /// (`/2`) clamps `max_concurrent_streams` to `1` so unauthenticated peers
    /// cannot open idle extra streams against the connection receive window.
    #[cfg(any(feature = "client", feature = "server"))]
    pub(crate) fn effective_endpoint_config(&self, mode: super::Mode) -> EndpointConfig {
        let mut endpoint = self.endpoint.clone();
        #[cfg(feature = "spate-tls")]
        if matches!(mode, super::Mode::Tls) {
            endpoint.max_concurrent_streams = 1;
        }
        #[cfg(not(feature = "spate-tls"))]
        let _ = mode;
        endpoint
    }

    /// Returns the client-side endpoint config passed to `spate-udp`.
    ///
    /// In plain Spate mode (`Mode::Plain`), when no explicit `endpoint.client_tls`
    /// is provided, attaches an unauthenticated QUIC TLS 1.3 client config so
    /// independent processes connect out of the box without sharing a process-local
    /// self-signed certificate. Explicit `endpoint.client_tls` and `spate-tls`
    /// modes always preserve strict certificate verification.
    #[cfg(feature = "client")]
    pub(crate) fn effective_client_endpoint_config(&self, mode: super::Mode) -> EndpointConfig {
        let mut endpoint = self.effective_endpoint_config(mode);
        if matches!(mode, super::Mode::Plain) && endpoint.client_tls.is_none() {
            endpoint.client_tls = Some(super::tls::plain_client_tls_with_alpn(
                &endpoint.alpn_protocols,
            ));
        }
        endpoint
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
        if (self.stream_id & 0x03) != 0 {
            return Err(crate::LynnError::config(format!(
                "Spate default stream_id must be a client-initiated bidirectional QUIC stream id (multiple of 4), got {}",
                self.stream_id
            )));
        }
        if let Some(&invalid) = self
            .stream_routes
            .values()
            .find(|&&stream_id| (stream_id & 0x02) != 0)
        {
            return Err(crate::LynnError::config(format!(
                "Spate stream_routes must use bidirectional QUIC stream ids (bit 1 unset), got {invalid}"
            )));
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

    /// Validates TLS-over-Spate stream limits. Single-stream TLS uses `/2`;
    /// multi-stream TLS uses `/3` and caps distinct streams to avoid per-stream
    /// full TLS 1.3 handshake amplification.
    #[cfg(feature = "spate-tls")]
    pub(crate) fn validate_tls(&self) -> crate::Result<()> {
        let distinct = self.distinct_stream_ids();
        if let Some(&invalid) = distinct.iter().find(|&&stream_id| (stream_id & 0x03) != 0) {
            return Err(crate::LynnError::config(format!(
                "TLS over Spate requires client-initiated bidirectional QUIC stream ids (multiple of 4), got {invalid}"
            )));
        }
        let required = distinct.len();
        if required > MAX_TLS_MUX_STREAMS {
            return Err(crate::LynnError::config(format!(
                "TLS over Spate supports at most {MAX_TLS_MUX_STREAMS} distinct stream ids, got {required}"
            )));
        }
        Ok(())
    }
}
