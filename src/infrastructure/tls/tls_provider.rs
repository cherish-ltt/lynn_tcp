//! rustls configuration builders (TLS 1.3 only, ring provider).

use std::{io::BufReader, net::SocketAddr, sync::Arc};

use rustls::{
    RootCertStore,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{self, CryptoProvider, ring as ring_provider},
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::{
    LynnError, Result,
    infrastructure::tls::tls_config::{TlsClientConfig, TlsServerConfig},
};

/// Loads PEM encoded certificates from `path`.
pub(crate) fn load_certs(path: &str) -> Result<Vec<CertificateDer<'static>>> {
    let file = std::fs::File::open(path)
        .map_err(|e| LynnError::tls(format!("failed to open certificate file {path}: {e}")))?;
    rustls_pemfile::certs(&mut BufReader::new(file))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| LynnError::tls(format!("failed to parse certificates from {path}: {e}")))
}

/// Loads the first PEM encoded private key from `path`.
pub(crate) fn load_private_key(path: &str) -> Result<PrivateKeyDer<'static>> {
    let file = std::fs::File::open(path)
        .map_err(|e| LynnError::tls(format!("failed to open key file {path}: {e}")))?;
    rustls_pemfile::private_key(&mut BufReader::new(file))?
        .ok_or_else(|| LynnError::tls(format!("no private key found in {path}")))
}

/// Loads a root store populated from a PEM CA bundle file.
pub(crate) fn load_root_store(path: &str) -> Result<RootCertStore> {
    let certs = load_certs(path)?;
    let mut roots = RootCertStore::empty();
    for cert in certs {
        roots
            .add(cert)
            .map_err(|e| LynnError::tls(format!("failed to add CA from {path}: {e}")))?;
    }
    Ok(roots)
}

/// The process-wide crypto provider (ring), installed once.
#[allow(deprecated)]
fn provider() -> Arc<CryptoProvider> {
    Arc::new(ring_provider::default_provider())
}

const MIN_FRAGMENT_SIZE: usize = 32;
const MAX_FRAGMENT_SIZE: usize = 16389;

/// Validates the optional TLS record fragment size against rustls' bounds.
pub(crate) fn validate_max_fragment_size(size: Option<usize>) -> Result<()> {
    if let Some(size) = size
        && !(MIN_FRAGMENT_SIZE..=MAX_FRAGMENT_SIZE).contains(&size)
    {
        return Err(LynnError::config(format!(
            "TLS max_fragment_size must be in {MIN_FRAGMENT_SIZE}..={MAX_FRAGMENT_SIZE}, got {size}"
        )));
    }
    Ok(())
}

/// Builds a TLS 1.3 only server acceptor from the given configuration.
#[cfg(test)]
pub(crate) fn build_server_acceptor(config: &TlsServerConfig) -> Result<TlsAcceptor> {
    build_server_acceptor_mode(config, false)
}

pub(crate) fn build_server_acceptor_mode(
    config: &TlsServerConfig,
    secure_transport: bool,
) -> Result<TlsAcceptor> {
    if config.handshake_timeout_secs == 0 {
        return Err(LynnError::config(
            "TLS handshake_timeout_secs must be greater than zero",
        ));
    }
    validate_max_fragment_size(config.max_fragment_size)?;
    if secure_transport {
        if config.max_early_data_size > 0 {
            return Err(LynnError::config(
                "TLS over UDP disables early data (max_early_data_size must be 0)",
            ));
        }
        if config.send_half_rtt_data {
            return Err(LynnError::config(
                "TLS over UDP disables 0.5-RTT data (send_half_rtt_data must be false)",
            ));
        }
        if config.send_tls13_tickets.is_some_and(|tickets| tickets > 0) {
            return Err(LynnError::config(
                "TLS over UDP disables TLS 1.3 session tickets (send_tls13_tickets must be 0)",
            ));
        }
        if config.max_tls13_tickets.is_some_and(|tickets| tickets > 0) {
            return Err(LynnError::config(
                "TLS over UDP disables TLS 1.3 session tickets (max_tls13_tickets must be 0)",
            ));
        }
    }

    let certs = load_certs(&config.cert_path)?;
    let key = load_private_key(&config.key_path)?;

    let builder = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| LynnError::tls(format!("failed to enable TLS 1.3: {e}")))?;

    let builder = match &config.client_ca_path {
        Some(ca_path) => {
            let roots = load_root_store(ca_path)?;
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider(),
            )
            .build()
            .map_err(|e| LynnError::tls(format!("failed to build client verifier: {e}")))?;
            builder.with_client_cert_verifier(verifier)
        },
        None => builder.with_no_client_auth(),
    };

    let mut server_config = builder
        .with_single_cert(certs, key)
        .map_err(|e| LynnError::tls(format!("invalid server certificate/key pair: {e}")))?;

    server_config.alpn_protocols = config.alpn_protocols.clone();
    server_config.max_fragment_size = config.max_fragment_size;
    server_config.ignore_client_order = config.ignore_client_order;
    if let Some(tickets) = config.send_tls13_tickets {
        server_config.send_tls13_tickets = tickets;
    }
    if let Some(tickets) = config.max_tls13_tickets {
        server_config.max_tls13_tickets = tickets;
    }
    server_config.max_early_data_size = config.max_early_data_size;
    server_config.send_half_rtt_data = config.send_half_rtt_data;

    if secure_transport {
        server_config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        server_config.send_tls13_tickets = 0;
        server_config.max_tls13_tickets = 0;
        server_config.max_early_data_size = 0;
        server_config.send_half_rtt_data = false;
    }
    Ok(TlsAcceptor::from(Arc::new(server_config)))
}

