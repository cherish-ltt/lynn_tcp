use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use kcp_ovo::{KcpError, core::kcp::Kcp};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::UdpSocket,
    sync::{mpsc, oneshot, watch},
    time::{Instant, interval},
};

use super::{KCP_HEADER_OVERHEAD, KcpConfig, Mode, validate_datagram};

const KCP_PENDING_SHRINK_THRESHOLD: usize = 64 * 1024;

fn recycle_kcp_pending(pending: &mut Vec<u8>) {
    pending.clear();
    if pending.capacity() > KCP_PENDING_SHRINK_THRESHOLD {
        *pending = Vec::new();
    }
}

/// Transfers a KCP message payload (dropping the 1-byte session framing tag) into `pending`
/// without allocating or copying a second buffer.
fn take_kcp_payload(mut message: Vec<u8>, pending: &mut Vec<u8>, offset: &mut usize) {
    *pending = if message.len() > 1 {
        *offset = 1;
        message
    } else {
        message.clear();
        *offset = 0;
        Vec::new()
    };
}

async fn recv_incoming(incoming: &mut Option<mpsc::Receiver<Bytes>>) -> io::Result<Bytes> {
    match incoming {
        Some(incoming) => incoming
            .recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "KCP listener stopped")),
        None => std::future::pending().await,
    }
}

pub(crate) struct Driver {
    kcp: Kcp,
    socket: Arc<UdpSocket>,
    incoming: Option<mpsc::Receiver<Bytes>>,
    idle: Duration,
    mode: Mode,
    mtu: usize,
    chunk_size: usize,
    max_fragments: usize,
}

