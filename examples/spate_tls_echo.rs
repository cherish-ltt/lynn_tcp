//! Spate UDP + TLS 1.3 echo example (requires the `spate-tls` feature).
//!
//! Generates a throwaway CA and server certificate (development only — use
//! real certificates issued by your CA in production).
//!
//! Run: cargo run --example spate_tls_echo --features spate-tls

use std::time::Duration;

use lynn_tcp::{
    lynn_client::{LynnClient, LynnClientConfigBuilder},
    lynn_server::{LynnServer, LynnServerConfigBuilder},
    lynn_spate::SpateConfig,
    lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
    lynn_tls::{TlsClientConfigBuilder, TlsServerConfig},
};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose,
};

async fn echo(input: InputBufVO) -> HandlerResult {
    HandlerResult::new_with_send(
        1,
        input.get_all_bytes().into(),
        vec![input.get_input_addr().unwrap()],
    )
    .expect("received payload fits the frame limit")
}

fn write_temp_file(name: &str, contents: &str) -> String {
    let path = std::env::temp_dir().join(format!(
        "lynn_spate_tls_example_{}_{}",
        std::process::id(),
        name
    ));
    std::fs::write(&path, contents).expect("write temp pem file");
    path.to_string_lossy().to_string()
}

fn write_certificates() -> Result<(String, String, String), Box<dyn std::error::Error>> {
    let mut ca = CertificateParams::new(vec![])?;
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(DnType::CommonName, "lynn spate-tls example ca");
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca.self_signed(&ca_key)?;
    let issuer = Issuer::new(ca, ca_key);

    let mut server =
        CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into(), "::1".into()])?;
    server.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server_key = KeyPair::generate()?;
    let server_cert = server.signed_by(&server_key, &issuer)?;
    Ok((
        write_temp_file("ca.pem", &ca_cert.pem()),
        write_temp_file("server.pem", &server_cert.pem()),
        write_temp_file("server.key", &server_key.serialize_pem()),
    ))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (ca_path, cert_path, key_path) = write_certificates()?;
    let addr = "127.0.0.1:9177";
    // Multi-stream TLS 1.3 over Spate (`Mode::TlsMux`, `/3`): method 1 uses default
    // stream 1, method 2 routes to encrypted stream 2 (up to 16 distinct streams).
    // Omit `with_stream_route` to keep single-stream `/2` compatibility.
    let mut spate = SpateConfig::default().with_stream_route(2, 2);
    spate.endpoint.max_concurrent_streams = 2;
    let config = LynnServerConfigBuilder::new()
        .with_addr(addr)?
        .with_spate(spate.clone())
        .with_tls(TlsServerConfig::new(cert_path.as_str(), key_path.as_str()))
        .build();
    let server = tokio::spawn(
        LynnServer::new_with_config(config)
            .await
            .add_router(1, echo)
            .add_router(2, echo)
            .start(),
    );
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(addr)?
        .with_spate(spate)
        .with_tls(
            TlsClientConfigBuilder::new()
                .with_ca_cert_path(ca_path.as_str())
                .build(),
        )
        .build();
    let mut client = LynnClient::new_with_config(config).await.start().await;
    let result = async {
        if !client.is_connected() {
            return Err("Spate+TLS connection failed".into());
        }
        for (method, payload) in [
            (1u16, "hello Spate TLS"),
            (2u16, "hello Spate TLS stream 2"),
        ] {
            client
                .send_data(HandlerResult::new_with_send_to_server(
                    method,
                    payload.into(),
                )?)
                .await?;
            let response = tokio::time::timeout(Duration::from_secs(5), client.get_receive_data())
                .await?
                .ok_or("Spate+TLS disconnected")?;
            assert_eq!(response.get_all_bytes().as_ref(), payload.as_bytes());
            println!("Spate+TLS echo (method {method}): {payload}");
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    drop(client);
    server.abort();
    let _ = server.await;
    let _ = std::fs::remove_file(&ca_path);
    let _ = std::fs::remove_file(&cert_path);
    let _ = std::fs::remove_file(&key_path);
    result
}
