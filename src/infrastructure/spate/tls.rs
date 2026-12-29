//! QUIC v1 / TLS 1.3 configuration builders for Spate transport.
//!
//! - In plain Spate mode (`Mode::Plain`), when the caller does not supply an explicit
//!   `EndpointConfig::client_tls`, clients skip server certificate verification so independent
//!   processes can connect out of the box against each server's ephemeral self-signed QUIC
//!   certificate (still encrypted with TLS 1.3, but unauthenticated — trusted networks only).
//! - In `spate-tls` mode (`Mode::Tls` / `Mode::TlsMux`), `TlsServerConfig` and `TlsClientConfig`
//!   are translated directly into `spate-udp`'s native QUIC TLS 1.3 `ServerConfig` / `ClientConfig`
//!   (using `aws-lc-rs` hardware-accelerated suites), eliminating redundant double TLS 1.3 framing
//!   while enforcing every security invariant (TLS 1.3 only, strict CA + SNI/IP SAN verification,
//!   optional mTLS, no 0-RTT / session tickets / resumption / 0.5-RTT).

use std::sync::{Arc, LazyLock};

use rustls::crypto::{CryptoProvider, aws_lc_rs};

#[cfg(feature = "client")]
use rustls::{
    ClientConfig,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, ServerName, UnixTime},
};

#[cfg(all(feature = "spate-tls", any(feature = "server", feature = "client")))]
use crate::{
    LynnError, Result,
    infrastructure::tls::tls_provider::{
        load_certs, load_private_key, load_root_store, validate_max_fragment_size,
    },
};

#[cfg(all(feature = "spate-tls", feature = "server"))]
use crate::infrastructure::tls::tls_config::TlsServerConfig;

#[cfg(all(feature = "spate-tls", feature = "client"))]
use crate::infrastructure::tls::{tls_config::TlsClientConfig, tls_provider::resolve_server_name};

/// Process-wide QUIC TLS 1.3 `CryptoProvider` using `aws-lc-rs`, matching `spate-udp`'s
/// hardware-accelerated cipher suite priority.
#[cfg(any(feature = "client", all(feature = "spate-tls", feature = "server")))]
pub(crate) fn quic_crypto_provider() -> Arc<CryptoProvider> {
    static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| {
        let mut provider = aws_lc_rs::default_provider();
        provider.cipher_suites = vec![
            aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256,
            aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384,
            aws_lc_rs::cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
        ];
        Arc::new(provider)
    });
    Arc::clone(&PROVIDER)
}

#[cfg(feature = "client")]
#[derive(Debug)]
struct PlainSpateNoCertVerifier {
    supported_schemes: Vec<rustls::SignatureScheme>,
}

#[cfg(feature = "client")]
impl PlainSpateNoCertVerifier {
    fn new() -> Self {
        Self {
            supported_schemes: quic_crypto_provider()
                .signature_verification_algorithms
                .supported_schemes(),
        }
    }
}

