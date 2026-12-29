//! Client connection lifecycle: connect attempts, automatic reconnection, and state tracking.

use std::time::Duration;

use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
    time,
};
use tracing::{error, info, warn};

use super::connection_state::ConnectionState;

use crate::{
    LynnError, application::client::client_common::run_connection_pumps,
    application::client::client_config::LynnClientConfig,
    domain::model::handler_result::HandlerResult, domain::model::input_buf_vo::InputBufVO,
    infrastructure::tcp::stream::LynnStream,
};

pub(super) struct ConnectionParams {
    addr: String,
    #[cfg(feature = "kcp")]
    kcp: Option<Box<crate::infrastructure::kcp::KcpConfig>>,
    #[cfg(feature = "spate")]
    spate: Option<Box<crate::infrastructure::spate::SpateConfig>>,
    #[cfg(feature = "spate-tls")]
    spate_tls: bool,
    check_heart_interval_secs: u64,
    connect_timeout_secs: u64,
    reconnect_max_attempts: usize,
    reconnect_interval_secs: u64,
    message_header_mark: u16,
    message_tail_mark: u16,
    max_receive_bytes_size: usize,
    #[cfg(feature = "tls")]
    tls: Option<Box<crate::infrastructure::tls::tls_provider::ClientTls>>,
}

impl ConnectionParams {
    /// Builds owned connection parameters from the client configuration.
    /// Invalid transport configuration fails before any connect attempt.
    pub(super) fn from_config(config: &LynnClientConfig<'_>) -> Result<Self, LynnError> {
        config.validate()?;
        let addr = config.server_addr.to_string();
        let connect_timeout_secs = config.connect_timeout_secs.max(1);
        #[cfg(feature = "spate-tls")]
        let spate_tls = config.spate.is_some() && config.tls.is_some();
        #[cfg(feature = "spate")]
        let spate = match config.spate.clone() {
            Some(mut spate) => {
                spate.endpoint.handshake_timeout = Duration::from_secs(connect_timeout_secs);
                #[cfg(feature = "spate-tls")]
                if let Some(tls_config) = config.tls.as_ref() {
                    let quic_tls = crate::infrastructure::spate::tls::build_spate_client_tls(
                        tls_config,
                        &addr,
                        &spate.endpoint.alpn_protocols,
                    )?;
                    spate.endpoint.client_tls = Some(quic_tls.client_config);
                    spate.endpoint.server_name = quic_tls.server_name;
                }
                Some(Box::new(spate))
            },
            None => None,
        };
        Ok(Self {
            addr,
            #[cfg(feature = "kcp")]
            kcp: config.kcp.clone().map(Box::new),
            #[cfg(feature = "spate")]
            spate,
            #[cfg(feature = "spate-tls")]
            spate_tls,
            check_heart_interval_secs: config.client_check_heart_interval,
            connect_timeout_secs,
            reconnect_max_attempts: config.reconnect_max_attempts.max(1),
            reconnect_interval_secs: config.reconnect_interval_secs,
            message_header_mark: config.message_header_mark,
            message_tail_mark: config.message_tail_mark,
            max_receive_bytes_size: config.max_receive_bytes_size,
            #[cfg(feature = "tls")]
            tls: match config.tls.as_ref() {
                Some(tls_config) => {
                    #[cfg(feature = "spate-tls")]
                    if spate_tls {
                        None
                    } else {
                        #[cfg(feature = "kcp-tls")]
                        let secure_kcp = config.kcp.is_some();
                        #[cfg(not(feature = "kcp-tls"))]
                        let secure_kcp = false;
                        Some(Box::new(
                            crate::infrastructure::tls::tls_provider::build_client_tls_mode(
                                tls_config,
                                &config.server_addr.to_string(),
                                secure_kcp,
                            )?,
                        ))
                    }
                    #[cfg(not(feature = "spate-tls"))]
                    {
                        #[cfg(feature = "kcp-tls")]
                        let secure_kcp = config.kcp.is_some();
                        #[cfg(not(feature = "kcp-tls"))]
                        let secure_kcp = false;
                        Some(Box::new(
                            crate::infrastructure::tls::tls_provider::build_client_tls_mode(
                                tls_config,
                                &config.server_addr.to_string(),
                                secure_kcp,
                            )?,
                        ))
                    }
                },
                None => None,
            },
        })
    }
}

