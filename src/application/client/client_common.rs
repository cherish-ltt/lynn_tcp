use std::{io, time::Duration};

use bytes::BytesMut;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::mpsc::{self, Sender},
    time::Instant,
};
use tracing::{error, warn};

use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::input_buf_vo::InputBufVO;
use crate::infrastructure::protocol::big_buf_reader::BigBufReader;
use crate::infrastructure::tcp::stream::LynnStream;

const MAX_CLIENT_BATCH_BYTES: usize = 64 * 1024;
/// Maximum consecutive transient `ENOBUFS` retries without forward write progress.
///
/// Exponential backoff (1, 2, 4, 8, 16ms capped at 16ms) over 16 attempts gives a
/// bounded ~207ms retry budget per stall before failing the connection explicitly.
const MAX_ENOBUFS_RETRIES: u32 = 16;
const ENOBUFS_INITIAL_BACKOFF_MS: u64 = 1;
const ENOBUFS_MAX_BACKOFF_MS: u64 = 16;
/// Stack-allocated probe threshold: only keep a small reusable scratch when the
/// channel stays busy; when the pump actually goes idle (about to block on
/// `rx_write.recv()`), `scratch` is always reclaimed to 0 B.
const MAX_IDLE_CLIENT_SCRATCH_CAPACITY: usize = 0;

/// Returns `true` when `err` indicates transient kernel socket send-buffer
/// exhaustion (`ENOBUFS`: errno 55 on Apple/BSD, errno 105 on Linux/Android).
#[inline]
pub(super) fn is_transient_enobufs(err: &io::Error) -> bool {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        err.raw_os_error() == Some(55)
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        err.raw_os_error() == Some(105)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "linux",
        target_os = "android",
    )))]
    {
        let _ = err;
        false
    }
}

#[inline]
fn enobufs_backoff(attempt: u32) -> Duration {
    let millis = (ENOBUFS_INITIAL_BACKOFF_MS << attempt.min(4)).min(ENOBUFS_MAX_BACKOFF_MS);
    Duration::from_millis(millis)
}

#[cold]
#[inline(never)]
async fn enobufs_backoff_sleep(delay: Duration) {
    tokio::time::sleep(delay).await;
}

/// Writes `buf` completely starting strictly from the unwritten offset, retrying
/// only transient `ENOBUFS` errors with bounded exponential backoff.
///
/// Any forward progress (`Ok(n)` with `n > 0`) advances `offset` and resets the
/// retry counter so previously written bytes are never resent. Non-`ENOBUFS`
/// errors and `Ok(0)` (`WriteZero`) fail immediately without retrying.
async fn write_all_resilient<W: AsyncWrite + Unpin>(
    write_half: &mut W,
    buf: &[u8],
) -> io::Result<()> {
    let mut offset = 0;
    let mut retries = 0u32;
    while offset < buf.len() {
        match write_half.write(&buf[offset..]).await {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            },
            Ok(n) => {
                offset += n;
                retries = 0;
            },
            Err(err) if is_transient_enobufs(&err) && retries < MAX_ENOBUFS_RETRIES => {
                let delay = enobufs_backoff(retries);
                retries += 1;
                // Keep the cold `Sleep` (~160 B) out of the resident `write_pump`
                // state machine; dropping/cancelling the pump cancels this sleep immediately.
                Box::pin(enobufs_backoff_sleep(delay)).await;
            },
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

async fn run_pumps_pair<R, W>(
    read_half: R,
    write_half: W,
    message_header_mark: u16,
    message_tail_mark: u16,
    max_receive_bytes_size: usize,
    heartbeat_interval: Duration,
    send_initial_heartbeat: bool,
    tx_read: Sender<InputBufVO>,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    tokio::select! {
        () = write_pump(
            write_half,
            message_header_mark,
            message_tail_mark,
            heartbeat_interval,
            send_initial_heartbeat,
            rx_write,
        ) => {},
        () = read_pump(
            read_half,
            message_header_mark,
            message_tail_mark,
            max_receive_bytes_size,
            tx_read,
        ) => {},
    }
}

#[cold]
#[inline(never)]
async fn write_pump_shutdown<W: AsyncWrite + Unpin>(mut write_half: W) {
    let _ = write_half.shutdown().await;
}

/// Runs the read and write pumps for one connection.
///
/// Both pumps belong to the supervisor future. Ending either pump or
/// cancelling the supervisor drops both halves, including blocked I/O.
/// Non-plain transport branches are boxed so optional features never bloat the
/// resident future size of plain TCP connections.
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
        run_pumps_pair(
            read_half,
            write_half,
            message_header_mark,
            message_tail_mark,
            max_receive_bytes_size,
            heartbeat_interval,
            send_initial_heartbeat,
            tx_read,
            rx_write,
        )
        .await;
    } else {
        #[cfg(any(feature = "tls", feature = "kcp", feature = "spate"))]
        {
            Box::pin(run_non_plain_pumps(
                stream,
                message_header_mark,
                message_tail_mark,
                max_receive_bytes_size,
                heartbeat_interval,
                send_initial_heartbeat,
                tx_read,
                rx_write,
            ))
            .await;
        }
    }
}