#[cfg(feature = "client")]
impl ServerCertVerifier for PlainSpateNoCertVerifier {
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

#[cfg(feature = "client")]
fn build_plain_client_tls(alpn: Vec<Vec<u8>>) -> Arc<ClientConfig> {
    let mut cfg = ClientConfig::builder_with_provider(quic_crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("aws-lc-rs supports TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PlainSpateNoCertVerifier::new()))
        .with_no_client_auth();
    cfg.alpn_protocols = alpn;
    Arc::new(cfg)
}

/// Returns a TLS 1.3 QUIC client config that skips peer certificate verification,
/// used solely for plain Spate (`Mode::Plain`) when no explicit `EndpointConfig::client_tls`
/// was supplied.
#[cfg(feature = "client")]
pub(crate) fn plain_client_tls_with_alpn(alpn: &[Vec<u8>]) -> Arc<ClientConfig> {
    static DEFAULT_PLAIN_CLIENT_TLS: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
        build_plain_client_tls(vec![
            spate_udp::DEFAULT_ALPN_SPATE.to_vec(),
            spate_udp::DEFAULT_ALPN_H3.to_vec(),
        ])
    });
    if alpn.len() == 2
        && alpn[0] == spate_udp::DEFAULT_ALPN_SPATE
        && alpn[1] == spate_udp::DEFAULT_ALPN_H3
    {
        return Arc::clone(&DEFAULT_PLAIN_CLIENT_TLS);
    }
    build_plain_client_tls(alpn.to_vec())
}

#[cfg(all(feature = "spate-tls", feature = "server"))]
fn validate_spate_server_tls_config(config: &TlsServerConfig) -> Result<()> {
    if config.handshake_timeout_secs == 0 {
        return Err(LynnError::config(
            "TLS handshake_timeout_secs must be greater than zero",
        ));
    }
    validate_max_fragment_size(config.max_fragment_size)?;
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
    Ok(())
}

/// Builds a strict TLS 1.3 QUIC `ServerConfig` for `spate-tls` from [`TlsServerConfig`].
#[cfg(all(feature = "spate-tls", feature = "server"))]
pub(crate) fn build_spate_server_tls(
    config: &TlsServerConfig,
    default_alpn: &[Vec<u8>],
) -> Result<Arc<rustls::ServerConfig>> {
    validate_spate_server_tls_config(config)?;
    let certs = load_certs(&config.cert_path)?;
    let key = load_private_key(&config.key_path)?;
    let provider = quic_crypto_provider();

    let builder = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| LynnError::tls(format!("failed to enable TLS 1.3: {e}")))?;
    let builder = match &config.client_ca_path {
        Some(ca_path) => {
            let roots = load_root_store(ca_path)?;
            let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider,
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

    server_config.alpn_protocols = if config.alpn_protocols.is_empty() {
        default_alpn.to_vec()
    } else {
        config.alpn_protocols.clone()
    };
    server_config.max_fragment_size = config.max_fragment_size;
    server_config.ignore_client_order = config.ignore_client_order;
    server_config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    server_config.send_tls13_tickets = 0;
    server_config.max_tls13_tickets = 0;
    server_config.max_early_data_size = 0;
    server_config.send_half_rtt_data = false;
    Ok(Arc::new(server_config))
}

/// Ready-to-use native QUIC TLS 1.3 client settings for `spate-tls`.
#[cfg(all(feature = "spate-tls", feature = "client"))]
pub(crate) struct SpateClientTls {
    pub(crate) client_config: Arc<ClientConfig>,
    pub(crate) server_name: String,
}

#[cfg(all(feature = "spate-tls", feature = "client"))]
fn validate_spate_client_tls_config(config: &TlsClientConfig) -> Result<()> {
    validate_max_fragment_size(config.max_fragment_size)?;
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
    Ok(())
}

/// Builds a strict TLS 1.3 QUIC `ClientConfig` and resolved SNI/IP SAN server name for `spate-tls`.
#[cfg(all(feature = "spate-tls", feature = "client"))]
pub(crate) fn build_spate_client_tls(
    config: &TlsClientConfig,
    fallback_addr: &str,
    default_alpn: &[Vec<u8>],
) -> Result<SpateClientTls> {
    validate_spate_client_tls_config(config)?;
    let server_name = resolve_server_name(config, fallback_addr)?
        .to_str()
        .into_owned();
    let ca_path = config.ca_cert_path.as_deref().ok_or_else(|| {
        LynnError::tls(
            "no TLS trust anchor configured: set `ca_cert_path` (TLS over UDP requires certificate verification)",
        )
    })?;
    let roots = load_root_store(ca_path)?;
    let builder = ClientConfig::builder_with_provider(quic_crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| LynnError::tls(format!("failed to enable TLS 1.3: {e}")))?
        .with_root_certificates(roots);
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
    client_config.alpn_protocols = if config.alpn_protocols.is_empty() {
        default_alpn.to_vec()
    } else {
        config.alpn_protocols.clone()
    };
    client_config.max_fragment_size = config.max_fragment_size;
    client_config.enable_sni = config.enable_sni;
    client_config.resumption = rustls::client::Resumption::disabled();
    client_config.enable_early_data = false;
    Ok(SpateClientTls {
        client_config: Arc::new(client_config),
        server_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::spate::{Mode, SpateConfig};

    #[cfg(feature = "client")]
    #[test]
    fn plain_client_tls_uses_cache_for_default_alpn_and_preserves_explicit_client_tls() {
        let default_alpn = SpateConfig::default().endpoint.alpn_protocols;
        let a = plain_client_tls_with_alpn(&default_alpn);
        let b = plain_client_tls_with_alpn(&default_alpn);
        assert!(Arc::ptr_eq(&a, &b), "default ALPN config must be cached");
        assert_eq!(a.alpn_protocols, default_alpn);

        let custom_alpn = vec![b"custom-spate".to_vec()];
        let custom = plain_client_tls_with_alpn(&custom_alpn);
        assert_eq!(custom.alpn_protocols, custom_alpn);

        // Plain mode populates client_tls when unset, but never overrides explicit client_tls.
        let plain_cfg = SpateConfig::default();
        let ep_default = plain_cfg.effective_client_endpoint_config(Mode::Plain);
        assert!(ep_default.client_tls.is_some());

        let mut explicit_cfg = SpateConfig::default();
        explicit_cfg.endpoint.client_tls = Some(Arc::clone(&custom));
        let ep_explicit = explicit_cfg.effective_client_endpoint_config(Mode::Plain);
        assert!(Arc::ptr_eq(
            ep_explicit.client_tls.as_ref().unwrap(),
            &custom
        ));
    }

    #[cfg(all(feature = "spate-tls", feature = "client"))]
    #[test]
    fn spate_tls_mode_never_attaches_no_verify_plain_client_tls() {
        let cfg = SpateConfig::default();
        assert!(
            cfg.effective_client_endpoint_config(Mode::Tls)
                .client_tls
                .is_none()
        );
        assert!(
            cfg.effective_client_endpoint_config(Mode::TlsMux)
                .client_tls
                .is_none()
        );
    }

    #[cfg(all(feature = "spate-tls", feature = "server", feature = "client"))]
    #[test]
    fn spate_tls_builders_apply_alpn_fallback_override_and_ipv6_dns_sni() {
        use crate::infrastructure::spate::tls_tests::Certificates;
        use crate::infrastructure::tls::tls_config::{TlsClientConfig, TlsServerConfig};

        let certs = Certificates::new();
        let default_alpn = vec![b"spate".to_vec(), b"h3".to_vec()];

        let srv_default = build_spate_server_tls(
            &TlsServerConfig::new(&certs.server_cert, &certs.server_key),
            &default_alpn,
        )
        .unwrap();
        assert_eq!(srv_default.alpn_protocols, default_alpn);
        assert_eq!(srv_default.max_early_data_size, 0);
        assert!(!srv_default.send_half_rtt_data);
        assert_eq!(srv_default.send_tls13_tickets, 0);

        let srv_custom = build_spate_server_tls(
            &TlsServerConfig::new(&certs.server_cert, &certs.server_key)
                .with_alpn_protocols(vec![b"lynn-v2".to_vec()]),
            &default_alpn,
        )
        .unwrap();
        assert_eq!(srv_custom.alpn_protocols, vec![b"lynn-v2".to_vec()]);

        let cli_ipv6 = build_spate_client_tls(
            &TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                ..Default::default()
            },
            "[::1]:8443",
            &default_alpn,
        )
        .unwrap();
        assert_eq!(cli_ipv6.server_name, "::1");
        assert_eq!(cli_ipv6.client_config.alpn_protocols, default_alpn);

        let cli_dns = build_spate_client_tls(
            &TlsClientConfig {
                ca_cert_path: Some(certs.ca.clone()),
                server_name: Some("server.example.test".into()),
                alpn_protocols: vec![b"lynn-v2".to_vec()],
                ..Default::default()
            },
            "127.0.0.1:8443",
            &default_alpn,
        )
        .unwrap();
        assert_eq!(cli_dns.server_name, "server.example.test");
        assert_eq!(
            cli_dns.client_config.alpn_protocols,
            vec![b"lynn-v2".to_vec()]
        );
    }
}