#[cfg(feature = "kcp-tls")]
async fn connect_udp_tls<T>(
    tls: &crate::infrastructure::tls::tls_provider::ClientTls,
    stream: T,
    expected_ready: &[u8],
    label: &str,
) -> Result<tokio_rustls::TlsStream<crate::infrastructure::tcp::stream::TransportFlush<T>>, LynnError>
where
    T: tokio::io::AsyncRead
        + tokio::io::AsyncWrite
        + crate::infrastructure::tcp::stream::FlushToTransport
        + Unpin,
{
    use crate::infrastructure::tcp::stream::TransportFlush;
    use tokio::io::AsyncReadExt;
    let mut stream = tls
        .connector
        .connect(tls.server_name.clone(), TransportFlush(stream))
        .await
        .map_err(|e| LynnError::tls(format!("{label} TLS handshake failed: {e}")))?;
    let mut ready = vec![0; expected_ready.len()];
    stream
        .read_exact(&mut ready)
        .await
        .map_err(|e| LynnError::tls(format!("{label} TLS server readiness failed: {e}")))?;
    if ready != expected_ready {
        return Err(LynnError::tls(format!(
            "invalid {label} TLS server readiness"
        )));
    }
    Ok(stream.into())
}

/// Performs one connect attempt with the configured transport and handshake.
async fn try_connect(params: &ConnectionParams) -> Result<LynnStream, LynnError> {
    let timeout = Duration::from_secs(params.connect_timeout_secs);
    #[cfg(feature = "spate")]
    if let Some(config) = &params.spate {
        use crate::infrastructure::spate::Mode;
        let peer = params
            .addr
            .parse()
            .map_err(|e| LynnError::config(format!("invalid Spate address: {e}")))?;
        let attempt = async {
            let mode = Mode::Plain;
            #[cfg(feature = "spate-tls")]
            let mode = if params.spate_tls {
                config.tls_mode()
            } else {
                mode
            };
            #[cfg(feature = "spate-tls")]
            if matches!(mode, Mode::TlsMux) {
                let stream = crate::infrastructure::spate::tls_mux::SpateTlsMuxStream::connect(
                    peer,
                    config,
                    (params.message_header_mark, params.message_tail_mark),
                )
                .await
                .map_err(|error| LynnError::tls(error.to_string()))?;
                return Ok(LynnStream::SpateTlsMux(Box::new(stream)));
            }
            let stream =
                crate::infrastructure::spate::stream::SpateStream::connect(peer, config, mode)
                    .await
                    .map_err(|error| {
                        #[cfg(feature = "spate-tls")]
                        if params.spate_tls {
                            return LynnError::tls(format!("Spate TLS handshake failed: {error}"));
                        }
                        LynnError::from(error)
                    })?;
            Ok(LynnStream::Spate(Box::new(stream)))
        };
        return time::timeout(timeout, attempt)
            .await
            .map_err(|_| LynnError::timeout("Spate connection attempt timed out"))?;
    }
    #[cfg(feature = "kcp")]
    if let Some(config) = &params.kcp {
        use crate::infrastructure::kcp::{Mode, stream::KcpStream};
        let peer = params
            .addr
            .parse()
            .map_err(|e| LynnError::config(format!("invalid KCP address: {e}")))?;
        let attempt = async {
            let mode = Mode::Plain;
            #[cfg(feature = "kcp-tls")]
            let mode = if params.tls.is_some() {
                Mode::Tls
            } else {
                mode
            };
            let stream = KcpStream::connect(peer, (**config).clone(), mode).await?;
            #[cfg(feature = "kcp-tls")]
            if let Some(tls) = &params.tls {
                let tls_stream =
                    connect_udp_tls(tls, stream, crate::infrastructure::kcp::TLS_READY, "KCP")
                        .await?;
                return Ok(LynnStream::KcpTls(Box::new(tls_stream)));
            }
            Ok(LynnStream::Kcp(stream))
        };
        return time::timeout(timeout, attempt)
            .await
            .map_err(|_| LynnError::timeout("KCP connection attempt timed out"))?;
    }

    let tcp = time::timeout(timeout, TcpStream::connect(&params.addr))
        .await
        .map_err(|_| {
            LynnError::timeout(format!(
                "connect to {} timed out after {}s",
                params.addr, params.connect_timeout_secs
            ))
        })??;
    #[cfg(feature = "tls")]
    if let Some(tls) = &params.tls {
        let tls_stream =
            time::timeout(timeout, tls.connector.connect(tls.server_name.clone(), tcp))
                .await
                .map_err(|_| {
                    LynnError::timeout(format!(
                        "TLS handshake with {} timed out after {}s",
                        params.addr, params.connect_timeout_secs
                    ))
                })?
                .map_err(|e| {
                    LynnError::tls(format!("TLS handshake with {} failed: {e}", params.addr))
                })?;
        return Ok(LynnStream::Tls(Box::new(tls_stream.into())));
    }
    Ok(LynnStream::Plain(tcp))
}

