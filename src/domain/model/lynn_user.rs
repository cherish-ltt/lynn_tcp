use std::{
    net::SocketAddr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use dashmap::DashMap;

use bytes::{Bytes, BytesMut};
use tokio::{
    io::AsyncWriteExt,
    sync::{
        mpsc::{Receiver, Sender, channel, error::TryRecvError},
        watch,
    },
    task::JoinHandle,
};
use tracing::error;

use crate::application::server::server_tasks::ServerTasks;
use crate::infrastructure::metrics::metrics::METRICS;
use crate::infrastructure::tcp::io_timeout::with_io_timeout;
use crate::{
    const_config::DEFAULT_SYSTEM_CHANNEL_SIZE, infrastructure::tcp::stream::BoxedWriteHalf,
};

pub(crate) type LastActive = Arc<AtomicU64>;

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[inline(always)]
pub(crate) fn now_millis() -> u64 {
    let origin = EPOCH.get_or_init(Instant::now);
    (origin.elapsed().as_millis() as u64).saturating_add(1)
}

#[inline(always)]
pub(crate) fn new_last_active() -> LastActive {
    Arc::new(AtomicU64::new(now_millis()))
}

pub(crate) enum LynnUserSignal {
    SendResponse(Bytes),
    Shutdown,
}

const MAX_BATCH_BYTES: usize = 64 * 1024;

async fn write_slice(
    write_half: &mut BoxedWriteHalf,
    bytes: &[u8],
    count: u64,
    write_timeout_secs: u64,
    writer_tasks: &ServerTasks,
) -> std::io::Result<()> {
    let write = async {
        write_half.write_all(bytes).await?;
        write_half.flush().await
    };
    if let Err(e) = with_io_timeout(write_timeout_secs, write).await {
        METRICS.messages.dropped_total.inc_by(count as f64);
        error!("Failed to write to socket: {}", e);
        writer_tasks.record_failure();
        return Err(e);
    }
    METRICS.messages.sent_total.inc_by(count as f64);
    Ok(())
}

fn collect_extra_batch(rx: &mut Receiver<LynnUserSignal>, batch: &mut BytesMut) -> u64 {
    let mut extra = 0u64;
    batch.clear();
    while batch.len() < MAX_BATCH_BYTES {
        match rx.try_recv() {
            Ok(LynnUserSignal::SendResponse(next)) => {
                batch.extend_from_slice(&next);
                extra += 1;
            },
            Ok(LynnUserSignal::Shutdown) => {
                rx.close();
                break;
            },
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
        }
    }
    extra
}

async fn write_coalesced(
    write_half: &mut BoxedWriteHalf,
    first: &[u8],
    rx: &mut Receiver<LynnUserSignal>,
    batch: &mut BytesMut,
    writer_tasks: &ServerTasks,
) -> std::io::Result<()> {
    if let Err(e) = write_half.write_all(first).await {
        METRICS.messages.dropped_total.inc();
        error!("Failed to write to socket: {}", e);
        writer_tasks.record_failure();
        return Err(e);
    }
    let extra = collect_extra_batch(rx, batch);
    let total = 1 + extra;
    let rest = async {
        if extra > 0 {
            write_half.write_all(batch).await?;
        }
        write_half.flush().await
    }
    .await;
    if let Err(e) = rest {
        METRICS.messages.dropped_total.inc_by(total as f64);
        error!("Failed to write to socket: {}", e);
        writer_tasks.record_failure();
        return Err(e);
    }
    METRICS.messages.sent_total.inc_by(total as f64);
    Ok(())
}

/// Represents a user in the Lynn system.
///
/// This struct holds information about a user, including their sender channel, user ID,
/// process permit, last communicate time, and associated thread.
pub(crate) struct LynnUser {
    /// The last time the user communicated (monotonic ms since process epoch).
    last_communicate_time: LastActive,
    sender: Sender<LynnUserSignal>,

    close: watch::Sender<bool>,
    tasks: ServerTasks,
}

/// Implementation of methods for the LynnUser struct.
impl LynnUser {
    /// Creates a new instance of LynnUser with the specified sender channel.
    ///
    /// # Parameters
    ///
    /// * `write_half` - The boxed write half of the connection transport.
    /// * `last_communicate_time` - The last time the user communicated.
    /// * `write_timeout_secs` - The response-write and shutdown timeout; zero disables it.
    ///
    /// # Returns
    ///
    /// The user, its writer task, and the connection-close notification receiver.
    pub(crate) fn new(
        write_half: BoxedWriteHalf,
        last_communicate_time: LastActive,
        write_timeout_secs: u64,
        tasks: ServerTasks,
    ) -> (Self, JoinHandle<std::io::Result<()>>, watch::Receiver<bool>) {
        let (tx, mut rx) = channel(DEFAULT_SYSTEM_CHANNEL_SIZE);
        let (close, closed) = watch::channel(false);
        let writer_tasks = tasks.clone();
        let main_join_handle = tasks.track(async move {
            let mut write_half = write_half;
            let mut batch = BytesMut::new();

            while let Some(signal) = rx.recv().await {
                let LynnUserSignal::SendResponse(response) = signal else {
                    // Seal the queue, then retain responses accepted concurrently with peer EOF.
                    rx.close();
                    continue;
                };
                if write_timeout_secs > 0 {
                    write_slice(
                        &mut write_half,
                        &response,
                        1,
                        write_timeout_secs,
                        &writer_tasks,
                    )
                    .await?;
                } else {
                    write_coalesced(
                        &mut write_half,
                        &response,
                        &mut rx,
                        &mut batch,
                        &writer_tasks,
                    )
                    .await?;
                }
            }
            if let Err(e) = with_io_timeout(write_timeout_secs, write_half.shutdown()).await {
                error!("Failed to shut down socket: {}", e);
                writer_tasks.record_failure();
                return Err(e);
            }
            Ok(())
        });
        (
            Self {
                last_communicate_time,
                sender: tx,
                close,
                tasks,
            },
            main_join_handle,
            closed,
        )
    }

    /// Gets a clone of the last communicate time.
    ///
    /// # Returns
    ///
    /// A clone of the last communicate time.
    #[inline(always)]
    pub(crate) fn get_last_communicate_time(&self) -> LastActive {
        self.last_communicate_time.clone()
    }

    pub(crate) fn response_sender(&self) -> Sender<LynnUserSignal> {
        self.sender.clone()
    }

    #[inline(always)]
    pub(crate) fn send_response(
        &self,
        response: &Bytes,
    ) -> impl Future<Output = ()> + Send + use<> {
        let sender = self.sender.clone();
        let response = response.clone();
        let tasks = self.tasks.clone();
        async move {
            if let Err(e) = sender.send(LynnUserSignal::SendResponse(response)).await {
                METRICS.messages.dropped_total.inc();
                error!("Send response error:{}", e);
                tasks.record_failure();
            }
        }
    }

    pub(crate) fn shutdown(&self) -> impl Future<Output = ()> + Send + use<> {
        let sender = self.sender.clone();
        let tasks = self.tasks.clone();
        async move {
            if let Err(e) = sender.send(LynnUserSignal::Shutdown).await {
                error!("Send shutdown error:{}", e);
                tasks.record_failure();
            }
        }
    }
}

/// Implementation of the Drop trait for the LynnUser struct.
/// Type alias for the clients collection: a concurrent map from socket address to LynnUser.
pub(crate) type ClientsStructType = Arc<DashMap<SocketAddr, LynnUser>>;

/// Newtype wrapper for `ClientsStructType`.
#[derive(Clone)]
pub(crate) struct ClientsStruct(pub(crate) ClientsStructType);

impl Drop for LynnUser {
    /// Notifies the connection task that the user has been removed.
    ///
    /// # Parameters
    ///
    /// * `self` - The mutable reference to the LynnUser instance.
    fn drop(&mut self) {
        let _ = self.close.send(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io,
        pin::Pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll},
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWrite},
        time::{sleep, timeout},
    };

    #[derive(Clone, Copy)]
    enum BlockedOperation {
        PartialWrite,
        Flush,
        Shutdown,
    }

    struct BlockedWriter {
        operation: BlockedOperation,
        written: Arc<AtomicUsize>,
    }

    impl AsyncWrite for BlockedWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<io::Result<usize>> {
            let count = if matches!(self.operation, BlockedOperation::PartialWrite) {
                if self.written.load(Ordering::SeqCst) != 0 {
                    return Poll::Pending;
                }
                bytes.len().min(3)
            } else {
                bytes.len()
            };
            self.written.fetch_add(count, Ordering::SeqCst);
            Poll::Ready(Ok(count))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if matches!(self.operation, BlockedOperation::Flush) {
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if matches!(self.operation, BlockedOperation::Shutdown) {
                Poll::Pending
            } else {
                Poll::Ready(Ok(()))
            }
        }
    }

    async fn assert_write_timeout(
        operation: BlockedOperation,
        response_len: usize,
        expected_written: usize,
    ) {
        let (_owner, tasks) = ServerTasks::new();
        let written = Arc::new(AtomicUsize::new(0));
        let transport = BlockedWriter {
            operation,
            written: written.clone(),
        };
        let (user, writer, _) = LynnUser::new(Box::new(transport), new_last_active(), 1, tasks);
        user.send_response(&Bytes::from(vec![1; response_len]))
            .await;
        if matches!(operation, BlockedOperation::Shutdown) {
            user.shutdown().await;
        } else {
            user.send_response(&Bytes::from_static(b"never sent")).await;
        }
        let error = timeout(Duration::from_secs(2), writer)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(written.load(Ordering::SeqCst), expected_written);
    }

    #[tokio::test]
    async fn partial_write_times_out_without_retrying_or_sending_next_response() {
        assert_write_timeout(BlockedOperation::PartialWrite, 4096, 3).await;
    }

    #[tokio::test]
    async fn blocked_flush_times_out_before_next_response() {
        assert_write_timeout(BlockedOperation::Flush, 4096, 4096).await;
    }

    #[tokio::test]
    async fn small_response_flush_times_out_without_waiting_for_a_batch() {
        assert_write_timeout(BlockedOperation::Flush, 8, 8).await;
    }

    #[tokio::test]
    async fn blocked_shutdown_times_out() {
        assert_write_timeout(BlockedOperation::Shutdown, 4096, 4096).await;
    }

    #[tokio::test]
    async fn zero_write_timeout_preserves_backpressured_response() {
        let (_owner, tasks) = ServerTasks::new();
        let (transport, mut peer) = tokio::io::duplex(1);
        let (user, writer, _) = LynnUser::new(Box::new(transport), new_last_active(), 0, tasks);
        user.send_response(&Bytes::from_static(b"response")).await;
        user.shutdown().await;
        sleep(Duration::from_millis(1300)).await;
        assert!(!writer.is_finished());
        let mut received = Vec::new();
        timeout(Duration::from_secs(1), peer.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();
        writer.await.unwrap().unwrap();
        assert_eq!(received, b"response");
    }

    #[tokio::test]
    async fn shutdown_seals_and_drains_messages_already_queued_after_the_marker() {
        let (_owner, tasks) = ServerTasks::new();
        let (transport, mut peer) = tokio::io::duplex(64);
        let (user, writer, _) = LynnUser::new(Box::new(transport), new_last_active(), 0, tasks);
        user.shutdown().await;
        user.send_response(&Bytes::from_static(b"accepted-before-seal"))
            .await;
        let mut received = Vec::new();
        timeout(Duration::from_secs(1), peer.read_to_end(&mut received))
            .await
            .unwrap()
            .unwrap();
        writer.await.unwrap().unwrap();
        assert_eq!(received, b"accepted-before-seal");
        assert!(user.response_sender().is_closed());
    }
}
