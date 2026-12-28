use std::{sync::Arc, time::Duration};

use kcp_ovo::{KcpCmd, core::kcp::Kcp, helper::KcpPacketHeader};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    sync::mpsc,
    time::{sleep, timeout},
};

use super::{HELLO, KcpConfig, Mode, stream::KcpStream};

async fn pair() -> (KcpStream, KcpStream) {
    pair_with_config(KcpConfig::default()).await
}

async fn pair_with_config(config: KcpConfig) -> (KcpStream, KcpStream) {
    let a = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let (tx, rx) = mpsc::channel(config.packet_queue_size);
    let source = a.local_addr().unwrap();
    let conv = 42;
    a.connect(b.local_addr().unwrap()).await.unwrap();
    let (left, ready) = KcpStream::start_bytes(
        a,
        b.local_addr().unwrap(),
        conv,
        config.clone(),
        Mode::Plain,
        None,
    )
    .unwrap();
    let (right, other) =
        KcpStream::start_bytes(b.clone(), source, conv, config, Mode::Plain, Some(rx)).unwrap();
    tokio::spawn(async move {
        let mut bytes = [0; 65536];
        loop {
            tokio::select! {
                _=tx.closed()=>break,
                packet=b.recv_from(&mut bytes)=> {
                    let (n,_)=packet.unwrap();
                    if tx.send(bytes[..n].to_vec().into()).await.is_err() {break;}
                }
            }
        }
    });
    timeout(Duration::from_secs(3), async {
        ready.await.unwrap().unwrap();
        other.await.unwrap().unwrap();
    })
    .await
    .unwrap();
    (left, right)
}

#[cfg(feature = "client")]
#[tokio::test]
async fn client_state_waits_for_kcp_handshake_and_ends_on_owner_drop() {
    use crate::lynn_client::{ConnectionState, LynnClient, LynnClientConfigBuilder};

    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let config = LynnClientConfigBuilder::new()
        .with_server_addr(socket.local_addr().unwrap())
        .unwrap()
        .with_kcp(KcpConfig::default())
        .build();
    let mut start =
        tokio::spawn(async move { LynnClient::new_with_config(config).await.start().await });
    let mut packet = [0; 65536];
    let (n, addr) = timeout(Duration::from_secs(2), socket.recv_from(&mut packet))
        .await
        .unwrap()
        .unwrap();
    let (header, _) = KcpPacketHeader::from_bytes(&mut &packet[..n]).unwrap();
    assert!(
        timeout(Duration::from_millis(50), &mut start)
            .await
            .is_err(),
        "sending HELLO alone must not complete client startup"
    );

    let (tx, rx) = mpsc::channel(KcpConfig::default().packet_queue_size);
    let (mut peer, ready) = KcpStream::start_bytes(
        socket.clone(),
        addr,
        header.conv,
        KcpConfig::default(),
        Mode::Plain,
        Some(rx),
    )
    .unwrap();
    tx.send(packet[..n].to_vec().into()).await.unwrap();
    let forwarder = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                received = socket.recv_from(&mut packet) => {
                    let (n, _) = received.unwrap();
                    if tx.send(packet[..n].to_vec().into()).await.is_err() { break; }
                }
            }
        }
    });
    timeout(Duration::from_secs(2), ready)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut client = timeout(Duration::from_secs(2), start)
        .await
        .unwrap()
        .unwrap();
    let mut state = client.subscribe_connection_state().unwrap();
    assert_eq!(
        *state.borrow_and_update(),
        ConnectionState::Connected { generation: 1 }
    );
    assert!(client.is_connected());
    timeout(Duration::from_secs(2), peer.read_exact(&mut [0; 15]))
        .await
        .unwrap()
        .unwrap();
    let sender = client.get_sender().await.unwrap();
    drop(client);
    assert!(
        timeout(Duration::from_secs(2), state.changed())
            .await
            .unwrap()
            .is_err()
    );
    timeout(Duration::from_secs(2), sender.closed())
        .await
        .unwrap();
    drop(peer);
    timeout(Duration::from_secs(2), forwarder)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn fast_data_and_ack_do_not_wait_for_the_periodic_tick() {
    let mut config = KcpConfig::default();
    config.protocol.interval = 5000;
    timeout(Duration::from_secs(1), async {
        let (mut client, mut server) = pair_with_config(config).await;
        client.write_all(b"fast").await.unwrap();
        let mut payload = [0; 4];
        server.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"fast");
        client.flush().await.unwrap();
        server.write_all(b"reply").await.unwrap();
        let mut response = [0; 5];
        client.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"reply");
        server.flush().await.unwrap();
    })
    .await
    .expect("nodelay must drive new data and ACKs without a timer tick");
}