#[cfg(any(feature = "tls", feature = "kcp", feature = "spate"))]
#[cold]
#[inline(never)]
async fn run_non_plain_pumps(
    stream: LynnStream,
    message_header_mark: u16,
    message_tail_mark: u16,
    max_receive_bytes_size: usize,
    heartbeat_interval: Duration,
    send_initial_heartbeat: bool,
    tx_read: Sender<InputBufVO>,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
) {
    #[cfg(feature = "spate")]
    let stream = match stream {
        LynnStream::Spate(spate_stream) => match spate_stream.into_split_single() {
            Ok((read_half, write_half)) => {
                run_pumps_pair(
                    read_half,
                    write_half,
                    message_header_mark,
                    message_tail_mark,
                    max_receive_bytes_size,
                    heartbeat_interval,
                    send_initial_heartbeat,
                    tx_read,
                    rx_write,
                )
                .await;
                return;
            },
            Err(mux_stream) => LynnStream::Spate(mux_stream),
        },
        other => other,
    };
    let (read_half, write_half) = tokio::io::split(stream);
    run_pumps_pair(
        read_half,
        write_half,
        message_header_mark,
        message_tail_mark,
        max_receive_bytes_size,
        heartbeat_interval,
        send_initial_heartbeat,
        tx_read,
        rx_write,
    )
    .await;
}

/// Reads frames from the connection and forwards them to the user channel.
async fn read_pump<R: AsyncRead + Unpin>(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BatchOutcome {
    wrote: bool,
    closed: bool,
}

/// Encodes `first` plus any immediately queued frames up to `MAX_CLIENT_BATCH_BYTES`
/// into `scratch`. Returns `None` when `first` carries no payload; otherwise returns
/// `Some(channel_closed)`.
fn encode_client_batch(
    mut first: HandlerResult,
    message_header_mark: u16,
    message_tail_mark: u16,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
    deferred: &mut Option<HandlerResult>,
    scratch: &mut BytesMut,
) -> Option<bool> {
    scratch.clear();
    if !first.is_with_mark() {
        first.set_marks(message_header_mark, message_tail_mark);
    }
    if !first.encode_into(scratch) {
        warn!("nothing to send");
        return None;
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
    Some(closed)
}

#[inline]
fn reclaim_idle_scratch(
    scratch: &mut BytesMut,
    deferred: &Option<HandlerResult>,
    rx_write: &mpsc::Receiver<HandlerResult>,
) {
    if scratch.capacity() > MAX_IDLE_CLIENT_SCRATCH_CAPACITY
        && deferred.is_none()
        && rx_write.is_empty()
    {
        *scratch = BytesMut::new();
    }
}

/// Writes queued frames until the channel closes or a transport error occurs.
///
/// Coalesces immediately available queued frames into a single resilient write
/// (up to 64 KiB) without waiting for extra frames, so single-frame ping-pong
/// latency is untouched while pipelined throughput avoids per-frame syscalls.
/// Oversized queued frames are deferred to the next batch, and `scratch` is
/// reclaimed to 0 B once the write queue drains idle.
#[cfg(test)]
async fn write_client_batch<W: AsyncWrite + Unpin>(
    write_half: &mut W,
    first: HandlerResult,
    message_header_mark: u16,
    message_tail_mark: u16,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
    deferred: &mut Option<HandlerResult>,
    scratch: &mut BytesMut,
) -> io::Result<BatchOutcome> {
    let Some(closed) = encode_client_batch(
        first,
        message_header_mark,
        message_tail_mark,
        rx_write,
        deferred,
        scratch,
    ) else {
        return Ok(BatchOutcome {
            wrote: false,
            closed: false,
        });
    };
    write_all_resilient(write_half, scratch).await?;
    write_half.flush().await?;
    reclaim_idle_scratch(scratch, deferred, rx_write);
    Ok(BatchOutcome {
        wrote: true,
        closed,
    })
}

async fn write_pump<W: AsyncWrite + Unpin>(
    mut write_half: W,
    message_header_mark: u16,
    message_tail_mark: u16,
    heartbeat_interval: Duration,
    send_initial_heartbeat: bool,
    rx_write: &mut mpsc::Receiver<HandlerResult>,
) {
    let mut scratch = BytesMut::new();
    // On the initial connection (generation 1), seed one immediate keepalive
    // frame (coalescing any already-queued business frames into the same
    // syscall) to match the legacy `interval()` first tick. Subsequent
    // heartbeats—and reconnected generations—defer lazily whenever traffic is
    // flowing so active streams never inject redundant heartbeats or touch the
    // Tokio timer wheel on the write hot path.
    let mut deferred: Option<HandlerResult> =
        send_initial_heartbeat.then(HandlerResult::new_with_send_heart_to_server);

    let mut next_heartbeat_at = Instant::now() + heartbeat_interval;
    let heartbeat = tokio::time::sleep_until(next_heartbeat_at);
    tokio::pin!(heartbeat);

    loop {
        let first = if let Some(pending) = deferred.take() {
            pending
        } else {
            reclaim_idle_scratch(&mut scratch, &deferred, rx_write);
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

        let Some(closed) = encode_client_batch(
            first,
            message_header_mark,
            message_tail_mark,
            rx_write,
            &mut deferred,
            &mut scratch,
        ) else {
            continue;
        };

        let write_res = match write_all_resilient(&mut write_half, &scratch).await {
            Ok(()) => write_half.flush().await,
            Err(err) => Err(err),
        };
        reclaim_idle_scratch(&mut scratch, &deferred, rx_write);

        match write_res {
            Ok(()) => {
                next_heartbeat_at = Instant::now() + heartbeat_interval;
                if closed && deferred.is_none() {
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
    Box::pin(write_pump_shutdown(write_half)).await;
}

#[cfg(test)]
#[path = "client_write_tests.rs"]
mod tests;