/// Discards messages queued while the connection was down (e.g. heartbeats),
/// so senders are not back-pressured by undeliverable frames.
fn drain_write_queue(rx_write: &mut mpsc::Receiver<HandlerResult>) -> usize {
    let mut dropped = 0;
    while let Ok(message) = rx_write.try_recv() {
        drop(message);
        dropped += 1;
    }
    dropped
}

/// The connection supervisor: keeps exactly one live connection to the
/// server, reconnecting up to `reconnect_max_attempts` times per session.
///
/// `init_tx` reports the outcome of the initial connect session (resolved
/// once, on first success or after all initial attempts fail).
pub(super) async fn connection_supervisor(
    params: ConnectionParams,
    tx_read: mpsc::Sender<InputBufVO>,
    mut rx_write: mpsc::Receiver<HandlerResult>,
    state_tx: watch::Sender<ConnectionState>,
    mut init_tx: Option<oneshot::Sender<crate::Result<()>>>,
) {
    let max_attempts = params.reconnect_max_attempts;
    let heartbeat_interval = Duration::from_secs(params.check_heart_interval_secs);
    let mut attempts: usize = 0;
    let mut generation = 0;
    loop {
        // If the client itself is gone (its receive half dropped), stop.
        if tx_read.is_closed() {
            info!("Client - [connection supervisor] client dropped, exiting");
            break;
        }
        match Box::pin(try_connect(&params)).await {
            Ok(stream) => {
                attempts = 0;
                generation += 1;
                // Publish transport readiness before resolving the initial start().
                state_tx.send_replace(ConnectionState::Connected { generation });
                if let Some(init) = init_tx.take() {
                    let _ = init.send(Ok(()));
                }
                info!(
                    "Client - [connection supervisor] connected to [server_addr:{}]",
                    params.addr
                );

                run_connection_pumps(
                    stream,
                    params.message_header_mark,
                    params.message_tail_mark,
                    params.max_receive_bytes_size,
                    heartbeat_interval,
                    generation == 1,
                    tx_read.clone(),
                    &mut rx_write,
                )
                .await;

                state_tx.send_replace(ConnectionState::Reconnecting { generation });
                let dropped = drain_write_queue(&mut rx_write);
                if dropped > 0 {
                    warn!(
                        "Client - [connection supervisor] dropped {} stale queued messages after disconnect",
                        dropped
                    );
                }
                warn!(
                    "Client - [connection supervisor] connection lost, reconnecting to {} (up to {} attempts)",
                    params.addr, max_attempts
                );
            },
            Err(e) => {
                attempts += 1;
                if attempts >= max_attempts {
                    error!(
                        "Client - [connection supervisor] connect to server {} failed after {} attempts: {}",
                        params.addr, max_attempts, e
                    );
                    if let Some(init) = init_tx.take() {
                        let _ = init.send(Err(e));
                    }
                    break;
                }
                warn!(
                    "Client - [connection supervisor] connect attempt {}/{} failed: {}",
                    attempts, max_attempts, e
                );
            },
        }
        time::sleep(Duration::from_secs(params.reconnect_interval_secs)).await;
    }
    drop(rx_write);
    drop(tx_read);
    state_tx.send_replace(ConnectionState::Stopped { generation });
}

#[cfg(all(test, feature = "spate"))]
mod spate_config_tests {
    use super::*;
    use crate::application::client::client_config::LynnClientConfigBuilder;
    use crate::infrastructure::spate::SpateConfig;
    use spate_udp::EndpointConfig;

    #[test]
    fn validates_spate_configuration_before_connecting() {
        let invalid = SpateConfig {
            endpoint: EndpointConfig {
                max_connections: 0,
                ..EndpointConfig::default()
            },
            ..SpateConfig::default()
        };
        let config = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_spate(invalid)
            .build();
        assert!(matches!(
            ConnectionParams::from_config(&config),
            Err(LynnError::Config(_))
        ));
    }

