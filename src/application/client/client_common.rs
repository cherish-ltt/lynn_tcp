use std::time::Duration;

use bytes::BytesMut;
use tokio::{
    io::AsyncWriteExt,
    sync::mpsc::{self, Sender},
    time::Instant,
};
use tracing::{error, warn};

use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::input_buf_vo::InputBufVO;
use crate::infrastructure::protocol::big_buf_reader::BigBufReader;
use crate::infrastructure::tcp::stream::LynnStream;

/// Runs the read and write pumps for one connection.
///
/// Both pumps belong to the supervisor future. Ending either pump or
/// cancelling the supervisor drops both halves, including blocked I/O.
#[inline(always)]
pub(super) async fn run_connection_pumps(
    stream: LynnStream,
    message_header_mark: u16,
    message_tail_mark: u16,
    max_receive_bytes_size: usize,
    heartbeat_interval: Duration,
    send_initial_heartbeat: bool,
    tx_read: Sender<InputBufVO>,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
) {
    #[allow(
        irrefutable_let_patterns,
        reason = "additional LynnStream variants are enabled by optional transport features"
    )]
    if let LynnStream::Plain(tcp) = stream {
        let (read_half, write_half) = tcp.into_split();
        tokio::select! {
            () = write_pump(write_half, message_header_mark, message_tail_mark, heartbeat_interval, send_initial_heartbeat, rx_write) => {},
            () = read_pump(read_half, message_header_mark, message_tail_mark, max_receive_bytes_size, tx_read) => {},
        }
        return;
    }
    #[cfg(feature = "spate")]
    let stream = match stream {
        LynnStream::Spate(spate_stream) => match spate_stream.into_split_single() {
            Ok((read_half, write_half)) => {
                tokio::select! {
                    () = write_pump(write_half, message_header_mark, message_tail_mark, heartbeat_interval, send_initial_heartbeat, rx_write) => {},
                    () = read_pump(read_half, message_header_mark, message_tail_mark, max_receive_bytes_size, tx_read) => {},
                }
                return;
            },
            Err(mux_stream) => LynnStream::Spate(mux_stream),
        },
        other => other,
    };
    let (read_half, write_half) = tokio::io::split(stream);
    tokio::select! {
        () = write_pump(write_half, message_header_mark, message_tail_mark, heartbeat_interval, send_initial_heartbeat, rx_write) => {},
        () = read_pump(read_half, message_header_mark, message_tail_mark, max_receive_bytes_size, tx_read) => {},
    }
}

/// Reads frames from the connection and forwards them to the user channel.
async fn read_pump<R: tokio::io::AsyncRead + Unpin>(
    mut read_half: R,
    message_header_mark: u16,
    message_tail_mark: u16,
    max_receive_bytes_size: usize,
    tx_read: Sender<InputBufVO>,
) {
    let mut big_buf = BigBufReader::with_max_receive_bytes_size(
        message_header_mark,
        message_tail_mark,
        max_receive_bytes_size,
    );
    'read_loop: loop {
        match big_buf.read_from(&mut read_half).await {
            Ok(0) => {
                break;
            },
            Ok(_) => loop {
                let payload = match big_buf.next_frame() {
                    Ok(Some(payload)) => payload,
                    Ok(None) => break,
                    Err(error) => {
                        warn!("Invalid server frame: {error}");
                        break 'read_loop;
                    },
                };
                let input_buf_vo = InputBufVO::new_without_socket_addr(payload);
                if tx_read.send(input_buf_vo).await.is_err() {
                    // Receiver dropped: stop feeding the connection.
                    break 'read_loop;
                }
            },
            Err(e) => {
                // A persistent read error (e.g. a torn-down TLS session
                // errors on every poll) must terminate the loop, otherwise
                // this task spins forever.
                error!("read from server failed : {}", e);
                break;
            },
        }
    }
}

const MAX_CLIENT_BATCH_BYTES: usize = 64 * 1024;
const MAX_IDLE_CLIENT_SCRATCH_CAPACITY: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BatchOutcome {
    wrote: bool,
    closed: bool,
}

