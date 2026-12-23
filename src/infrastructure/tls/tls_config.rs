//! Public TLS configuration types for the server and the client.

/// Default server-side TLS handshake deadline in seconds.
pub(crate) const DEFAULT_HANDSHAKE_TIMEOUT_SECS: u64 = 10;

/// Server-side TLS configuration.
///
/// TLS stays disabled unless an instance of this struct is attached to the
/// server configuration (see `LynnServerConfigBuilder::with_tls`). The
/// certificate chain and the private key are PEM encoded files.
#[derive(Debug, Clone)]
pub struct TlsServerConfig {
    /// Path to the PEM encoded certificate chain (leaf first).
    pub cert_path: String,
    /// Path to the PEM encoded private key matching the leaf certificate.
    pub key_path: String,
    /// Optional path to a PEM encoded CA used to verify client certificates.
    /// When set, mutual TLS is enforced: clients must present a certificate
    /// signed by this CA.
    pub client_ca_path: Option<String>,
    /// Total TLS handshake deadline in seconds; zero is rejected.
    pub handshake_timeout_secs: u64,
    /// Optional ALPN protocols advertised by the server.
    pub alpn_protocols: Vec<Vec<u8>>,
    /// Optional maximum TLS record fragment size in bytes (rustls accepts 32..=16389).
    pub max_fragment_size: Option<usize>,
    /// Ignores the client cipher-suite preference order.
    pub ignore_client_order: bool,
    /// TLS 1.3 session tickets sent after the handshake; `None` keeps the rustls default.
    pub send_tls13_tickets: Option<usize>,
    /// Maximum TLS 1.3 tickets a client may request; `None` keeps the rustls default.
    pub max_tls13_tickets: Option<usize>,
    /// Maximum TLS 1.3 early data (0-RTT) accepted from clients in bytes; zero disables 0-RTT.
    pub max_early_data_size: u32,
    /// Sends application data before the client Finished (0.5-RTT); disabled by default.
    pub send_half_rtt_data: bool,
}

impl TlsServerConfig {
    /// Creates a server TLS configuration for the given PEM files.
    pub fn new(cert_path: impl Into<String>, key_path: impl Into<String>) -> Self {
        Self {
            cert_path: cert_path.into(),
            key_path: key_path.into(),
            client_ca_path: None,
            handshake_timeout_secs: DEFAULT_HANDSHAKE_TIMEOUT_SECS,
            alpn_protocols: Vec::new(),
            max_fragment_size: None,
            ignore_client_order: false,
            send_tls13_tickets: None,
            max_tls13_tickets: None,
            max_early_data_size: 0,
            send_half_rtt_data: false,
        }
    }
}

