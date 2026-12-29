#![cfg(feature = "spate-tls")]

use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use spate_udp::{
    EndpointConfig, FecMode, Frame, Packet, PacketHeader, ProtocolError,
    connection::ReliabilityState,
    protocol::{MAX_DATAGRAM_SIZE, PACKET_HEADER_LEN},
    stream::StreamRecvBuffer,
};

// The final application, not the transport dependency, owns allocator selection.
#[global_allocator]
static ALLOCATOR: std::alloc::System = std::alloc::System;

#[test]
fn spate_dependency_defaults_and_validation_are_locked() {
    let config = EndpointConfig::default();
    assert_eq!(config.max_chunk_size, 1337);
    assert_eq!(config.rto, Duration::from_millis(70));
    assert_eq!(config.ack_delay, Duration::from_millis(5));
    assert_eq!(config.ack_batch_threshold, 8);
    assert_eq!(config.initial_cwnd_bytes, 128 * 1024);
    assert_eq!(config.min_cwnd_bytes, 16 * 1024);
    assert_eq!(config.max_inflight_bytes, None);
    assert_eq!(config.fast_loss_threshold, Some(3));
    assert_eq!(config.max_connections, 1024);
    assert_eq!(config.max_concurrent_streams, 256);
    assert_eq!(config.global_buffer_bytes, 256 * 1024 * 1024);
    assert_eq!(config.send_budget_ratio, 50);
    assert_eq!(config.single_conn_budget_ratio, 60);
    assert_eq!(config.max_conn_recv_bytes, None);
    assert_eq!(config.max_send_buffer_bytes, None);
    assert_eq!(config.max_accept_backlog, 1024);
    assert_eq!(config.idle_timeout, Some(Duration::from_secs(30)));
    assert_eq!(config.keep_alive_interval, None);
    assert_eq!(config.fec_mode, FecMode::Off);
    assert!(!config.log_migrations);
    assert!(config.outbound_filter.is_none());
    assert!(config.server_tls.is_none());
    assert!(config.client_tls.is_none());
    assert_eq!(
        config.alpn_protocols,
        vec![b"spate".to_vec(), b"h3".to_vec()]
    );
    assert_eq!(config.server_name, "localhost");
    assert_eq!(config.handshake_timeout, Duration::from_secs(10));
    config.validate().unwrap();

    let invalid_cases = [
        (
            EndpointConfig {
                max_chunk_size: 0,
                ..EndpointConfig::default()
            },
            "max_chunk_size must be in 1..=9181",
        ),
        (
            EndpointConfig {
                initial_cwnd_bytes: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                min_cwnd_bytes: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_inflight_bytes: Some(0),
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                rto: Duration::ZERO,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                ack_batch_threshold: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_connections: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_concurrent_streams: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                global_buffer_bytes: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                send_budget_ratio: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                send_budget_ratio: 100,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                single_conn_budget_ratio: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                single_conn_budget_ratio: 101,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_conn_recv_bytes: Some(0),
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_send_buffer_bytes: Some(0),
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_accept_backlog: 0,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                idle_timeout: Some(Duration::ZERO),
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                handshake_timeout: Duration::ZERO,
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                fec_mode: FecMode::Adaptive {
                    loss_threshold_pct: 0,
                    group_size: 8,
                },
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                fec_mode: FecMode::Adaptive {
                    loss_threshold_pct: 10,
                    group_size: 1,
                },
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                fec_mode: FecMode::TailOnly {
                    loss_threshold_pct: 51,
                },
                ..EndpointConfig::default()
            },
            "invalid endpoint configuration limit",
        ),
        (
            EndpointConfig {
                max_conn_recv_bytes: Some(64 * 1024 - 1),
                ..EndpointConfig::default()
            },
            "per-connection send/receive cap must be at least 64 KiB",
        ),
        (
            EndpointConfig {
                max_send_buffer_bytes: Some(64 * 1024 - 1),
                ..EndpointConfig::default()
            },
            "per-connection send/receive cap must be at least 64 KiB",
        ),
        (
            EndpointConfig {
                global_buffer_bytes: 1024 * 1024,
                ..EndpointConfig::default()
            },
            "global_buffer_bytes split must cover max_connections * 64 KiB per side",
        ),
    ];
    for (config, expected) in invalid_cases {
        let error = config.validate().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn keep_alive_interval_must_be_positive_and_shorter_than_any_idle_timeout() {
    let timeout = Duration::from_secs(30);
    let tick = Duration::from_nanos(1);
    let config = |idle_timeout, interval| EndpointConfig {
        idle_timeout,
        keep_alive_interval: Some(interval),
        ..EndpointConfig::default()
    };

    config(Some(timeout), timeout - tick).validate().unwrap();
    config(None, timeout + tick).validate().unwrap();
    for (idle_timeout, interval) in [
        (Some(timeout), Duration::ZERO),
        (Some(timeout), timeout),
        (Some(timeout), timeout + tick),
        (None, Duration::ZERO),
    ] {
        let error = config(idle_timeout, interval).validate().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(
            error.to_string(),
            "keep_alive_interval must be positive and less than idle_timeout when set"
        );
    }
}

#[test]
fn spate_packet_encoding_keeps_frame_layout_and_rejects_malformed_input() {
    assert_eq!(PACKET_HEADER_LEN, 16);
    assert_eq!(MAX_DATAGRAM_SIZE, 9216);
    let packet = Packet {
        header: PacketHeader { cid: 7, pn: 3 },
        frames: vec![Frame::Stream {
            stream_id: 1,
            offset: 0,
            data: Bytes::from_static(b"abc"),
        }],
    };
    let mut encoded = BytesMut::new();
    packet.encode(&mut encoded).unwrap();
    assert_eq!(packet.encoded_len(), encoded.len());
    assert_eq!(Packet::decode(&encoded).unwrap(), packet);
    assert_eq!(
        Packet::decode(&[0; 15]).unwrap_err(),
        ProtocolError::TruncatedHeader
    );
    let mut unknown = encoded.clone();
    unknown[16] = 0x7f;
    assert_eq!(
        Packet::decode(&unknown).unwrap_err(),
        ProtocolError::UnknownFrameType(0x7f)
    );
    let truncated = Packet {
        header: PacketHeader { cid: 1, pn: 1 },
        frames: vec![Frame::Stream {
            stream_id: 1,
            offset: 0,
            data: Bytes::from_static(b"x"),
        }],
    };
    let mut bytes = BytesMut::new();
    truncated.encode(&mut bytes).unwrap();
    bytes.truncate(bytes.len() - 1);
    assert_eq!(
        Packet::decode(&bytes).unwrap_err(),
        ProtocolError::TruncatedFrame
    );
}

#[test]
fn reliability_state_tracks_inflight_acks_cwnd_and_fast_loss() {
    let mut state = ReliabilityState::new(128 * 1024, 16 * 1024, 2 * 1024 * 1024, Some(3));
    assert_eq!(state.cwnd_bytes(), 128 * 1024);
    assert_eq!(state.alloc_pn(), 1);
    assert_eq!(state.alloc_pn(), 2);
    assert_eq!(state.alloc_pn(), 3);
    assert_eq!(state.alloc_pn(), 4);
    let now = Instant::now();
    for pn in 1..=4 {
        state.on_packet_sent(
            pn,
            now,
            vec![Frame::Stream {
                stream_id: 1,
                offset: (pn - 1) * 4,
                data: Bytes::from_static(b"data"),
            }],
        );
    }
    assert_eq!(state.inflight_len(), 4);
    assert!(state.can_send());
    assert!(state.on_ack_eliciting_received(3));
    assert_eq!(state.pending_ack_count(), 1);
    assert!(state.has_pending_acks());
    let ack = state.take_ack_frame(128).unwrap();
    assert!(matches!(
        ack,
        Frame::Ack {
            largest_acked: 3,
            first_range: 0,
            ref ranges,
            bitmap: None,
            truncated: false,
            ..
        } if ranges.is_empty()
    ));
    assert!(ack.ack_contains(3));
    assert!(!ack.ack_contains(2));
    assert!(!state.has_pending_acks());
    assert!(state.take_ack_frame(128).is_none());

    let later = now + Duration::from_millis(10);
    let retransmits = state.on_ack_received(7, 4, &[4], later);
    assert_eq!(retransmits.len(), 1, "fast loss threshold retransmits pn 1");
    assert_eq!(retransmits[0].header.cid, 7);
    assert_eq!(retransmits[0].header.pn, 5);
    assert_eq!(state.inflight_len(), 3);
    assert_eq!(state.srtt(), Some(Duration::from_millis(10)));
    let rto = state.effective_rto(Duration::from_millis(300));
    assert!(rto >= Duration::from_millis(10) && rto <= Duration::from_millis(300));
}

#[test]
fn stream_reassembly_buffer_orders_deduplicates_and_accepts_out_of_order_data() {
    let mut buffer = StreamRecvBuffer::new();
    assert_eq!(buffer.next_offset(), 0);
    assert_eq!(buffer.insert(4, Bytes::from_static(b"efgh")), 0);
    assert_eq!(buffer.ooo_bytes(), 4);
    assert_eq!(buffer.insert(4, Bytes::from_static(b"efgh")), 0);
    assert_eq!(buffer.ooo_bytes(), 4);
    assert_eq!(buffer.insert(0, Bytes::from_static(b"abcd")), 8);
    assert_eq!(buffer.next_offset(), 8);
    assert_eq!(buffer.pop_ready().unwrap(), Bytes::from_static(b"abcd"));
    assert_eq!(buffer.pop_ready().unwrap(), Bytes::from_static(b"efgh"));
    assert!(buffer.pop_ready().is_none());
    assert_eq!(buffer.insert(0, Bytes::from_static(b"old")), 0);
    assert_eq!(buffer.insert(8, Bytes::new()), 0);
    assert!(buffer.is_eof());

    let mut large = StreamRecvBuffer::new();
    assert_eq!(large.insert(4, Bytes::from_static(b"12345")), 0);
    assert_eq!(large.ooo_bytes(), 5);
    assert_eq!(large.insert(0, Bytes::from_static(b"abcd")), 9);
    assert_eq!(large.next_offset(), 9);
    assert_eq!(large.ooo_bytes(), 0);
}
