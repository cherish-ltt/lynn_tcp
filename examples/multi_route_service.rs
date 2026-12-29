//! Multi-route service and routing validation example
//!
//! This example demonstrates:
//! - Registering multiple route handlers on the same server
//! - Each route (method_id) being handled by its corresponding handler
//! - Server behavior when an unknown method_id is received (logs warning)
//! - How clients can use timeout to detect missing responses for unknown routes
//!
//! # Run
//!
//! ```bash
//! cargo run --example multi_route_service
//! ```
//!
//! # Behavior
//!
//! - Server registers 3 routes:
//!   - Route 1 (login_handler): Parses login payload, responds with "login success"
//!   - Route 2 (user_info_handler): Parses user info request, responds with user data
//!   - Route 3 (logout_handler): Parses logout payload, responds with "logout success"
//! - Client sends 3 test messages:
//!   1. method_id=1, payload="login:alice"  → handled by login_handler
//!   2. method_id=2, payload="get_user_info" → handled by user_info_handler
//!   3. method_id=99, payload="unknown"      → Server logs "router_map_async no method match,99"
//!      → Client uses timeout to handle missing response

use std::time::Duration;

use lynn_tcp::{lynn_client::LynnClient, lynn_server::*, lynn_tcp_dependents::*};
use tracing_subscriber::fmt;

/// Login handler — processes login requests.
///
/// This handler demonstrates borrowing the payload slice and replying via `InputBufVO::reply()`.
pub async fn login_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    let client_addr = input_buf_vo
        .get_input_addr()
        .expect("expected client address");

    let payload_str = String::from_utf8_lossy(input_buf_vo.payload_slice());

    println!(
        "🔐 [login_handler] Login request from [{}]: {:?}",
        client_addr, payload_str
    );

    // Parse the login info (expected format: "login:<username>")
    let username = if let Some(name) = payload_str.strip_prefix("login:") {
        name.trim()
    } else {
        "unknown"
    };

    let response = format!("login success: welcome {}", username);
    println!("🔐 [login_handler] Responding: {}", response);

    match input_buf_vo.reply(1, response.into()) {
        Ok(result) => result,
        Err(error) => input_buf_vo
            .reply(1, error.to_string().into())
            .expect("short protocol error response"),
    }
}

/// User info handler — processes user information requests.
///
/// This handler demonstrates returning different data based on the request payload.
pub async fn user_info_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    let client_addr = input_buf_vo
        .get_input_addr()
        .expect("expected client address");

    let payload_str = String::from_utf8_lossy(input_buf_vo.payload_slice());

    println!(
        "👤 [user_info_handler] User info request from [{}]: {:?}",
        client_addr, payload_str
    );

    // Return mock user info data
    let response = format!(
        "{{ \"username\": \"alice\", \"role\": \"admin\", \"request\": \"{}\" }}",
        payload_str
    );
    println!("👤 [user_info_handler] Responding: {}", response);

    match input_buf_vo.reply(2, response.into()) {
        Ok(result) => result,
        Err(error) => input_buf_vo
            .reply(2, error.to_string().into())
            .expect("short protocol error response"),
    }
}

/// Logout handler — processes logout requests.
pub async fn logout_handler(input_buf_vo: InputBufVO) -> HandlerResult {
    let client_addr = input_buf_vo
        .get_input_addr()
        .expect("expected client address");

    let payload_str = String::from_utf8_lossy(input_buf_vo.payload_slice());

    println!(
        "🚪 [logout_handler] Logout request from [{}]: {:?}",
        client_addr, payload_str
    );

    let response = "logout success";
    println!("🚪 [logout_handler] Responding: {}", response);

    input_buf_vo
        .reply(3, response.into())
        .expect("payload fits the protocol limit")
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize logging
    fmt::init();

    println!("🚀 Starting multi-route service example...");
    println!();

    // Step 1: Start the server on an ephemeral port using startup_handle()
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")?
        .try_build()?;
    let server = LynnServer::new_with_config(config)
        .await
        .add_router(1, login_handler)
        .add_router(2, user_info_handler)
        .add_router(3, logout_handler);
    let ready = server.startup_handle();
    let server_handle = tokio::spawn(async move {
        let _ = server.start().await;
    });
    let bound_addr = ready.wait().await?;

    // Step 2: Create and start the client with explicit error handling
    let mut client = LynnClient::new_with_addr(bound_addr)
        .await
        .try_start()
        .await?;

    // Test 1: Send login request (route 1)
    println!("--- Test 1: Login (route 1) ---");
    client
        .send_data(HandlerResult::new_with_send_to_server(
            1,
            "login:alice".into(),
        )?)
        .await?;

    if let Some(response) = client.get_receive_data().await {
        let payload_str = String::from_utf8_lossy(response.payload_slice());
        println!("✅ Received response: {:?}", payload_str);
    } else {
        println!("❌ No response for login request");
    }
    println!();

    // Test 2: Send user info request (route 2)
    println!("--- Test 2: User Info (route 2) ---");
    client
        .send_data(HandlerResult::new_with_send_to_server(
            2,
            "get_user_info".into(),
        )?)
        .await?;

    if let Some(response) = client.get_receive_data().await {
        let payload_str = String::from_utf8_lossy(response.payload_slice());
        println!("✅ Received response: {:?}", payload_str);
    } else {
        println!("❌ No response for user info request");
    }
    println!();

    // Test 3: Send unknown route request (route 99)
    // This route is not registered on the server.
    // Server will log: "router_map_async no method match,99"
    // Client will NOT receive a response because the server doesn't generate one.
    println!("--- Test 3: Unknown route (method_id=99) ---");
    println!("(Server should log a warning about unknown method_id=99)");
    client
        .send_data(HandlerResult::new_with_send_to_server(
            99,
            "unknown_route".into(),
        )?)
        .await?;

    // Use timeout to detect that no response will come for unknown routes
    match tokio::time::timeout(Duration::from_secs(2), client.get_receive_data()).await {
        Ok(Some(response)) => {
            let payload_str = String::from_utf8_lossy(response.payload_slice());
            // Unexpected — unknown routes might get a response in some implementations
            println!("⚠️  Unexpectedly received response: {:?}", payload_str);
        },
        Ok(None) => {
            // Channel closed — this shouldn't normally happen
            println!("⚠️  Client channel closed (unexpected for unknown route behavior)");
        },
        Err(_) => {
            // Timeout! This is the expected behavior:
            // unknown routes produce no response, so get_receive_data() never returns.
            println!("✅ [expected] Timeout — no response for unknown route 99 (as expected)");
        },
    }
    println!();

    // Clean up and exit
    drop(client);
    server_handle.abort();
    let _ = server_handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    println!("🏁 Multi-route service example completed successfully!");

    Ok(())
}