/// A ready-to-use client TLS endpoint: connector plus the resolved server name.
#[derive(Clone)]
pub(crate) struct ClientTls {
    pub(crate) connector: TlsConnector,
    pub(crate) server_name: ServerName<'static>,
}

/// Builds a TLS 1.3 only client connector from the given configuration and
/// resolves the server name to verify against.
#[cfg(test)]
pub(crate) fn build_client_tls(config: &TlsClientConfig, fallback_addr: &str) -> Result<ClientTls> {
    build_client_tls_mode(config, fallback_addr, false)
}

pub(crate) fn build_client_tls_mode(
    config: &TlsClientConfig,
    fallback_addr: &str,
    secure_transport: bool,
) -> Result<ClientTls> {
    validate_max_fragment_size(config.max_fragment_size)?;
    if secure_transport {
        if config.danger_accept_invalid_certs {
            return Err(LynnError::config(
                "TLS over UDP requires certificate verification",
            ));
        }
        if config.enable_early_data {
            return Err(LynnError::config(
                "TLS over UDP disables early data (enable_early_data must be false)",
            ));
        }
        if config.session_resumption == Some(true) {
            return Err(LynnError::config(
                "TLS over UDP disables session resumption",
            ));
        }
    }
    let server_name = resolve_server_name(config, fallback_addr)?;

    let builder = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| LynnError::tls(format!("failed to enable TLS 1.3: {e}")))?;

    let builder = if config.danger_accept_invalid_certs {
        tracing::warn!(
            "TLS server certificate verification is DISABLED (danger_accept_invalid_certs); only use in development"
        );
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoServerCertVerifier::new()))
    } else {
        let ca_path = config.ca_cert_path.as_deref().ok_or_else(|| {
            LynnError::tls(
                "no TLS trust anchor configured: set `ca_cert_path` (or enable `danger_accept_invalid_certs` for development)",
            )
        })?;
        let roots = load_root_store(ca_path)?;
        builder.with_root_certificates(roots)
    };
    let mut client_config = match (&config.client_cert_path, &config.client_key_path) {
        (Some(cert_path), Some(key_path)) => builder
            .with_client_auth_cert(load_certs(cert_path)?, load_private_key(key_path)?)
            .map_err(|e| LynnError::tls(format!("invalid client certificate/key pair: {e}")))?,
        (None, None) => builder.with_no_client_auth(),
        _ => {
            return Err(LynnError::tls(
                "TLS client authentication requires both certificate and private key",
            ));
        },
    };

    client_config.alpn_protocols = config.alpn_protocols.clone();
    client_config.max_fragment_size = config.max_fragment_size;
    client_config.enable_sni = config.enable_sni;
    if let Some(enabled) = config.session_resumption {
        client_config.resumption = if enabled {
            rustls::client::Resumption::default()
        } else {
            rustls::client::Resumption::disabled()
        };
    }
    client_config.enable_early_data = config.enable_early_data;

    if secure_transport {
        client_config.resumption = rustls::client::Resumption::disabled();
        client_config.enable_early_data = false;
    }
    Ok(ClientTls {
        connector: TlsConnector::from(Arc::new(client_config)),
        server_name,
    })
}

/// Resolves the server name used for SNI and certificate verification.
pub(crate) fn resolve_server_name(
    config: &TlsClientConfig,
    fallback_addr: &str,
) -> Result<ServerName<'static>> {
    let raw = match &config.server_name {
        Some(name) => name.clone(),
        // SocketAddr retains IPv6 brackets only in its display representation.
        None => {
            let addr: SocketAddr = fallback_addr.parse().map_err(|e| {
                LynnError::tls(format!("invalid TLS server address '{fallback_addr}': {e}"))
            })?;
            return Ok(ServerName::from(addr.ip()));
        },
    };
    ServerName::try_from(raw.clone())
        .map_err(|e| LynnError::tls(format!("invalid TLS server name '{raw}': {e}")))
}

/// A `ServerCertVerifier` that accepts every server certificate.
///
/// Only used when the user explicitly opted into
/// `danger_accept_invalid_certs`.
#[derive(Debug)]
struct NoServerCertVerifier {
    supported_schemes: Vec<rustls::SignatureScheme>,
}

impl NoServerCertVerifier {
    #[allow(deprecated)]
    fn new() -> Self {
        Self {
            supported_schemes: ring_provider::default_provider()
                .signature_verification_algorithms
                .supported_schemes(),
        }
    }
}

