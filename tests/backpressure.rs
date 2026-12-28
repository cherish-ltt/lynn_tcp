#![cfg(feature = "server")]

use std::{net::SocketAddr, sync::Arc, time::Duration};

use lynn_tcp::{
    LynnError,
    lynn_metrics::METRICS,
    lynn_server::{BackpressurePolicy, LynnServer, LynnServerConfigBuilder},
    lynn_state::AppState,
    lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Semaphore,
    time::{sleep, timeout},
};

const MAX_PAYLOAD: usize = 10 * 1024 * 1024 - 5;
const MAX_FRAME: usize = 10 * 1024 * 1024 + 10;

fn leak<T>(value: T) -> &'static T {
    Box::leak(Box::new(value))
}

fn encode(method: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 15);
    frame.extend_from_slice(&9177u16.to_le_bytes());
    frame.extend_from_slice(&((payload.len() + 5) as u64).to_le_bytes());
    frame.push(1);
    frame.extend_from_slice(&method.to_le_bytes());
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&7719u16.to_le_bytes());
    frame
}

async fn read_payload<R: AsyncRead + Unpin>(socket: &mut R) -> Vec<u8> {
    timeout(Duration::from_secs(15), async {
        let mut head = [0; 10];
        socket.read_exact(&mut head).await.unwrap();
        let length = u64::from_le_bytes(head[2..].try_into().unwrap()) as usize;
        let mut body = vec![0; length];
        socket.read_exact(&mut body).await.unwrap();
        body[3..body.len() - 2].to_vec()
    })
    .await
    .expect("frame timeout")
}

async fn read_frame(socket: &mut TcpStream) -> Vec<u8> {
    read_payload(socket).await
}

async fn echo(input: InputBufVO) -> HandlerResult {
    HandlerResult::new_with_send(
        1,
        input.get_all_bytes().into(),
        vec![input.get_input_addr().unwrap()],
    )
    .unwrap()
}

async fn large(input: InputBufVO) -> HandlerResult {
    HandlerResult::new_with_send(
        1,
        vec![b'L'; MAX_PAYLOAD].into(),
        vec![input.get_input_addr().unwrap()],
    )
    .unwrap()
}

async fn blocked(input: InputBufVO, gate: AppState<Arc<Semaphore>>) -> HandlerResult {
    gate.acquire().await.unwrap().forget();
    echo(input).await
}

