use std::net::SocketAddr;

/// Transport-layer listener binding parameters decoupled from `LynnServerConfig`.
pub(crate) struct ListenerBindConfig<'a> {
    pub(crate) addr: SocketAddr,
    #[cfg(feature = "spate")]
    pub(crate) max_connections: Option<usize>,
    #[cfg(feature = "spate")]
    pub(crate) marks: (u16, u16),
    #[cfg(any(feature = "kcp", feature = "spate"))]
    pub(crate) has_tls: bool,
    #[cfg(feature = "spate-tls")]
    pub(crate) tls: Option<&'a crate::infrastructure::tls::tls_config::TlsServerConfig>,
    #[cfg(feature = "kcp")]
    pub(crate) kcp: Option<&'a crate::infrastructure::kcp::KcpConfig>,
    #[cfg(feature = "spate")]
    pub(crate) spate: Option<&'a crate::infrastructure::spate::SpateConfig>,
    #[cfg(not(any(feature = "kcp", feature = "spate")))]
    pub(crate) _marker: std::marker::PhantomData<&'a ()>,
}

pub(crate) enum TransportListener {
    Tcp(tokio::net::TcpListener),
    #[cfg(feature = "kcp")]
    Kcp(crate::infrastructure::kcp::listener::KcpListener),
    #[cfg(feature = "spate")]
    Spate(crate::infrastructure::spate::listener::SpateListener),
}

impl TransportListener {
    pub(crate) fn local_addr(&self) -> std::io::Result<SocketAddr> {
        match self {
            Self::Tcp(listener) => listener.local_addr(),
            #[cfg(feature = "kcp")]
            Self::Kcp(listener) => listener.local_addr(),
            #[cfg(feature = "spate")]
            Self::Spate(listener) => listener.local_addr(),
        }
    }

    pub(crate) async fn bind(config: &ListenerBindConfig<'_>) -> crate::Result<Self> {
        #[cfg(feature = "spate")]
        if let Some(spate) = config.spate {
            spate.validate()?;
            #[cfg(feature = "kcp")]
            if config.kcp.is_some() {
                return Err(crate::LynnError::config(
                    "Spate cannot be combined with KCP",
                ));
            }
            #[cfg(all(feature = "tls", not(feature = "spate-tls")))]
            if config.has_tls {
                return Err(crate::LynnError::config(
                    "Spate cannot be combined with TLS",
                ));
            }
            let mode = crate::infrastructure::spate::Mode::Plain;
            #[cfg(feature = "spate-tls")]
            let mode = if config.has_tls {
                spate.tls_mode()
            } else {
                mode
            };
            #[cfg(not(feature = "spate-tls"))]
            let spate = spate.clone();
            #[cfg(feature = "spate-tls")]
            let spate = {
                let mut spate = spate.clone();
                if matches!(
                    mode,
                    crate::infrastructure::spate::Mode::Tls
                        | crate::infrastructure::spate::Mode::TlsMux
                ) {
                    spate.validate_tls()?;
                    let tls = config.tls.ok_or_else(|| {
                        crate::LynnError::config("missing TLS configuration for Spate")
                    })?;
                    let server_tls = crate::infrastructure::spate::tls::build_spate_server_tls(
                        tls,
                        &spate.endpoint.alpn_protocols,
                    )?;
                    spate.handshake_timeout_secs =
                        spate.handshake_timeout_secs.min(tls.handshake_timeout_secs);
                    spate.endpoint.handshake_timeout =
                        std::time::Duration::from_secs(spate.handshake_timeout_secs);
                    spate.endpoint.server_tls = Some(server_tls);
                } else {
                    spate.endpoint.handshake_timeout =
                        std::time::Duration::from_secs(spate.handshake_timeout_secs);
                }
                spate
            };
            #[cfg(not(feature = "spate-tls"))]
            let spate = {
                let mut spate = spate;
                spate.endpoint.handshake_timeout =
                    std::time::Duration::from_secs(spate.handshake_timeout_secs);
                spate
            };
            return Ok(Self::Spate(
                crate::infrastructure::spate::listener::SpateListener::bind_with_marks(
                    &config.addr.to_string(),
                    spate,
                    config.max_connections,
                    mode,
                    config.marks,
                )
                .await?,
            ));
        }
        #[cfg(feature = "kcp")]
        if let Some(kcp) = config.kcp {
            kcp.validate()?;
            #[cfg(all(feature = "tls", not(feature = "kcp-tls")))]
            if config.has_tls {
                return Err(crate::LynnError::config("TLS over KCP is not supported"));
            }
            let mode = crate::infrastructure::kcp::Mode::Plain;
            #[cfg(feature = "kcp-tls")]
            let mode = if config.has_tls {
                crate::infrastructure::kcp::Mode::Tls
            } else {
                mode
            };
            return Ok(Self::Kcp(
                crate::infrastructure::kcp::listener::KcpListener::bind(
                    &config.addr.to_string(),
                    kcp.clone(),
                    mode,
                )
                .await?,
            ));
        }
        Ok(Self::Tcp(tokio::net::TcpListener::bind(config.addr).await?))
    }
}
