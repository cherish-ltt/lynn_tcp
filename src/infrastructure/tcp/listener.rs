use crate::application::server::server_config::LynnServerConfig;

pub(crate) enum TransportListener {
    Tcp(tokio::net::TcpListener),
    #[cfg(feature = "kcp")]
    Kcp(crate::infrastructure::kcp::listener::KcpListener),
    #[cfg(feature = "spate")]
    Spate(crate::infrastructure::spate::listener::SpateListener),
}

impl TransportListener {
    pub(crate) fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        match self {
            Self::Tcp(listener) => listener.local_addr(),
            #[cfg(feature = "kcp")]
            Self::Kcp(listener) => listener.local_addr(),
            #[cfg(feature = "spate")]
            Self::Spate(listener) => listener.local_addr(),
        }
    }

    pub(crate) async fn bind(config: &LynnServerConfig<'_>) -> crate::Result<Self> {
        #[cfg(feature = "spate")]
        if let Some(spate) = &config.spate {
            spate.validate()?;
            #[cfg(feature = "kcp")]
            if config.kcp.is_some() {
                return Err(crate::LynnError::config(
                    "Spate cannot be combined with KCP",
                ));
            }
            #[cfg(all(feature = "tls", not(feature = "spate-tls")))]
            if config.tls.is_some() {
                return Err(crate::LynnError::config(
                    "Spate cannot be combined with TLS",
                ));
            }
            let mode = crate::infrastructure::spate::Mode::Plain;
            #[cfg(feature = "spate-tls")]
            let mode = if config.tls.is_some() {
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
                    if let Some(tls) = &config.tls {
                        spate.handshake_timeout_secs =
                            spate.handshake_timeout_secs.min(tls.handshake_timeout_secs);
                    }
                }
                spate
            };
            return Ok(Self::Spate(
                crate::infrastructure::spate::listener::SpateListener::bind_with_marks(
                    &config.server_addr.to_string(),
                    spate,
                    config.server_max_connections.copied(),
                    mode,
                    (*config.message_header_mark, *config.message_tail_mark),
                )
                .await?,
            ));
        }
        #[cfg(feature = "kcp")]
        if let Some(kcp) = &config.kcp {
            kcp.validate()?;
            #[cfg(all(feature = "tls", not(feature = "kcp-tls")))]
            if config.tls.is_some() {
                return Err(crate::LynnError::config("TLS over KCP is not supported"));
            }
            let mode = crate::infrastructure::kcp::Mode::Plain;
            #[cfg(feature = "kcp-tls")]
            let mode = if config.tls.is_some() {
                crate::infrastructure::kcp::Mode::Tls
            } else {
                mode
            };
            return Ok(Self::Kcp(
                crate::infrastructure::kcp::listener::KcpListener::bind(
                    &config.server_addr.to_string(),
                    kcp.clone(),
                    mode,
                )
                .await?,
            ));
        }
        Ok(Self::Tcp(
            tokio::net::TcpListener::bind(config.server_addr).await?,
        ))
    }
}
