//! Custom protocol full example (Server + Client)
//!
//! This example demonstrates a complete client-server interaction using custom
//! message header and tail marks:
//!
//! - Custom header mark: 0x1234
//! - Custom tail mark:   0x4321
//! - Ephemeral bind address (`127.0.0.1:0`) via `startup_handle()`
//!
//! Both the server and client use the same custom marks, which is required for
//! successful communication.
//!
//! This pairs with the `custom_protocol.rs` example which only shows the server side.
//! This example provides the complete client-side counterpart.
//!
//! # Run
//!
//! ```bash
//! cargo run --example custom_protocol_full
//! ```
//!
//! # Behavior
//!
//! - Server listens on an ephemeral port with header=0x1234 and tail=0x4321
//! - Client connects using the same custom marks via `try_start()`
//! - Client sends a message with method_id=1
//! - Server handler parses and prints constructor_id, method_id, and payload
//! - Server responds with an acknowledgment using `InputBufVO::reply()`

use std::time::Duration;

use lynn_tcp::{lynn_client::*, lynn_server::*, lynn_tcp_dependents::*};
use tracing_subscriber::fmt;

/// Custom protocol handler that parses incoming messages using InputBufVOTrait methods.
///
/// This demonstrates how to use `InputBufVOTrait`, `payload_slice()`, and `reply()`
/// when communicating over a custom protocol with non-default header/tail marks.
pub async fn custom_protocol_handler(mut input_buf_vo: InputBufVO) -> HandlerResult {
    let client_addr = input_buf_vo
        .get_input_addr()
        .expect("expected client address");

    // Parse message fields using InputBufVOTrait / zero-copy payload_slice()
    let constructor_id = input_buf_vo.get_constructor_id();
    let method_id = input_buf_vo.get_method_id();
    let payload = input_buf_vo.payload_slice();
    let payload_len = payload.len();
    let remaining = input_buf_vo.get_remaining_data_len();

    println!(
        "📥 [custom_protocol_handler] Received message from [{}]",
        client_addr
    );
    println!("   Constructor ID:  {:?}", constructor_id);
    println!("   Method ID:       {:?}", method_id);
    println!("   Payload length:  {} bytes", payload_len);
    println!("   Remaining data:  {} bytes", remaining);

    if payload_len > 0 {
        let payload_str = String::from_utf8_lossy(payload);
        println!("   Payload content: {:?}", payload_str);
    }

    // Send an acknowledgment response back to the client using instance marks
    let response = format!(
        "ack: received {} bytes via custom protocol (0x1234/0x4321)",
        payload_len
    );
    println!("📤 [custom_protocol_handler] Responding: {}", response);

    input_buf_vo
        .reply(1, response.into())
        .expect("ack contains only fixed text and a byte count")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logging
    fmt::init();

    // Custom message marks (owned values move directly into tokio::spawn without Box::leak)
    let header_mark: u16 = 0x1234;
    let tail_mark: u16 = 0x4321;

    println!("🚀 Starting custom protocol full example (server + client)...");
    println!("   Header mark:  0x{:04X}", header_mark);
    println!("   Tail mark:    0x{:04X}", tail_mark);
    println!();

    // Step 1: Start the server with custom protocol configuration
    let server_config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")?
        .with_message_header_mark(header_mark)
        .with_message_tail_mark(tail_mark)
        .try_build()?;

    let server = LynnServer::new_with_config(server_config)
        .await
        .add_router(1, custom_protocol_handler);
    let ready = server.startup_handle();
    let server_handle = tokio::spawn(async move {
        let _ = server.start().await;
    });
    let bound_addr = ready.wait().await?;

    // Step 2: Create and start the client with matching custom protocol
    let client_config = LynnClientConfigBuilder::new()
        .with_server_addr(bound_addr)?
        .with_message_header_mark(header_mark)
        .with_message_tail_mark(tail_mark)
        .try_build()?;

    let mut client = LynnClient::new_with_config(client_config)
        .await
        .try_start()
        .await?;

    // Step 3: Send a message using the custom protocol
    let payload = "custom_protocol_payload";
    println!(
        "📤 [client] Sending via custom protocol: method_id=1, payload={:?}",
        payload
    );
    client
        .send_data(HandlerResult::new_with_send_to_server(1, payload.into())?)
        .await?;

    // Step 4: Receive and parse the server's response
    println!("⏳ [client] Waiting for server response (with 3s timeout)...");
    let mut response = tokio::time::timeout(Duration::from_secs(3), client.get_receive_data())
        .await?
        .expect("server must reply with matching custom marks");
    let method_id = response.get_method_id();
    let payload_str = String::from_utf8_lossy(response.payload_slice());
    println!(
        "📥 [client] Received response: method_id={:?}, payload={:?}",
        method_id, payload_str
    );
    assert!(payload_str.starts_with("ack: received "));
    println!("✅ Custom protocol communication successful!");

    drop(client);
    server_handle.abort();
    let _ = server_handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    println!();
    println!("🏁 Custom protocol full example completed successfully!");

    Ok(())
}