#[tokio::test]
async fn normal_and_custom_windows_preserve_message_order() {
    for mut config in [KcpConfig::normal_mode(), KcpConfig::default()] {
        config.protocol.interval = 5;
        config.protocol.snd_wnd = 16;
        config.protocol.rcv_wnd = 16;
        let (mut client, mut server) = pair_with_config(config).await;
        let sender = tokio::spawn(async move {
            client.write_all(&vec![13; 100_000]).await.unwrap();
            client.shutdown().await.unwrap();
            client
        });
        let mut received = Vec::new();
        timeout(Duration::from_secs(5), server.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, vec![13; 100_000]);
        drop(sender.await.unwrap());
    }
}

#[tokio::test]
async fn flush_half_close_and_response_drain_preserve_both_directions() {
    let (mut client, mut server) = pair().await;
    let receiver = tokio::spawn(async move {
        let mut input = Vec::new();
        server.read_to_end(&mut input).await.unwrap();
        assert_eq!(input, vec![7; 100_000]);
        server.write_all(b"reply").await.unwrap();
        server.flush().await.unwrap();
        server.shutdown().await.unwrap();
    });
    client.write_all(&vec![7; 100_000]).await.unwrap();
    timeout(Duration::from_secs(5), client.shutdown())
        .await
        .unwrap()
        .unwrap();
    let mut reply = Vec::new();
    timeout(Duration::from_secs(5), client.read_to_end(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply, b"reply");
    receiver.await.unwrap();
}

#[tokio::test]
async fn nonreading_peer_bounds_writes_and_drop_cancels_blocked_transport() {
    let (mut client, server) = pair().await;
    let result = timeout(
        Duration::from_millis(250),
        client.write_all(&vec![3; 4 * 1024 * 1024]),
    )
    .await;
    assert!(result.is_err());
    drop(server);
    assert!(!matches!(
        timeout(Duration::from_secs(1), client.flush()).await,
        Ok(Ok(()))
    ));
    drop(client);
}

#[tokio::test]
async fn handshake_and_invalid_datagram_errors_terminate_worker() {
    let mut packets = vec![vec![0; 23]];
    for declared in [HELLO.len() - 1, HELLO.len() + 1] {
        let header = KcpPacketHeader::new(5, KcpCmd::Push, 0, 128, 0, 0, 0, declared as u32);
        let mut packet = header.to_bytes().unwrap();
        packet.extend_from_slice(HELLO);
        packets.push(packet);
    }
    // Coalesced datagram with mismatched conv in second segment must also be rejected.
    {
        let h1 = KcpPacketHeader::new(5, KcpCmd::Ack, 0, 128, 0, 0, 0, 0);
        let h2 = KcpPacketHeader::new(6, KcpCmd::Ack, 0, 128, 0, 1, 0, 0);
        let mut mixed = h1.to_bytes().unwrap();
        mixed.extend_from_slice(&h2.to_bytes().unwrap());
        packets.push(mixed);
    }
    for packet in packets {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (tx, rx) = mpsc::channel(8);
        let (mut stream, ready) = KcpStream::start_bytes(
            socket,
            peer.local_addr().unwrap(),
            5,
            KcpConfig::default(),
            Mode::Plain,
            Some(rx),
        )
        .unwrap();
        tx.send(packet.into()).await.unwrap();
        assert!(ready.await.is_err());
        assert!(stream.read(&mut [0]).await.is_err());
        assert!(stream.write(b"x").await.is_err());
    }
}

#[tokio::test]
async fn wrong_conversation_is_ignored_but_invalid_session_message_closes() {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let (tx, rx) = mpsc::channel(8);
    let (mut stream, ready) = KcpStream::start_bytes(
        socket,
        peer.local_addr().unwrap(),
        5,
        KcpConfig::default(),
        Mode::Plain,
        Some(rx),
    )
    .unwrap();
    let mut header = KcpPacketHeader::new(9, KcpCmd::Push, 0, 128, 0, 0, 0, HELLO.len() as u32);
    let mut packet = header.to_bytes().unwrap();
    packet.extend_from_slice(HELLO);
    tx.send(packet.into()).await.unwrap();
    header.conv = 5;
    let mut packet = header.to_bytes().unwrap();
    packet.extend_from_slice(HELLO);
    tx.send(packet.into()).await.unwrap();
    ready.await.unwrap().unwrap();
    header.sn = 1;
    header.len = 1;
    let mut packet = header.to_bytes().unwrap();
    packet.push(99);
    tx.send(packet.into()).await.unwrap();
    assert!(
        timeout(Duration::from_secs(2), stream.read(&mut [0]))
            .await
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn idle_timeout_and_cancelled_connect_release_socket() {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let local = socket.local_addr().unwrap();
    let peer = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(peer.local_addr().unwrap()).await.unwrap();
    let (stream, ready) = KcpStream::start_bytes(
        socket,
        peer.local_addr().unwrap(),
        7,
        KcpConfig {
            idle_timeout_secs: 1,
            ..KcpConfig::default()
        },
        Mode::Plain,
        None,
    )
    .unwrap();
    assert!(
        timeout(Duration::from_secs(2), ready)
            .await
            .unwrap()
            .is_err()
    );
    drop(stream);
    timeout(Duration::from_secs(1), async {
        loop {
            if UdpSocket::bind(local).await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn adapter_chunks_fit_upstream_message_and_receive_window_limits() {
    let mut kcp = Kcp::new(1, kcp_ovo::KcpConfig::default()).unwrap();
    assert!(
        kcp.send(&vec![0; KcpConfig::default().chunk_size + 1])
            .is_ok()
    );
    assert!(kcp.waitsnd() < kcp.rcv_wnd as usize);
    assert!(
        KcpConfig {
            idle_timeout_secs: 0,
            ..KcpConfig::default()
        }
        .validate()
        .is_err()
    );
}

#[tokio::test]
async fn malformed_framework_frame_is_delivered_unchanged_for_shared_parser_rejection() {
    let (mut client, mut server) = pair().await;
    client.write_all(&[0, 0]).await.unwrap();
    let mut bytes = [0; 2];
    server.read_exact(&mut bytes).await.unwrap();
    let mut parser = crate::infrastructure::protocol::big_buf_reader::BigBufReader::new(9177, 7719);
    parser.extend_from_slice(&bytes).unwrap();
    assert!(parser.next_frame().is_err());
}

#[tokio::test]
async fn connection_flush_hands_bytes_to_transport_without_waiting_for_ack() {
    use crate::infrastructure::tcp::stream::{FlushToTransport, LynnStream};
    use std::{
        pin::Pin,
        task::{Context, Poll, Waker},
    };
    use tokio::io::AsyncWrite;

    let (mut client, _server) = pair().await;
    client.write_all(b"data").await.unwrap();
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    assert!(matches!(
        Pin::new(&mut client).poll_flush_buffered(&mut cx),
        Poll::Ready(Ok(()))
    ));
    assert!(matches!(
        Pin::new(&mut client).poll_flush(&mut cx),
        Poll::Pending
    ));
    let mut stream = LynnStream::Kcp(client);
    assert!(matches!(
        Pin::new(&mut stream).poll_flush(&mut cx),
        Poll::Ready(Ok(()))
    ));
}

#[tokio::test]
async fn client_rejects_oversized_mtu_plus_one_udp_datagram() {
    let config = KcpConfig::default();
    let mtu = config.protocol.mtu as usize;
    let client_sock = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let peer_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let client_addr = client_sock.local_addr().unwrap();
    let peer_addr = peer_sock.local_addr().unwrap();
    client_sock.connect(peer_addr).await.unwrap();

    let (_stream, ready) =
        KcpStream::start_bytes(client_sock, peer_addr, 77, config, Mode::Plain, None).unwrap();

    // Wait for the client's initial HELLO packet so the driver loop is active.
    let mut hello = [0u8; 2048];
    let _ = timeout(Duration::from_secs(2), peer_sock.recv_from(&mut hello))
        .await
        .unwrap()
        .unwrap();

    // Build a valid-header KCP datagram whose total length is mtu + 1.
    // If the client's recv buffer were shrunk to `mtu`, UDP recv would silently
    // truncate it to `mtu` bytes and bypass the `data.len() > mtu` guard.
    let payload_len = (mtu - super::KCP_HEADER_OVERHEAD) as u32;
    let header = KcpPacketHeader {
        conv: 77,
        cmd: KcpCmd::Push,
        frg: 0,
        wnd: 128,
        ts: 1,
        sn: 0,
        una: 0,
        len: payload_len,
    };
    let mut oversized = Vec::with_capacity(mtu + 1);
    oversized.extend_from_slice(&header.to_bytes().unwrap());
    oversized.resize(mtu + 1, 0xAB);
    peer_sock.send_to(&oversized, client_addr).await.unwrap();

    let result = timeout(Duration::from_secs(2), ready).await.unwrap();
    assert!(
        matches!(result, Ok(Err(_)) | Err(_)),
        "client driver must reject mtu + 1 UDP datagram without silent truncation"
    );
}

#[tokio::test]
async fn prefix_reused_large_payload_round_trips_bidirectionally() {
    let config = KcpConfig::default();
    let payload_len = config.chunk_size * 3 + 513;
    let client_payload: Vec<u8> = (0..payload_len).map(|i| (i % 251) as u8).collect();
    let server_payload: Vec<u8> = (0..payload_len)
        .map(|i| ((i * 7 + 3) % 251) as u8)
        .collect();

    timeout(Duration::from_secs(5), async {
        let (mut client, mut server) = pair_with_config(config).await;
        let expected_c = client_payload.clone();
        let expected_s = server_payload.clone();

        let writer = tokio::spawn(async move {
            client.write_all(&client_payload).await.unwrap();
            client.flush().await.unwrap();
            let mut got = vec![0u8; expected_s.len()];
            client.read_exact(&mut got).await.unwrap();
            assert_eq!(got, expected_s);
        });

        let mut got = vec![0u8; expected_c.len()];
        server.read_exact(&mut got).await.unwrap();
        assert_eq!(got, expected_c);
        server.write_all(&server_payload).await.unwrap();
        server.flush().await.unwrap();

        writer.await.unwrap();
    })
    .await
    .expect("large KCP payload round-trip should complete");
}