impl Driver {
    #[allow(
        clippy::too_many_arguments,
        reason = "transport construction requires peer, mode and bounded ingress"
    )]
    pub(crate) fn new(
        socket: Arc<UdpSocket>,
        peer: SocketAddr,
        conv: u32,
        config: KcpConfig,
        mode: Mode,
        incoming: Option<mpsc::Receiver<Bytes>>,
    ) -> io::Result<Self> {
        config.validate().map_err(io::Error::other)?;
        let mtu = config.protocol.mtu as usize;
        let chunk_size = config.chunk_size;
        let max_fragments = (chunk_size + 1).div_ceil(mtu - KCP_HEADER_OVERHEAD);
        let mut kcp = Kcp::new(conv, config.protocol).map_err(io::Error::other)?;
        let output = socket.clone();
        let connected = incoming.is_none();
        kcp.set_output(move |packet| {
            let socket = output.clone();
            async move {
                Ok(if connected {
                    socket.send(&packet).await?
                } else {
                    socket.send_to(&packet, peer).await?
                })
            }
        });
        Ok(Self {
            kcp,
            mode,
            socket,
            incoming,
            idle: Duration::from_secs(config.idle_timeout_secs),
            mtu,
            chunk_size,
            max_fragments,
        })
    }

    fn handle_datagram(&mut self, packet: &[u8], start: Instant) -> io::Result<bool> {
        let Some((header, _, _)) = validate_datagram(packet, self.mtu, Some(self.max_fragments))
        else {
            return Err(io::Error::other(
                "invalid KCP datagram length or fragmentation",
            ));
        };
        if header.conv != self.kcp.conv {
            return Ok(false);
        }
        self.kcp.current = start.elapsed().as_millis() as u64;
        self.kcp.input(packet).map_err(io::Error::other)?;
        Ok(true)
    }

    pub(crate) async fn run(
        &mut self,
        io: &mut DuplexStream,
        acknowledged: watch::Sender<(u64, bool)>,
        ready: oneshot::Sender<io::Result<()>>,
    ) -> io::Result<()> {
        let client = self.incoming.is_none();
        let (mut read, mut write) = tokio::io::split(io);
        let mut ready = Some(ready);
        let mut established = false;
        let mut consumed = 0u64;
        let mut last_ack = (0u64, false);
        let mut pending = Vec::new();
        let mut offset = 0;
        let mut local_eof = false;
        let mut remote_eof = false;
        let mut output_ready = client;
        let start = Instant::now();
        let mut last_packet = start;
        let mut tick = interval(Duration::from_millis(self.kcp.interval));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut input = if client {
            vec![0; self.mtu + 1]
        } else {
            Vec::new()
        };
        let mut data = vec![0; self.chunk_size + 1];
        data[0] = 1;
        if client {
            self.kcp.send(self.mode.hello()).map_err(io::Error::other)?;
        }
        loop {
            if offset == pending.len() {
                recycle_kcp_pending(&mut pending);
                offset = 0;
                match self.kcp.recv() {
                    Ok(message) if !established => {
                        if message != self.mode.hello() {
                            return Err(io::Error::other("invalid KCP handshake"));
                        }
                        if !client {
                            self.kcp.send(self.mode.hello()).map_err(io::Error::other)?;
                            output_ready = true;
                        }
                        established = true;
                        if let Some(ready) = ready.take() {
                            let _ = ready.send(Ok(()));
                        }
                    },
                    Ok(message) => match message.as_slice() {
                        [1, ..] if !remote_eof => {
                            take_kcp_payload(message, &mut pending, &mut offset);
                        },
                        [2] if !remote_eof => {
                            remote_eof = true;
                            write.shutdown().await?;
                        },
                        _ => return Err(io::Error::other("invalid KCP session message")),
                    },
                    Err(
                        KcpError::QueueEmpty
                        | KcpError::IncompleteData(
                            kcp_ovo::error::IncompleteDataType::PayloadWaitForFrg,
                        ),
                    ) => {},
                    Err(error) => return Err(io::Error::other(error)),
                }
            }
            if output_ready && self.kcp.nodelay {
                let now = start.elapsed().as_millis() as u64;
                // Upstream update gates flush on ts_flush even after send/input.
                self.kcp.ts_flush = now;
                self.kcp.update(now).await.map_err(io::Error::other)?;
            }
            output_ready = false;
            let progress = (consumed, local_eof);
            if self.kcp.waitsnd() == 0 && progress != last_ack {
                last_ack = progress;
                acknowledged.send_replace(progress);
            }
            tokio::select! {
                _ = tick.tick() => {
                    if last_packet.elapsed() >= self.idle { return Err(io::Error::new(io::ErrorKind::TimedOut,"KCP peer idle timeout")); }
                    self.kcp.update(start.elapsed().as_millis() as u64).await.map_err(io::Error::other)?;
                    if self.kcp.state != 0 { return Err(io::Error::other("KCP retransmission limit reached")); }
                },
                packet = recv_incoming(&mut self.incoming), if !client => {
                    let packet = packet?;
                    if self.handle_datagram(&packet, start)? {
                        output_ready = true;
                        last_packet = Instant::now();
                    }
                },
                received = self.socket.recv(&mut input), if client => {
                    let n = received?;
                    if self.handle_datagram(&input[..n], start)? {
                        output_ready = true;
                        last_packet = Instant::now();
                    }
                },
                n = read.read(&mut data[1..]), if established && !local_eof && self.kcp.waitsnd() < usize::from(self.kcp.snd_wnd) => {
                    let n = n?;
                    if n == 0 { self.kcp.send(&[2]).map_err(io::Error::other)?; local_eof = true; }
                    else {
                        self.kcp.send(&data[..n + 1]).map_err(io::Error::other)?;
                        consumed += n as u64;
                    }
                    output_ready = true;
                },
                n = write.write(&pending[offset..]), if offset < pending.len() => {
                    let n = n?;
                    if n == 0 { return Err(io::Error::new(io::ErrorKind::WriteZero, "KCP receive consumer stopped")); }
                    offset += n;
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrink_kcp_pending_keeps_small_capacity_and_releases_oversized_buffer() {
        let mut small = Vec::with_capacity(KCP_PENDING_SHRINK_THRESHOLD);
        small.extend_from_slice(&[1u8; 256]);
        recycle_kcp_pending(&mut small);
        assert!(small.is_empty());
        assert_eq!(small.capacity(), KCP_PENDING_SHRINK_THRESHOLD);

        let mut large = Vec::with_capacity(KCP_PENDING_SHRINK_THRESHOLD + 1);
        large.extend_from_slice(&[2u8; 1024]);
        recycle_kcp_pending(&mut large);
        assert!(large.is_empty());
        assert_eq!(large.capacity(), 0);
    }

    #[test]
    fn take_kcp_payload_reuses_buffer_without_copy_and_handles_empty_payload() {
        let message = vec![1u8, 0xaa, 0xbb, 0xcc];
        let ptr = message.as_ptr();
        let mut pending = Vec::new();
        let mut offset = 0;

        take_kcp_payload(message, &mut pending, &mut offset);
        assert_eq!(pending.as_ptr(), ptr);
        assert_eq!(offset, 1);
        assert_eq!(&pending[offset..], &[0xaa, 0xbb, 0xcc]);

        let empty_msg = vec![1u8];
        take_kcp_payload(empty_msg, &mut pending, &mut offset);
        assert!(pending.is_empty());
        assert_eq!(offset, 0);
        assert_eq!(pending.capacity(), 0);
    }
}