/// Writes queued frames until the channel closes or a transport error occurs.
///
/// Coalesces immediately available queued frames into a single `write_all`
/// syscall (up to 64 KiB) without ever waiting for extra frames, so single-frame
/// ping-pong latency is untouched while pipelined throughput avoids per-frame
/// `sendto` syscalls. Checks each queued frame's exact encoded length before
/// appending so an oversized frame is deferred and written alone in the next
/// batch rather than overshooting `MAX_CLIENT_BATCH_BYTES`.
async fn write_client_batch<W: tokio::io::AsyncWrite + Unpin>(
    write_half: &mut W,
    mut first: HandlerResult,
    message_header_mark: u16,
    message_tail_mark: u16,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
    deferred: &mut Option<HandlerResult>,
    scratch: &mut BytesMut,
) -> std::io::Result<BatchOutcome> {
    scratch.clear();
    if !first.is_with_mark() {
        first.set_marks(message_header_mark, message_tail_mark);
    }
    if !first.encode_into(scratch) {
        warn!("nothing to send");
        return Ok(BatchOutcome {
            wrote: false,
            closed: false,
        });
    }
    let mut closed = false;
    while scratch.len() < MAX_CLIENT_BATCH_BYTES {
        match rx_write.try_recv() {
            Ok(mut next) => {
                let Some(next_len) = next.encoded_len() else {
                    warn!("nothing to send");
                    continue;
                };
                if scratch.len().saturating_add(next_len) > MAX_CLIENT_BATCH_BYTES {
                    *deferred = Some(next);
                    break;
                }
                if !next.is_with_mark() {
                    next.set_marks(message_header_mark, message_tail_mark);
                }
                let _ = next.encode_into(scratch);
            },
            Err(mpsc::error::TryRecvError::Empty) => break,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                closed = true;
                break;
            },
        }
    }
    write_half.write_all(scratch).await?;
    write_half.flush().await?;
    if scratch.capacity() > MAX_IDLE_CLIENT_SCRATCH_CAPACITY
        && deferred.is_none()
        && rx_write.is_empty()
    {
        *scratch = BytesMut::new();
    }
    Ok(BatchOutcome {
        wrote: true,
        closed,
    })
}

async fn write_pump<W: tokio::io::AsyncWrite + Unpin>(
    mut write_half: W,
    message_header_mark: u16,
    message_tail_mark: u16,
    heartbeat_interval: Duration,
    send_initial_heartbeat: bool,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
) {
    let mut scratch = BytesMut::new();
    let mut deferred: Option<HandlerResult> = None;
    // On the initial connection (generation 1), emit one immediate keepalive
    // frame (coalescing any already-queued business frames into the same
    // syscall) to match the legacy `interval()` first tick. Subsequent
    // heartbeats—and reconnected generations—defer lazily whenever traffic is
    // flowing so active streams never inject redundant heartbeats or touch the
    // Tokio timer wheel on the write hot path.
    if send_initial_heartbeat {
        let initial = match write_client_batch(
            &mut write_half,
            HandlerResult::new_with_send_heart_to_server(),
            message_header_mark,
            message_tail_mark,
            rx_write,
            &mut deferred,
            &mut scratch,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                error!("write/flush to server failed - e: {:?}", e);
                return;
            },
        };
        if initial.closed && deferred.is_none() {
            let _ = write_half.shutdown().await;
            return;
        }
    }

    let mut next_heartbeat_at = Instant::now() + heartbeat_interval;
    let heartbeat = tokio::time::sleep_until(next_heartbeat_at);
    tokio::pin!(heartbeat);

    loop {
        let first = if let Some(pending) = deferred.take() {
            pending
        } else {
            tokio::select! {
                biased;
                maybe_frame = rx_write.recv() => match maybe_frame {
                    Some(frame) => frame,
                    None => break,
                },
                () = &mut heartbeat => {
                    let now = Instant::now();
                    if now < next_heartbeat_at {
                        heartbeat.as_mut().reset(next_heartbeat_at);
                        continue;
                    }
                    next_heartbeat_at = now + heartbeat_interval;
                    heartbeat.as_mut().reset(next_heartbeat_at);
                    HandlerResult::new_with_send_heart_to_server()
                },
            }
        };

        match write_client_batch(
            &mut write_half,
            first,
            message_header_mark,
            message_tail_mark,
            rx_write,
            &mut deferred,
            &mut scratch,
        )
        .await
        {
            Ok(outcome) => {
                if outcome.wrote {
                    next_heartbeat_at = Instant::now() + heartbeat_interval;
                }
                if outcome.closed && deferred.is_none() {
                    break;
                }
            },
            Err(e) => {
                // Connection is gone: stop writing, otherwise a persistent
                // transport error would spin this task.
                error!("write/flush to server failed - e: {:?}", e);
                return;
            },
        }
    }
    // All user-side senders dropped: client is gone.
    let _ = write_half.shutdown().await;
}

#[cfg(test)]
#[path = "client_write_tests.rs"]
mod tests;