#[tokio::test]
async fn invalid_response_byte_limits_are_rejected_at_start() {
    for (base, hard, global) in [
        (leak(0usize), leak(2048usize), leak(MAX_FRAME)),
        (leak(1024usize), leak(512usize), leak(MAX_FRAME)),
        (leak(1024usize), leak(2048usize), leak(1024usize)),
        (leak(1024usize), leak(2048usize), leak(4096usize)),
    ] {
        let config = LynnServerConfigBuilder::new()
            .with_addr("127.0.0.1:0")
            .unwrap()
            .with_server_single_response_base_bytes(base)
            .with_server_single_response_max_bytes(hard)
            .with_server_global_response_bytes(global);
        let server = LynnServer::new_with_config(config.build())
            .await
            .add_router(1, echo);
        let result = timeout(Duration::from_secs(3), server.start())
            .await
            .unwrap();
        assert!(matches!(result, Err(LynnError::Config(_))), "{result:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wait_policy_serves_backpressured_burst_without_drops() {
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_system_channel_size(leak(2usize))
        .with_server_single_process_permit(leak(2usize))
        .with_backpressure_timeout_secs(leak(5u64))
        .with_server_single_response_base_bytes(leak(1024usize))
        .with_server_single_response_max_bytes(leak(2048usize))
        .with_server_global_response_bytes(leak(MAX_FRAME))
        .with_send_buffer_size(leak(1024usize))
        .with_server_check_heart_timeout_time(leak(60u64));
    let server = LynnServer::new_with_config(config.build()).await;
    let ready = server.startup_handle();
    let task = tokio::spawn(server.add_router(1, echo).start());
    let addr: SocketAddr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();
    let socket = TcpStream::connect(addr).await.unwrap();
    let (mut reader, mut writer) = socket.into_split();
    let payload = vec![b'p'; 512 * 1024];
    let frames = 8;
    let send_frames = {
        let payload = payload.clone();
        tokio::spawn(async move {
            for _ in 0..frames {
                writer.write_all(&encode(1, &payload)).await.unwrap();
            }
            writer.flush().await.unwrap();
        })
    };
    sleep(Duration::from_millis(200)).await;
    for _ in 0..frames {
        let body = read_payload(&mut reader).await;
        assert_eq!(body.len(), payload.len());
    }
    send_frames.await.unwrap();
    task.abort();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeat_cleanup_does_not_disconnect_while_waiting_for_permit() {
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_single_process_permit(leak(1usize))
        .with_server_check_heart_interval(leak(1u64))
        .with_server_check_heart_timeout_time(leak(2u64))
        .with_backpressure_timeout_secs(leak(5u64));
    let gate = Arc::new(Semaphore::new(0));
    let server = LynnServer::new_with_config(config.build())
        .await
        .with_state(gate.clone())
        .add_router(1, echo)
        .add_router(3, blocked);
    let ready = server.startup_handle();
    let task = tokio::spawn(server.start());
    let addr: SocketAddr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket.write_all(&encode(3, b"first")).await.unwrap();
    socket.write_all(&encode(1, b"second")).await.unwrap();
    sleep(Duration::from_millis(3500)).await;
    gate.add_permits(1);
    assert_eq!(read_frame(&mut socket).await, b"first");
    assert_eq!(read_frame(&mut socket).await, b"second");
    task.abort();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn global_budget_timeout_drops_response_without_disconnecting() {
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_system_channel_size(leak(64usize))
        .with_server_single_process_permit(leak(8usize))
        .with_backpressure_timeout_secs(leak(1u64))
        .with_server_single_response_base_bytes(leak(1024 * 1024usize))
        .with_server_single_response_max_bytes(leak(MAX_FRAME))
        .with_server_global_response_bytes(leak(MAX_FRAME))
        .with_send_buffer_size(leak(1024usize))
        .with_server_check_heart_timeout_time(leak(60u64));
    let server = LynnServer::new_with_config(config.build()).await;
    let ready = server.startup_handle();
    let task = tokio::spawn(server.add_router(1, large).add_router(2, echo).start());
    let addr: SocketAddr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();

    let mut large_client = TcpStream::connect(addr).await.unwrap();
    large_client.write_all(&encode(1, b"x")).await.unwrap();
    sleep(Duration::from_millis(300)).await;

    let mut other = TcpStream::connect(addr).await.unwrap();
    let before = METRICS.messages.backpressure_timeout_drop_total.get();
    other.write_all(&encode(2, b"y")).await.unwrap();
    sleep(Duration::from_millis(1500)).await;
    assert!(
        METRICS.messages.backpressure_timeout_drop_total.get() > before,
        "global budget timeout should drop the response"
    );
    let body = read_payload(&mut large_client).await;
    assert_eq!(body.len(), MAX_PAYLOAD);
    other.write_all(&encode(2, b"z")).await.unwrap();
    assert_eq!(read_frame(&mut other).await, b"z");
    task.abort();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drop_policy_keeps_legacy_drop_without_waiting() {
    static DROP: BackpressurePolicy = BackpressurePolicy::Drop;
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_single_process_permit(leak(0usize))
        .with_backpressure_policy(&DROP)
        .with_backpressure_timeout_secs(leak(30u64));
    let server = LynnServer::new_with_config(config.build()).await;
    let ready = server.startup_handle();
    let task = tokio::spawn(server.add_router(1, echo).start());
    let addr: SocketAddr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();
    let mut socket = TcpStream::connect(addr).await.unwrap();
    let before = METRICS.messages.dropped_total.get();
    socket.write_all(&encode(1, b"dropped")).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    assert!(METRICS.messages.dropped_total.get() > before);
    let mut byte = [0];
    assert!(
        timeout(Duration::from_millis(100), socket.read(&mut byte))
            .await
            .is_err()
    );
    task.abort();
    let _ = task.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn borrow_threshold_drop_unblocks_connection_waiter_end_to_end() {
    const MIB: usize = 1024 * 1024;
    // base = 1 MiB, hard = 4 MiB, global = 12 MiB (75% threshold = 9 MiB, >= MAX_FRAME).
    let config = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_server_system_channel_size(leak(64usize))
        .with_server_single_process_permit(leak(8usize))
        .with_backpressure_timeout_secs(leak(4u64))
        .with_server_single_response_base_bytes(leak(MIB))
        .with_server_single_response_max_bytes(leak(4 * MIB))
        .with_server_global_response_bytes(leak(12 * MIB))
        .with_send_buffer_size(leak(1024usize))
        .with_server_check_heart_timeout_time(leak(60u64));
    let server = LynnServer::new_with_config(config.build()).await;
    let ready = server.startup_handle();
    let task = tokio::spawn(server.add_router(1, echo).start());
    let addr: SocketAddr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();

    // Two slow readers B and C fill >= 8 MiB of global quota; A fills its 1 MiB base limit.
    let mut client_a = TcpStream::connect(addr).await.unwrap();
    let mut client_b = TcpStream::connect(addr).await.unwrap();
    let mut client_c = TcpStream::connect(addr).await.unwrap();

    let chunk_1m = vec![b'm'; MIB - 15];
    let small_128 = vec![b's'; 128];

    // B queues 4 MiB, C queues 4 MiB (global ~ 8 MiB < 9 MiB).
    for _ in 0..4 {
        client_b.write_all(&encode(1, &chunk_1m)).await.unwrap();
        client_c.write_all(&encode(1, &chunk_1m)).await.unwrap();
    }
    // A queues 1 MiB (global ~ 9 MiB >= 75%), then queues 128 B which blocks at base_limit.
    client_a.write_all(&encode(1, &chunk_1m)).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    client_a.write_all(&encode(1, &small_128)).await.unwrap();
    sleep(Duration::from_millis(150)).await;

    // Drain B so global drops well below 75% (A still hasn't read its 1 MiB frame yet).
    for _ in 0..4 {
        let body = read_payload(&mut client_b).await;
        assert_eq!(body.len(), chunk_1m.len());
    }

    // Now drain A: both the 1 MiB frame and the 128 B frame must arrive intact (no timeout drop).
    let first_a = read_payload(&mut client_a).await;
    assert_eq!(first_a.len(), chunk_1m.len());
    let second_a = read_payload(&mut client_a).await;
    assert_eq!(second_a, small_128);

    // Drain C cleanly.
    for _ in 0..4 {
        let body = read_payload(&mut client_c).await;
        assert_eq!(body.len(), chunk_1m.len());
    }

    task.abort();
    let _ = task.await;
}
