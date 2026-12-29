use super::*;
use tokio::time::{sleep, timeout};

#[tokio::test]
async fn invalid_handshake_conv_isolation_and_per_ip_permits_follow_session_owner() {
    let listener = KcpListener::bind("127.0.0.1:0", KcpConfig::default(), Mode::Plain)
        .await
        .unwrap();
    let addr = listener.socket.local_addr().unwrap();
    let queue = crate::application::server::lynn_server::ReactorEventSender::new();
    let limiter = Arc::new(ConnectionLimiter::new(0, 1));
    let (_owner, tasks) = TaskLifecycle::new();
    let task = tokio::spawn(listener.run(
        Some(2),
        Some(limiter),
        queue.clone(),
        #[cfg(feature = "kcp-tls")]
        Arc::new(crate::infrastructure::tcp::stream::StreamAcceptor::Plain),
        tasks,
        #[cfg(feature = "kcp-tls")]
        2,
    ));
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    socket.connect(addr).await.unwrap();
    socket.send(&[0; 23]).await.unwrap();
    let invalid = KcpPacketHeader::new(1, KcpCmd::Push, 0, 128, 0, 0, 0, 3);
    let mut packet = invalid.to_bytes().unwrap();
    packet.extend_from_slice(b"bad");
    socket.send(&packet).await.unwrap();
    for declared in [HELLO.len() - 1, HELLO.len() + 1] {
        let header = KcpPacketHeader::new(1, KcpCmd::Push, 0, 128, 0, 0, 0, declared as u32);
        let mut packet = header.to_bytes().unwrap();
        packet.extend_from_slice(HELLO);
        socket.send(&packet).await.unwrap();
    }
    for declared in [HELLO.len(), HELLO.len() + 1] {
        let header = KcpPacketHeader::new(1, KcpCmd::Push, 0, 128, 0, 0, 0, declared as u32);
        let mut packet = header.to_bytes().unwrap();
        packet.extend_from_slice(HELLO);
        packet.push(0);
        socket.send(&packet).await.unwrap();
    }
    sleep(Duration::from_millis(30)).await;
    assert!(queue.is_empty());

    let (first, ready) = KcpStream::start(
        socket.clone(),
        addr,
        42,
        KcpConfig::default(),
        Mode::Plain,
        None,
    )
    .unwrap();
    timeout(Duration::from_secs(3), ready)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(queue.len(), 1);

    let different_conv =
        KcpPacketHeader::new(43, KcpCmd::Push, 0, 128, 0, 0, 0, HELLO.len() as u32);
    let mut packet = different_conv.to_bytes().unwrap();
    packet.extend_from_slice(HELLO);
    socket.send(&packet).await.unwrap();
    let other = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    other.connect(addr).await.unwrap();
    other.send(&packet).await.unwrap();
    sleep(Duration::from_millis(100)).await;
    assert_eq!(
        queue.len(),
        1,
        "active conv and per-IP permit must not be replaced"
    );

    drop(first);
    drop(queue.steal().success().unwrap());
    let (replacement, ready) =
        KcpStream::start(socket, addr, 43, KcpConfig::default(), Mode::Plain, None).unwrap();
    timeout(Duration::from_secs(3), ready)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        queue.len(),
        1,
        "closed same-address session must release its permit"
    );
    drop(replacement);
    drop(queue.steal().success().unwrap());
    task.abort();
    let _ = task.await;
}

#[cfg(feature = "client")]
#[tokio::test]
async fn rolling_slab_dispatches_concurrent_sessions_ignores_invalid_packets_and_recovers_from_full_queue()
 {
    use crate::{
        lynn_client::{ConnectionState, LynnClient, LynnClientConfigBuilder},
        lynn_server::{LynnServer, LynnServerConfigBuilder},
        lynn_tcp_dependents::{HandlerResult, InputBufVO, InputBufVOTrait},
    };

    async fn echo(input: InputBufVO) -> HandlerResult {
        HandlerResult::new_with_send_to_one(
            1,
            input.get_all_bytes().into(),
            input.get_input_addr().unwrap(),
        )
        .unwrap()
    }

    // Use a tiny per-session queue to exercise try_reserve() full-queue drops alongside
    // concurrent sessions whose aggregate traffic wraps the 64 KiB rolling slab many times.
    let kcp_config = KcpConfig {
        packet_queue_size: 2,
        ..Default::default()
    };

    let server_cfg = LynnServerConfigBuilder::new()
        .with_addr("127.0.0.1:0")
        .unwrap()
        .with_kcp(kcp_config.clone())
        .build();
    let server = LynnServer::new_with_config(server_cfg)
        .await
        .add_router(1, echo);
    let ready = server.startup_handle();
    let server_task = tokio::spawn(async move { server.start().await });
    let addr = timeout(Duration::from_secs(3), ready.wait())
        .await
        .unwrap()
        .unwrap();

    // Interleave invalid/oversized/zero-conv UDP packets concurrently while sessions run.
    let noise_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    noise_socket.connect(addr).await.unwrap();
    let mtu = kcp_config.protocol.mtu as usize;
    let noise_task = tokio::spawn(async move {
        let oversized = vec![0xFFu8; mtu + 64];
        let mut zero_pkt = KcpPacketHeader::new(0, KcpCmd::Push, 0, 128, 0, 0, 0, 4)
            .to_bytes()
            .unwrap();
        zero_pkt.extend_from_slice(b"zero");
        for _ in 0..80 {
            let _ = noise_socket.send(&[1, 2, 3]).await;
            let _ = noise_socket.send(&oversized).await;
            let _ = noise_socket.send(&zero_pkt).await;
            tokio::task::yield_now().await;
        }
    });

    // Spawn 4 concurrent clients, each sending 8 x 4 KiB frames (> 128 KiB total across 64 KiB slab).
    let client_count = 4usize;
    let rounds = 8usize;
    let mut clients = Vec::with_capacity(client_count);
    for idx in 0..client_count {
        let client_kcp = kcp_config.clone();
        clients.push(tokio::spawn(async move {
            let cfg = LynnClientConfigBuilder::new()
                .with_server_addr(addr.to_string())
                .unwrap()
                .with_kcp(client_kcp)
                .build();
            let mut client = LynnClient::new_with_config(cfg).await.start().await;
            let mut state = client.subscribe_connection_state().unwrap();
            timeout(Duration::from_secs(5), async {
                while !matches!(*state.borrow(), ConnectionState::Connected { .. }) {
                    state.changed().await.unwrap();
                }
            })
            .await
            .unwrap();
            for round in 0..rounds {
                let payload = vec![(0x30 + idx * 16 + round) as u8; 4096];
                timeout(Duration::from_secs(10), async {
                    client
                        .send_data(
                            HandlerResult::new_with_send_to_server(1, payload.clone().into())
                                .unwrap(),
                        )
                        .await
                        .unwrap();
                    let resp = client.get_receive_data().await.unwrap();
                    assert_eq!(resp.get_all_bytes(), payload.as_slice());
                })
                .await
                .unwrap();
            }
        }));
    }

    noise_task.await.unwrap();
    for client in clients {
        client.await.unwrap();
    }

    server_task.abort();
    let _ = server_task.await;
}
