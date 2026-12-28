//! Echo server-client full interaction example
//!
//! This example demonstrates a complete request-response cycle between a TCP client and server:
//! - Server binds dynamically on `127.0.0.1:0` and signals readiness via `startup_handle()`
//! - Registers an echo handler (route 1) using zero-copy `payload_slice()` + `reply()`
//! - Client connects via `try_start()`, sends via `sender()`, and receives the echoed response
//!
//! # Run
//!
//! ```bash
//! cargo run --example echo_server_client
//! ```
//!
//! # Behavior
//!
//! - Server starts and listens on an ephemeral local port
//! - Client connects and sends "Hello Lynn!" with method_id=1
//! - Server handler echoes back the message prefixed with "Echo: " to the sender
//! - Client receives and prints the response

use std::time::Duration;

use lynn_tcp::{lynn_client::LynnClient, lynn_server::*, lynn_tcp_dependents::*};
use tracing_subscriber::fmt;

/// Echo handler that receives a message and replies directly to the sender with "Echo: " prefix.
///
/// This handler demonstrates zero-copy payload borrowing (`payload_slice()`) and
/// single-target replying (`InputBufVO::reply()`).
pub async fn echo_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    let client_addr = input_buf_vo
        .get_input_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    // Borrow the payload slice without allocating a copy
    let payload_str = String::from_utf8_lossy(input_buf_vo.payload_slice());
    println!(
        "📨 [echo_handler] Received from [{}]: {:?}",
        client_addr, payload_str
    );

    // Construct the echo response and reply directly to the caller
    let response = format!("Echo: {}", payload_str);
    println!("📤 [echo_handler] Replying to [{}]", client_addr);

    match input_buf_vo.reply(1, response.into()) {
        Ok(result) => result,
        Err(error) => input_buf_vo
            .reply(1, error.to_string().into())
            .expect("short protocol error response"),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logging
    fmt::init();

    println!("🚀 Starting Lynn TCP echo server-client example...");
    println!();

    // Step 1: Build and start the server on an ephemeral port using startup_handle()
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")?
        .try_build()?;
    let server = LynnServer::new_with_config(config)
        .await
        .add_router(1, echo_handler);
    let ready = server.startup_handle();
    let server_handle = tokio::spawn(async move {
        let _ = server.start().await;
    });
    let bound_addr = ready.wait().await?;

    // Step 2: Connect the client with explicit error propagation via try_start()
    let mut client = LynnClient::new_with_addr(bound_addr)
        .await
        .try_start()
        .await?;

    // Step 3: Send a message through the synchronous sender() handle
    let message = "Hello Lynn!";
    println!(
        "📤 [client] Sending to server: method_id=1, payload={:?}",
        message
    );
    let sender = client.sender().expect("connected client exposes sender()");
    sender
        .send(HandlerResult::new_with_send_to_server(1, message.into())?)
        .await?;

    // Step 4: Wait for and receive the server's response
    println!("⏳ [client] Waiting for server response...");
    if let Some(mut response) = client.get_receive_data().await {
        let method_id = response.get_method_id();
        let payload_str = String::from_utf8_lossy(response.payload_slice());
        println!(
            "📥 [client] Got response: method_id={:?}, payload={:?}",
            method_id, payload_str
        );

        // Verify the response has the expected "Echo: " prefix
        if payload_str.starts_with("Echo: ") {
            println!("✅ [client] Successfully received echoed response!");
        } else {
            println!("⚠️  [client] Response doesn't have expected 'Echo:' prefix");
        }
    } else {
        println!("❌ [client] No response received from server");
    }

    // Give a moment for logs to flush, then clean up
    drop(client);
    server_handle.abort();
    let _ = server_handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    println!();
    println!("🏁 Echo server-client example completed successfully!");

    Ok(())
}