impl ServerCertVerifier for NoServerCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.supported_schemes.clone()
    }
}

#[cfg(test)]
#[path = "tls_identity_tests.rs"]
mod identity_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::tls::tls_config::TlsClientConfigBuilder;

    fn expect_tls_err<T>(result: Result<T>) -> LynnError {
        match result {
            Err(e) => e,
            Ok(_) => panic!("expected a TLS configuration error"),
        }
    }

    #[test]
    fn server_acceptor_fails_fast_on_missing_cert() {
        let cfg = TlsServerConfig::new("/nonexistent/cert.pem", "/nonexistent/key.pem");
        let err = expect_tls_err(build_server_acceptor(&cfg));
        assert!(err.to_string().contains("cert.pem"), "got: {err}");
    }

    #[test]
    fn client_tls_requires_a_trust_anchor_by_default() {
        let cfg = TlsClientConfig::default();
        let err = expect_tls_err(build_client_tls(&cfg, "[::1]:9177"));
        assert!(err.to_string().contains("trust anchor"), "got: {err}");
    }

    #[test]
    fn client_tls_danger_mode_needs_no_ca() {
        let cfg = TlsClientConfigBuilder::new()
            .with_danger_accept_invalid_certs()
            .build();
        let tls = build_client_tls(&cfg, "127.0.0.1:9177").expect("danger mode builds");
        assert_eq!(
            tls.server_name.to_str().as_ref(),
            "127.0.0.1",
            "server name defaults to the address host"
        );
    }

    #[test]
    fn ipv6_socket_names_resolve_to_ip_addresses() {
        let cfg = TlsClientConfig::default();
        for addr in ["127.0.0.1:9177", "[::1]:9177", "[2001:db8::1234]:9177"] {
            let socket: std::net::SocketAddr = addr.parse().unwrap();
            assert_eq!(
                resolve_server_name(&cfg, addr).unwrap(),
                ServerName::from(socket.ip())
            );
        }
        assert!(resolve_server_name(&cfg, "not a socket address").is_err());
    }

    #[test]
    fn server_name_override_wins() {
        let cfg = TlsClientConfigBuilder::new()
            .with_ca_cert_path("/nonexistent/ca.pem")
            .with_server_name("example.test")
            .build();
        // Fails later on the missing CA file, but the name must resolve first.
        let err = expect_tls_err(build_client_tls(&cfg, "[::1]:9177"));
        assert!(
            err.to_string().contains("ca.pem"),
            "name resolution passed, CA load failed: {err}"
        );
    }

    #[test]
    fn invalid_server_name_is_rejected() {
        let cfg = TlsClientConfigBuilder::new()
            .with_danger_accept_invalid_certs()
            .with_server_name("")
            .build();
        let err = expect_tls_err(build_client_tls(&cfg, "127.0.0.1:9177"));
        assert!(err.to_string().contains("server name"), "got: {err}");
    }

    #[test]
    fn handshake_timeout_and_fragment_bounds_are_validated_before_loading_files() {
        let base = TlsServerConfig::new("/nonexistent/cert.pem", "/nonexistent/key.pem");
        let err = expect_tls_err(build_server_acceptor_mode(
            &base.clone().with_handshake_timeout_secs(0),
            false,
        ));
        assert!(matches!(err, LynnError::Config(_)), "got: {err}");
        assert!(
            err.to_string().contains("handshake_timeout_secs"),
            "got: {err}"
        );
        for size in [0, 31, 16390] {
            let err = expect_tls_err(build_server_acceptor_mode(
                &base.clone().with_max_fragment_size(size),
                false,
            ));
            assert!(matches!(err, LynnError::Config(_)), "got: {err}");
            assert!(err.to_string().contains("max_fragment_size"), "got: {err}");
            let cfg = TlsClientConfigBuilder::new()
                .with_max_fragment_size(size)
                .build();
            let err = expect_tls_err(build_client_tls_mode(&cfg, "127.0.0.1:9177", false));
            assert!(matches!(err, LynnError::Config(_)), "got: {err}");
            assert!(err.to_string().contains("max_fragment_size"), "got: {err}");
        }
    }

    #[test]
    fn secure_transport_rejects_disabled_session_features() {
        let base = TlsServerConfig::new("/nonexistent/cert.pem", "/nonexistent/key.pem");
        for cfg in [
            base.clone().with_half_rtt_data(true),
            base.clone().with_tls13_tickets(1),
            base.clone().with_max_tls13_tickets(1),
            base.clone().with_max_early_data_size(1),
        ] {
            let err = expect_tls_err(build_server_acceptor_mode(&cfg, true));
            assert!(matches!(err, LynnError::Config(_)), "got: {err}");
        }
        let base_client = TlsClientConfigBuilder::new();
        for cfg in [
            base_client.clone().with_early_data(true).build(),
            base_client.clone().with_session_resumption(true).build(),
        ] {
            let err = expect_tls_err(build_client_tls_mode(&cfg, "127.0.0.1:9177", true));
            assert!(matches!(err, LynnError::Config(_)), "got: {err}");
        }
    }
}