    #[test]
    fn rejects_zero_channel_and_receive_sizes() {
        static ZERO: usize = 0;
        let zero_channel = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_server_single_channel_size(&ZERO)
            .build();
        assert!(matches!(
            ConnectionParams::from_config(&zero_channel),
            Err(LynnError::Config(message)) if message == "client channel size must be greater than zero"
        ));
        let zero_receive = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_max_receive_bytes_size(&ZERO)
            .build();
        assert!(matches!(
            ConnectionParams::from_config(&zero_receive),
            Err(LynnError::Config(message)) if message == "client max_receive_bytes_size must be greater than zero"
        ));
    }

    #[cfg(all(feature = "spate-tls", feature = "tls"))]
    #[test]
    fn validates_spate_tls_multi_stream_bounds() {
        let tls = || {
            crate::infrastructure::tls::tls_config::TlsClientConfigBuilder::new()
                .with_ca_cert_path("missing-ca.pem")
                .build()
        };

        // 17 distinct stream ids exceeds the 16-stream TLS-mux cap.
        let mut too_many = SpateConfig::default();
        too_many.endpoint.max_concurrent_streams = 32;
        for method in 1..=16u16 {
            too_many = too_many.with_stream_route(method, u64::from(method) * 4);
        }
        let config = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_spate(too_many)
            .with_tls(tls())
            .build();
        assert!(matches!(
            ConnectionParams::from_config(&config),
            Err(LynnError::Config(message))
                if message == "TLS over Spate supports at most 16 distinct stream ids, got 17"
        ));

        // More distinct streams than max_concurrent_streams fails base validation.
        let mut under_cap = SpateConfig::default().with_stream_route(2, 4);
        under_cap.endpoint.max_concurrent_streams = 1;
        let config = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_spate(under_cap)
            .with_tls(tls())
            .build();
        assert!(matches!(
            ConnectionParams::from_config(&config),
            Err(LynnError::Config(message))
                if message.contains("distinct stream ids but max_concurrent_streams is 1")
        ));

        // 16 distinct streams passes Spate TLS validation (fails only when reading missing CA).
        let mut exact_cap = SpateConfig::default();
        exact_cap.endpoint.max_concurrent_streams = 16;
        for method in 1..=15u16 {
            exact_cap = exact_cap.with_stream_route(method, u64::from(method) * 4);
        }
        let config = LynnClientConfigBuilder::new()
            .with_server_addr("127.0.0.1:9177")
            .unwrap()
            .with_spate(exact_cap)
            .with_tls(tls())
            .build();
        assert!(matches!(
            ConnectionParams::from_config(&config),
            Err(LynnError::Tls(_))
        ));
    }

    #[cfg(any(feature = "kcp", feature = "tls"))]
    fn assert_config_error(result: Result<ConnectionParams, LynnError>, expected: &str) {
        match result {
            Err(LynnError::Config(message)) => assert_eq!(message, expected),
            Err(other) => panic!("expected config error, got {other:?}"),
            Ok(_) => panic!("mixed transport configuration must fail"),
        }
    }

    #[cfg(any(feature = "kcp", feature = "tls"))]
    #[test]
    fn rejects_spate_combined_with_kcp_or_tls() {
        let base = || {
            LynnClientConfigBuilder::new()
                .with_server_addr("127.0.0.1:9177")
                .unwrap()
                .with_spate(SpateConfig::default())
        };
        #[cfg(feature = "kcp")]
        {
            let config = base()
                .with_kcp(crate::infrastructure::kcp::KcpConfig::default())
                .build();
            assert_config_error(
                ConnectionParams::from_config(&config),
                "Spate cannot be combined with KCP",
            );
        }
        #[cfg(all(feature = "tls", not(feature = "spate-tls")))]
        {
            let config = base()
                .with_tls(crate::infrastructure::tls::tls_config::TlsClientConfig::default())
                .build();
            assert_config_error(
                ConnectionParams::from_config(&config),
                "Spate cannot be combined with TLS",
            );
        }
        #[cfg(all(feature = "kcp", feature = "tls"))]
        {
            let config = base()
                .with_kcp(crate::infrastructure::kcp::KcpConfig::default())
                .with_tls(crate::infrastructure::tls::tls_config::TlsClientConfig::default())
                .build();
            assert_config_error(
                ConnectionParams::from_config(&config),
                "Spate cannot be combined with KCP",
            );
        }
    }
}