macro_rules! tls_setters {
    ($ty:ty, $($(#[$meta:meta])* fn $method:ident($arg:ident: $arg_ty:ty) => $($field:ident).+ = $val:expr),* $(,)?) => {
        impl $ty {
            $(
                $(#[$meta])*
                pub fn $method(mut self, $arg: $arg_ty) -> Self {
                    self.$($field).+ = $val;
                    self
                }
            )*
        }
    };
}

tls_setters!(
    TlsServerConfig,
    /// Enables mutual TLS: clients must present a certificate signed by the CA stored in `client_ca_path`.
    fn with_client_ca(client_ca_path: impl Into<String>) => client_ca_path = Some(client_ca_path.into()),
    /// Sets the TLS handshake deadline in seconds; zero is rejected.
    fn with_handshake_timeout_secs(handshake_timeout_secs: u64) => handshake_timeout_secs = handshake_timeout_secs,
    /// Sets the ALPN protocols advertised by the server.
    fn with_alpn_protocols(alpn_protocols: Vec<Vec<u8>>) => alpn_protocols = alpn_protocols,
    /// Sets the maximum TLS record fragment size in bytes (32..=16389).
    fn with_max_fragment_size(max_fragment_size: usize) => max_fragment_size = Some(max_fragment_size),
    /// Sets whether the client cipher-suite preference order is ignored.
    // ast-grep-ignore: rust-no-visible-bool-argument
    fn with_ignore_client_order(ignore_client_order: bool) => ignore_client_order = ignore_client_order,
    /// Sets the number of TLS 1.3 session tickets sent after the handshake.
    fn with_tls13_tickets(tickets: usize) => send_tls13_tickets = Some(tickets),
    /// Sets the maximum number of TLS 1.3 tickets a client may request.
    fn with_max_tls13_tickets(tickets: usize) => max_tls13_tickets = Some(tickets),
    /// Sets the maximum TLS 1.3 early data (0-RTT) accepted from clients in bytes; zero disables it.
    fn with_max_early_data_size(max_early_data_size: u32) => max_early_data_size = max_early_data_size,
    /// Enables or disables sending application data before the client Finished (0.5-RTT).
    // ast-grep-ignore: rust-no-visible-bool-argument
    fn with_half_rtt_data(enabled: bool) => send_half_rtt_data = enabled,
);

/// Client-side TLS configuration.
///
/// By default the client verifies the server certificate against the CA
/// file supplied through [`TlsClientConfigBuilder::with_ca_cert_path`].
#[derive(Debug, Clone)]
pub struct TlsClientConfig {
    /// Path to the PEM encoded CA certificate(s) used to verify the server.
    pub ca_cert_path: Option<String>,
    /// Optional SNI name to verify the server against. Defaults to the IP
    /// literal of the server address.
    pub server_name: Option<String>,
    /// Optional PEM client certificate chain for mutual TLS.
    pub client_cert_path: Option<String>,
    /// Optional PEM client private key for mutual TLS.
    pub client_key_path: Option<String>,
    /// DANGEROUS: skip server certificate verification entirely. Only for
    /// local development and tests.
    pub danger_accept_invalid_certs: bool,
    /// Optional ALPN protocols offered by the client.
    pub alpn_protocols: Vec<Vec<u8>>,
    /// Optional maximum TLS record fragment size in bytes (rustls accepts 32..=16389).
    pub max_fragment_size: Option<usize>,
    /// Sends the server name (SNI) during the handshake; enabled by default.
    pub enable_sni: bool,
    /// Enables TLS 1.3 early data (0-RTT); disabled by default.
    pub enable_early_data: bool,
    /// Session resumption toggle; `None` keeps the rustls default (enabled).
    // `Option<bool>` preserves the rustls default separately from an explicit disable.
    // ast-grep-ignore: rust-no-option-bool-field
    pub session_resumption: Option<bool>,
}

impl Default for TlsClientConfig {
    fn default() -> Self {
        Self {
            ca_cert_path: None,
            server_name: None,
            client_cert_path: None,
            client_key_path: None,
            danger_accept_invalid_certs: false,
            alpn_protocols: Vec::new(),
            max_fragment_size: None,
            enable_sni: true,
            enable_early_data: false,
            session_resumption: None,
        }
    }
}

/// Builder for [`TlsClientConfig`].
#[derive(Debug, Clone, Default)]
pub struct TlsClientConfigBuilder {
    config: TlsClientConfig,
}

impl TlsClientConfigBuilder {
    /// Creates a builder with an empty (verification-less default) config.
    pub fn new() -> Self {
        Self::default()
    }

    /// Presents a client certificate (mutual TLS).
    pub fn with_client_auth(
        mut self,
        cert_path: impl Into<String>,
        key_path: impl Into<String>,
    ) -> Self {
        self.config.client_cert_path = Some(cert_path.into());
        self.config.client_key_path = Some(key_path.into());
        self
    }

    /// DANGEROUS: disables server certificate verification. Only use in trusted development environments.
    pub fn with_danger_accept_invalid_certs(mut self) -> Self {
        self.config.danger_accept_invalid_certs = true;
        self
    }

    /// Builds the client TLS configuration.
    pub fn build(self) -> TlsClientConfig {
        self.config
    }
}

tls_setters!(
    TlsClientConfigBuilder,
    /// Uses the PEM CA file at `path` to verify the server certificate.
    fn with_ca_cert_path(path: impl Into<String>) => config.ca_cert_path = Some(path.into()),
    /// Overrides the SNI/server name used for verification. Defaults to the IP literal of the server address.
    fn with_server_name(name: impl Into<String>) => config.server_name = Some(name.into()),
    /// Sets the ALPN protocols offered by the client.
    fn with_alpn_protocols(alpn_protocols: Vec<Vec<u8>>) => config.alpn_protocols = alpn_protocols,
    /// Sets the maximum TLS record fragment size in bytes (32..=16389).
    fn with_max_fragment_size(max_fragment_size: usize) => config.max_fragment_size = Some(max_fragment_size),
    /// Enables or disables sending the SNI server name.
    // ast-grep-ignore: rust-no-visible-bool-argument
    fn with_enable_sni(enable_sni: bool) => config.enable_sni = enable_sni,
    /// Enables or disables TLS 1.3 early data (0-RTT).
    // ast-grep-ignore: rust-no-visible-bool-argument
    fn with_early_data(enable_early_data: bool) => config.enable_early_data = enable_early_data,
    /// Enables or disables TLS session resumption.
    // ast-grep-ignore: rust-no-visible-bool-argument
    fn with_session_resumption(enabled: bool) => config.session_resumption = Some(enabled),
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_config_defaults_have_no_client_ca() {
        let cfg = TlsServerConfig::new("cert.pem", "key.pem");
        assert_eq!(cfg.cert_path, "cert.pem");
        assert_eq!(cfg.key_path, "key.pem");
        assert!(cfg.client_ca_path.is_none());
        assert_eq!(cfg.handshake_timeout_secs, 10);
        assert!(cfg.alpn_protocols.is_empty());
        assert_eq!(cfg.max_fragment_size, None);
        assert!(!cfg.ignore_client_order);
        assert_eq!(cfg.send_tls13_tickets, None);
        assert_eq!(cfg.max_tls13_tickets, None);
        assert_eq!(cfg.max_early_data_size, 0);
        assert!(!cfg.send_half_rtt_data);
    }

    #[test]
    fn server_config_client_ca_enables_mutual_tls() {
        let cfg = TlsServerConfig::new("cert.pem", "key.pem").with_client_ca("ca.pem");
        assert_eq!(cfg.client_ca_path.as_deref(), Some("ca.pem"));
    }

    #[test]
    fn server_builder_sets_every_field() {
        let cfg = TlsServerConfig::new("cert.pem", "key.pem")
            .with_client_ca("ca.pem")
            .with_handshake_timeout_secs(25)
            .with_alpn_protocols(vec![b"lynn".to_vec()])
            .with_max_fragment_size(4096)
            .with_ignore_client_order(true)
            .with_tls13_tickets(4)
            .with_max_tls13_tickets(8)
            .with_max_early_data_size(4096)
            .with_half_rtt_data(true);
        assert_eq!(cfg.client_ca_path.as_deref(), Some("ca.pem"));
        assert_eq!(cfg.handshake_timeout_secs, 25);
        assert_eq!(cfg.alpn_protocols, vec![b"lynn".to_vec()]);
        assert_eq!(cfg.max_fragment_size, Some(4096));
        assert!(cfg.ignore_client_order);
        assert_eq!(cfg.send_tls13_tickets, Some(4));
        assert_eq!(cfg.max_tls13_tickets, Some(8));
        assert_eq!(cfg.max_early_data_size, 4096);
        assert!(cfg.send_half_rtt_data);
    }

    #[test]
    fn client_builder_sets_every_field() {
        let cfg = TlsClientConfigBuilder::new()
            .with_ca_cert_path("ca.pem")
            .with_server_name("example.test")
            .with_client_auth("client.pem", "client.key")
            .with_alpn_protocols(vec![b"lynn".to_vec()])
            .with_max_fragment_size(2048)
            .with_enable_sni(false)
            .with_early_data(true)
            .with_session_resumption(false)
            .build();

        assert_eq!(cfg.ca_cert_path.as_deref(), Some("ca.pem"));
        assert_eq!(cfg.server_name.as_deref(), Some("example.test"));
        assert_eq!(cfg.client_cert_path.as_deref(), Some("client.pem"));
        assert_eq!(cfg.client_key_path.as_deref(), Some("client.key"));
        assert!(!cfg.danger_accept_invalid_certs);
        assert_eq!(cfg.alpn_protocols, vec![b"lynn".to_vec()]);
        assert_eq!(cfg.max_fragment_size, Some(2048));
        assert!(!cfg.enable_sni);
        assert!(cfg.enable_early_data);
        assert_eq!(cfg.session_resumption, Some(false));
    }

    #[test]
    fn client_builder_danger_mode() {
        let cfg = TlsClientConfigBuilder::new()
            .with_danger_accept_invalid_certs()
            .build();
        assert!(cfg.danger_accept_invalid_certs);
        assert!(cfg.ca_cert_path.is_none());
    }

    #[test]
    fn client_config_default_is_secure() {
        let cfg = TlsClientConfig::default();
        assert!(cfg.ca_cert_path.is_none());
        assert!(!cfg.danger_accept_invalid_certs);
        assert!(cfg.alpn_protocols.is_empty());
        assert_eq!(cfg.max_fragment_size, None);
        assert!(cfg.enable_sni);
        assert!(!cfg.enable_early_data);
        assert_eq!(cfg.session_resumption, None);
    }
}
