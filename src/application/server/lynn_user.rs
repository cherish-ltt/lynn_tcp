use std::{
    future::poll_fn,
    io::{self, IoSlice},
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
    time::Instant,
};

use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::{
        mpsc::{Receiver, Sender, channel, error::TryRecvError},
        watch,
    },
    task::JoinHandle,
};
use tracing::error;

use crate::application::server::{
    backpressure::{Backpressure, ConnectionQuota, ResponseByteGuard, ResponseTarget},
    server_tasks::ServerTasks,
};
use crate::domain::handler::handler_system::{
    ClientsDirectory, ClientsDirectoryRef, ClientsDirectorySource,
};
use crate::infrastructure::metrics::metrics::METRICS;
use crate::infrastructure::tcp::io_timeout::with_io_timeout;
use crate::infrastructure::tcp::stream::TransportWriteHalf;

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

pub(crate) struct ResponseFrame {
    pub(crate) bytes: Bytes,
    pub(crate) quota: Option<ResponseByteGuard>,
}

impl ResponseFrame {
    pub(crate) fn new(bytes: Bytes, quota: Option<ResponseByteGuard>) -> Self {
        Self { bytes, quota }
    }

    #[cfg(test)]
    pub(crate) fn unaccounted(bytes: Bytes) -> Self {
        Self { bytes, quota: None }
    }
}

pub(crate) enum LynnUserSignal {
    SendResponse(ResponseFrame),
    Shutdown,
}

const MAX_BATCH_BYTES: usize = 64 * 1024;
const MAX_IDLE_BATCH_CAPACITY: usize = 8 * 1024;
const MAX_VECTORED_FRAMES: usize = 64;

fn fail_write(e: io::Error, count: u64, writer_tasks: &ServerTasks) -> io::Error {
    METRICS.messages.dropped_total.inc_by(count as f64);
    error!("Failed to write to socket: {e}");
    writer_tasks.record_failure();
    e
}

fn collect_extra_batch(
    rx: &mut Receiver<LynnUserSignal>,
    batch: &mut BytesMut,
    mut last_len: usize,
    accounted_bytes: &mut usize,
    accounted_frames: &mut usize,
) -> u64 {
    let mut extra = 0u64;
    while batch.len() < MAX_BATCH_BYTES && batch.len().saturating_add(last_len) <= MAX_BATCH_BYTES {
        match rx.try_recv() {
            Ok(LynnUserSignal::SendResponse(next)) => {
                last_len = next.bytes.len();
                batch.extend_from_slice(&next.bytes);
                if let Some(guard) = next.quota {
                    *accounted_bytes += guard.disarm();
                    *accounted_frames += 1;
                }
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

struct BatchQuotaGuard<'a> {
    quota: &'a crate::application::server::backpressure::ResponseQuota,
    conn: &'a ConnectionQuota,
    bytes: usize,
    frames: usize,
}

impl Drop for BatchQuotaGuard<'_> {
    fn drop(&mut self) {
        self.quota.release_batch(self.conn, self.bytes, self.frames);
    }
}

/// Drives either a single contiguous buffer write or a vectored multi-frame write
/// (followed by transport flush) inside one compact `poll_fn` state machine.
///
/// The `[IoSlice; MAX_VECTORED_FRAMES]` array lives strictly inside the synchronous
/// `poll_fn` stack frame and is never captured across `.await` points.
fn write_prepared_and_flush<'a>(
    write_half: &'a mut TransportWriteHalf,
    single: Option<&'a [u8]>,
    frames: &'a [Bytes],
) -> impl Future<Output = io::Result<()>> + 'a {
    let mut idx = 0usize;
    let mut offset = 0usize;
    poll_fn(move |cx| {
        if let Some(bytes) = single {
            while offset < bytes.len() {
                match Pin::new(&mut *write_half).poll_write(cx, &bytes[offset..]) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                    Poll::Ready(Ok(0)) => {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::WriteZero,
                            "failed to write whole buffer",
                        )));
                    },
                    Poll::Ready(Ok(n)) => offset += n,
                }
            }
            return Pin::new(&mut *write_half).poll_flush(cx);
        }

        loop {
            while idx < frames.len() && offset >= frames[idx].len() {
                idx += 1;
                offset = 0;
            }
            if idx >= frames.len() {
                return Pin::new(&mut *write_half).poll_flush(cx);
            }
            let mut slices = [IoSlice::new(&[]); MAX_VECTORED_FRAMES];
            let mut count = 0usize;
            slices[count] = IoSlice::new(&frames[idx][offset..]);
            count += 1;
            for frame in &frames[idx + 1..] {
                if !frame.is_empty() {
                    slices[count] = IoSlice::new(frame);
                    count += 1;
                    if count == MAX_VECTORED_FRAMES {
                        break;
                    }
                }
            }
            match Pin::new(&mut *write_half).poll_write_vectored(cx, &slices[..count]) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write vectored batch to transport",
                    )));
                },
                Poll::Ready(Ok(mut remaining)) => {
                    while idx < frames.len() && remaining > 0 {
                        let avail = frames[idx].len() - offset;
                        if remaining < avail {
                            offset += remaining;
                            remaining = 0;
                        } else {
                            remaining -= avail;
                            idx += 1;
                            offset = 0;
                        }
                    }
                },
            }
        }
    })
}

struct WriterScratch {
    batch: BytesMut,
    vectored_frames: Vec<Bytes>,
}

impl WriterScratch {
    fn new() -> Self {
        Self {
            batch: BytesMut::new(),
            vectored_frames: Vec::new(),
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "synchronous multi-frame batch collector called from the writer loop"
)]
fn prepare_multi_batch(
    write_half: &TransportWriteHalf,
    first: Bytes,
    second: ResponseFrame,
    rx: &mut Receiver<LynnUserSignal>,
    batch: &mut BytesMut,
    vectored_frames: &mut Vec<Bytes>,
    release: &mut BatchQuotaGuard<'_>,
) -> (u64, bool) {
    if let Some(guard) = second.quota {
        release.bytes += guard.disarm();
        release.frames += 1;
    }

    if write_half.is_write_vectored() {
        vectored_frames.clear();
        let mut total_bytes = first.len().saturating_add(second.bytes.len());
        let mut last_len = second.bytes.len();
        vectored_frames.push(first);
        vectored_frames.push(second.bytes);
        while vectored_frames.len() < MAX_VECTORED_FRAMES
            && total_bytes < MAX_BATCH_BYTES
            && total_bytes.saturating_add(last_len) <= MAX_BATCH_BYTES
        {
            match rx.try_recv() {
                Ok(LynnUserSignal::SendResponse(next)) => {
                    last_len = next.bytes.len();
                    total_bytes = total_bytes.saturating_add(last_len);
                    if let Some(guard) = next.quota {
                        release.bytes += guard.disarm();
                        release.frames += 1;
                    }
                    vectored_frames.push(next.bytes);
                },
                Ok(LynnUserSignal::Shutdown) => {
                    rx.close();
                    break;
                },
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        return (vectored_frames.len() as u64, true);
    }

    batch.clear();
    let initial_len = first.len().saturating_add(second.bytes.len());
    if batch.capacity() < initial_len {
        batch.reserve(initial_len);
    }
    batch.extend_from_slice(&first);
    batch.extend_from_slice(&second.bytes);
    let last_len = second.bytes.len();
    let extra = collect_extra_batch(rx, batch, last_len, &mut release.bytes, &mut release.frames);
    (2 + extra, false)
}

#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "internal writer hot-path helper avoids boxing state across batch calls"
)]
async fn write_coalesced(
    write_half: &mut TransportWriteHalf,
    first: ResponseFrame,
    rx: &mut Receiver<LynnUserSignal>,
    batch: &mut BytesMut,
    vectored_frames: &mut Vec<Bytes>,
    write_timeout_secs: u64,
    writer_tasks: &ServerTasks,
    quota: &crate::application::server::backpressure::ResponseQuota,
    conn_quota: &ConnectionQuota,
) -> io::Result<()> {
    let mut release = BatchQuotaGuard {
        quota,
        conn: conn_quota,
        bytes: 0,
        frames: 0,
    };
    if let Some(guard) = first.quota {
        release.bytes += guard.disarm();
        release.frames += 1;
    }

    let second = if first.bytes.len() < MAX_BATCH_BYTES {
        match rx.try_recv() {
            Ok(LynnUserSignal::SendResponse(second)) => Some(second),
            Ok(LynnUserSignal::Shutdown) => {
                rx.close();
                None
            },
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    } else {
        None
    };

    let (single_bytes, total, vectored) = if let Some(second) = second {
        let (total, vectored) = prepare_multi_batch(
            write_half,
            first.bytes,
            second,
            rx,
            batch,
            vectored_frames,
            &mut release,
        );
        (None, total, vectored)
    } else {
        (Some(first.bytes), 1, false)
    };

    let single_slice = if let Some(ref b) = single_bytes {
        Some(b.as_ref())
    } else if vectored {
        None
    } else {
        Some(batch.as_ref())
    };
    let result = with_io_timeout(
        write_timeout_secs,
        write_prepared_and_flush(write_half, single_slice, vectored_frames),
    )
    .await;

    if vectored {
        vectored_frames.clear();
    }
    if rx.is_empty() {
        if batch.capacity() > MAX_IDLE_BATCH_CAPACITY {
            *batch = BytesMut::new();
        }
        if vectored_frames.capacity() > 16 {
            *vectored_frames = Vec::new();
        }
    }
    result.map_err(|e| fail_write(e, total, writer_tasks))?;
    drop(release);
    METRICS.messages.sent_total.inc_by(total as f64);
    Ok(())
}

async fn run_writer_loop(
    mut write_half: TransportWriteHalf,
    mut rx: Receiver<LynnUserSignal>,
    write_timeout_secs: u64,
    writer_tasks: ServerTasks,
    writer_quota: Arc<crate::application::server::backpressure::ResponseQuota>,
    writer_conn_quota: Arc<ConnectionQuota>,
) -> io::Result<()> {
    let mut scratch: Option<Box<WriterScratch>> = None;

    while let Some(signal) = rx.recv().await {
        let LynnUserSignal::SendResponse(response) = signal else {
            // Seal the queue, then retain responses accepted concurrently with peer EOF.
            rx.close();
            continue;
        };
        let mut release = BatchQuotaGuard {
            quota: &writer_quota,
            conn: &writer_conn_quota,
            bytes: 0,
            frames: 0,
        };
        if let Some(guard) = response.quota {
            release.bytes += guard.disarm();
            release.frames += 1;
        }
        let second = if response.bytes.len() < MAX_BATCH_BYTES {
            match rx.try_recv() {
                Ok(LynnUserSignal::SendResponse(second)) => Some(second),
                Ok(LynnUserSignal::Shutdown) => {
                    rx.close();
                    None
                },
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
            }
        } else {
            None
        };

        let (single_bytes, total, vectored) = if let Some(second) = second {
            let scratch_ref = scratch.get_or_insert_with(|| Box::new(WriterScratch::new()));
            let (total, vectored) = prepare_multi_batch(
                &write_half,
                response.bytes,
                second,
                &mut rx,
                &mut scratch_ref.batch,
                &mut scratch_ref.vectored_frames,
                &mut release,
            );
            (None, total, vectored)
        } else {
            (Some(response.bytes), 1, false)
        };

        let (single_slice, frames_slice): (Option<&[u8]>, &[Bytes]) =
            if let Some(ref b) = single_bytes {
                (Some(b.as_ref()), &[])
            } else if vectored {
                (
                    None,
                    scratch
                        .as_deref()
                        .map_or(&[], |s| s.vectored_frames.as_slice()),
                )
            } else {
                (
                    Some(scratch.as_deref().map_or(&[], |s| s.batch.as_ref())),
                    &[],
                )
            };

        let result = with_io_timeout(
            write_timeout_secs,
            write_prepared_and_flush(&mut write_half, single_slice, frames_slice),
        )
        .await;

        if vectored && let Some(s) = scratch.as_deref_mut() {
            s.vectored_frames.clear();
        }
        if rx.is_empty()
            && let Some(s) = scratch.as_deref_mut()
        {
            if s.batch.capacity() > MAX_IDLE_BATCH_CAPACITY {
                s.batch = BytesMut::new();
            }
            if s.vectored_frames.capacity() > 16 {
                s.vectored_frames = Vec::new();
            }
            if s.batch.capacity() == 0 && s.vectored_frames.capacity() == 0 {
                scratch = None;
            }
        }
        result.map_err(|e| fail_write(e, total, &writer_tasks))?;
        drop(release);
        METRICS.messages.sent_total.inc_by(total as f64);
    }
    if let Err(e) = with_io_timeout(write_timeout_secs, write_half.shutdown()).await {
        error!("Failed to shut down socket: {}", e);
        writer_tasks.record_failure();
        return Err(e);
    }
    Ok(())
}

/// Connected client session writer and response channel handle.
pub(crate) struct LynnUser {
    last_communicate_time: LastActive,
    sender: Sender<LynnUserSignal>,
    close: watch::Sender<bool>,
    tasks: ServerTasks,
    backpressure: Backpressure,
    connection_quota: Arc<ConnectionQuota>,
}

impl LynnUser {
    pub(crate) fn new(
        write_half: TransportWriteHalf,
        last_communicate_time: LastActive,
        write_timeout_secs: u64,
        channel_size: usize,
        tasks: ServerTasks,
        backpressure: Backpressure,
    ) -> (Self, JoinHandle<io::Result<()>>, watch::Receiver<bool>) {
        let connection_quota = backpressure.quota.connection_state();
        let writer_quota = backpressure.quota.clone();
        let writer_conn_quota = connection_quota.clone();
        let (tx, rx) = channel(channel_size);
        let (close, closed) = watch::channel(false);
        let writer_tasks = tasks.clone();
        let main_join_handle = tasks.track(run_writer_loop(
            write_half,
            rx,
            write_timeout_secs,
            writer_tasks,
            writer_quota,
            writer_conn_quota,
        ));
        (
            Self {
                last_communicate_time,
                sender: tx,
                close,
                tasks,
                backpressure,
                connection_quota,
            },
            main_join_handle,
            closed,
        )
    }

    #[inline(always)]
    pub(crate) fn get_last_communicate_time(&self) -> LastActive {
        self.last_communicate_time.clone()
    }

    pub(crate) fn response_sender(&self) -> Sender<LynnUserSignal> {
        self.sender.clone()
    }

    pub(crate) fn response_target(&self) -> ResponseTarget {
        ResponseTarget {
            sender: self.sender.clone(),
            conn: self.connection_quota.clone(),
            quota: self.backpressure.quota.clone(),
            close: self.close.clone(),
            last_active: self.last_communicate_time.clone(),
            tasks: self.tasks.clone(),
        }
    }

    pub(crate) fn backpressure(&self) -> &Backpressure {
        &self.backpressure
    }

    pub(crate) fn connection_quota(&self) -> Arc<ConnectionQuota> {
        self.connection_quota.clone()
    }

    pub(crate) fn close_sender(&self) -> watch::Sender<bool> {
        self.close.clone()
    }

    pub(crate) fn last_active(&self) -> LastActive {
        self.last_communicate_time.clone()
    }

    #[inline(always)]
    pub(crate) fn send_response(
        &self,
        response: &Bytes,
    ) -> impl Future<Output = ()> + Send + use<> {
        let target = self.response_target();
        let response = response.clone();
        async move {
            let _ = target.enqueue_legacy(response).await;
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

/// Type alias for the clients collection: a concurrent map from socket address to `LynnUser`.
pub(crate) type ClientsStructType = Arc<DashMap<SocketAddr, LynnUser>>;

impl ClientsDirectory for DashMap<SocketAddr, LynnUser> {
    fn all_client_addrs(&self) -> Vec<SocketAddr> {
        let mut result = Vec::new();
        for client in self.iter() {
            result.push(*client.key());
        }
        result
    }
}

impl ClientsDirectorySource for ClientsStructType {
    fn to_directory(&self) -> ClientsDirectoryRef {
        Arc::clone(self) as ClientsDirectoryRef
    }
}

/// Newtype wrapper for `ClientsStructType`.
#[derive(Clone)]
pub(crate) struct ClientsStruct(pub(crate) ClientsStructType);

impl Drop for LynnUser {
    /// Notifies the connection task that the user has been removed.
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
        let (user, writer, _) = LynnUser::new(
            TransportWriteHalf::boxed(transport),
            new_last_active(),
            1,
            64,
            tasks,
            crate::application::server::backpressure::test_backpressure(),
        );
        user.send_response(&Bytes::from(vec![1; response_len]))
            .await;
        if matches!(operation, BlockedOperation::Shutdown) {
            user.shutdown().await;
        } else {
            // Let the writer start flushing/writing the first frame before queueing a second,
            // so the test asserts that a timed-out write does not proceed to later responses.
            tokio::task::yield_now().await;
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
        let (user, writer, _) = LynnUser::new(
            TransportWriteHalf::boxed(transport),
            new_last_active(),
            0,
            64,
            tasks,
            crate::application::server::backpressure::test_backpressure(),
        );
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
        let (user, writer, _) = LynnUser::new(
            TransportWriteHalf::boxed(transport),
            new_last_active(),
            0,
            64,
            tasks,
            crate::application::server::backpressure::test_backpressure(),
        );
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

    #[tokio::test]
    async fn response_channel_uses_configured_capacity() {
        let (_owner, tasks) = ServerTasks::new();
        let (transport, _peer) = tokio::io::duplex(64);
        let (user, writer, _) = LynnUser::new(
            TransportWriteHalf::boxed(transport),
            new_last_active(),
            0,
            3,
            tasks,
            crate::application::server::backpressure::test_backpressure(),
        );
        assert_eq!(user.response_sender().max_capacity(), 3);
        drop(user);
        let _ = writer.await;
    }

    struct RecordingWriter {
        writes: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        flushes: Arc<AtomicUsize>,
        fail: bool,
    }

    impl AsyncWrite for RecordingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if self.fail {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "injected write error",
                )));
            }
            self.writes.lock().unwrap().push(buf.to_vec());
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            if self.fail {
                return Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "injected flush error",
                )));
            }
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn write_coalesced_merges_first_and_queued_frames_into_single_write() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::test_backpressure();
        let conn = bp.quota.connection_state();
        let (tx, mut rx) = channel(16);
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut write_half = TransportWriteHalf::boxed(RecordingWriter {
            writes: writes.clone(),
            flushes: flushes.clone(),
            fail: false,
        });
        let mut batch = BytesMut::new();
        let mut vectored = Vec::new();

        // Single frame with empty queue writes directly without coalescing into `batch`.
        let single = ResponseFrame::unaccounted(Bytes::from_static(b"one"));
        write_coalesced(
            &mut write_half,
            single,
            &mut rx,
            &mut batch,
            &mut vectored,
            0,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), &[b"one".to_vec()]);
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
        assert_eq!(batch.capacity(), 0);

        // Multiple queued frames coalesce `first + second + extra` into a single `write_all`.
        writes.lock().unwrap().clear();
        let first = ResponseFrame::unaccounted(Bytes::from_static(b"aaa"));
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"bbb"),
        )))
        .unwrap();
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"ccc"),
        )))
        .unwrap();
        write_coalesced(
            &mut write_half,
            first,
            &mut rx,
            &mut batch,
            &mut vectored,
            0,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), &[b"aaabbbccc".to_vec()]);
        assert_eq!(flushes.load(Ordering::SeqCst), 2);

        // First frame followed immediately by Shutdown writes `first` and seals `rx`.
        writes.lock().unwrap().clear();
        let last = ResponseFrame::unaccounted(Bytes::from_static(b"last"));
        tx.try_send(LynnUserSignal::Shutdown).unwrap();
        write_coalesced(
            &mut write_half,
            last,
            &mut rx,
            &mut batch,
            &mut vectored,
            0,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap();
        assert_eq!(writes.lock().unwrap().as_slice(), &[b"last".to_vec()]);
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn write_coalesced_failure_counts_full_batch_and_releases_quota() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::Backpressure::new(
            crate::application::server::backpressure::BackpressurePolicy::Wait,
            30,
            64,
            64,
            64,
        );
        let conn = bp.quota.connection_state();
        let (tx, mut rx) = channel(8);
        let target = ResponseTarget {
            sender: tx.clone(),
            conn: conn.clone(),
            quota: bp.quota.clone(),
            close: watch::channel(false).0,
            last_active: new_last_active(),
            tasks: tasks.clone(),
        };
        target.try_enqueue(Bytes::from(vec![b'a'; 20])).unwrap();
        target.try_enqueue(Bytes::from(vec![b'b'; 20])).unwrap();
        target.try_enqueue(Bytes::from(vec![b'c'; 20])).unwrap();
        let first = match rx.try_recv().unwrap() {
            LynnUserSignal::SendResponse(first) => first,
            LynnUserSignal::Shutdown => unreachable!("expected first frame"),
        };
        let mut failing = TransportWriteHalf::boxed(RecordingWriter {
            writes: Arc::new(std::sync::Mutex::new(Vec::new())),
            flushes: Arc::new(AtomicUsize::new(0)),
            fail: true,
        });
        let mut batch = BytesMut::new();
        let mut vectored = Vec::new();
        let dropped_before = METRICS.messages.dropped_total.get();
        let err = write_coalesced(
            &mut failing,
            first,
            &mut rx,
            &mut batch,
            &mut vectored,
            0,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert!(METRICS.messages.dropped_total.get() >= dropped_before + 3.0);
        // Entire 60-byte batch quota must be released on failure so 60 bytes fit again.
        target.try_enqueue(Bytes::from(vec![b'd'; 60])).unwrap();
    }

    #[tokio::test]
    async fn write_coalesced_shrinks_large_batch_when_queue_empties_and_bounds_growth() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::test_backpressure();
        let conn = bp.quota.connection_state();
        let (tx, mut rx) = channel(128);
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut write_half = TransportWriteHalf::boxed(RecordingWriter {
            writes: writes.clone(),
            flushes: flushes.clone(),
            fail: false,
        });
        let mut batch = BytesMut::new();
        let mut vectored = Vec::new();

        // Enqueue 70 x 1 KiB frames: one round coalesces up to <= 64 KiB without doubling to 128 KiB,
        // and keeps `batch` while more frames remain queued.
        let frame_1k = Bytes::from(vec![b'z'; 1024]);
        for _ in 0..70 {
            tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
                frame_1k.clone(),
            )))
            .unwrap();
        }
        let first = match rx.try_recv().unwrap() {
            LynnUserSignal::SendResponse(first) => first,
            LynnUserSignal::Shutdown => unreachable!(),
        };
        write_coalesced(
            &mut write_half,
            first,
            &mut rx,
            &mut batch,
            &mut vectored,
            0,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap();
        assert!(!rx.is_empty());
        assert!(
            batch.capacity() > MAX_IDLE_BATCH_CAPACITY && batch.capacity() <= MAX_BATCH_BYTES,
            "first round should keep reusable batch <= 64 KiB while queue is non-empty, got {}",
            batch.capacity()
        );

        // Drain the remaining frames: once `rx` is empty, `batch` (> 8 KiB) shrinks back to 0 B.
        while let Ok(LynnUserSignal::SendResponse(next)) = rx.try_recv() {
            write_coalesced(
                &mut write_half,
                next,
                &mut rx,
                &mut batch,
                &mut vectored,
                0,
                &tasks,
                &bp.quota,
                &conn,
            )
            .await
            .unwrap();
        }
        assert!(rx.is_empty());
        assert_eq!(
            batch.capacity(),
            0,
            "batch must shrink to 0 B once queue drains idle"
        );
    }

    struct VectoredWriter {
        calls: Arc<std::sync::Mutex<Vec<Vec<Vec<u8>>>>>,
        max_per_call: usize,
        flushes: Arc<AtomicUsize>,
    }

    impl AsyncWrite for VectoredWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            let take = buf.len().min(self.max_per_call);
            self.calls.lock().unwrap().push(vec![buf[..take].to_vec()]);
            Poll::Ready(Ok(take))
        }

        fn poll_write_vectored(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bufs: &[IoSlice<'_>],
        ) -> Poll<io::Result<usize>> {
            let mut remaining = self.max_per_call;
            let mut written = 0usize;
            let mut slices = Vec::new();
            for buf in bufs {
                if remaining == 0 {
                    break;
                }
                let take = buf.len().min(remaining);
                slices.push(buf[..take].to_vec());
                written += take;
                remaining -= take;
            }
            self.calls.lock().unwrap().push(slices);
            Poll::Ready(Ok(written))
        }

        fn is_write_vectored(&self) -> bool {
            true
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn write_coalesced_uses_vectored_write_without_copy_and_handles_partial_writes() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::test_backpressure();
        let conn = bp.quota.connection_state();
        let (tx, mut rx) = channel(16);
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut write_half = TransportWriteHalf::boxed(VectoredWriter {
            calls: calls.clone(),
            max_per_call: 5,
            flushes: flushes.clone(),
        });
        let mut batch = BytesMut::new();
        let mut vectored = Vec::new();

        let first = ResponseFrame::unaccounted(Bytes::from_static(b"abcd"));
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"efgh"),
        )))
        .unwrap();
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"ijkl"),
        )))
        .unwrap();

        let sent_before = METRICS.messages.sent_total.get();
        write_coalesced(
            &mut write_half,
            first,
            &mut rx,
            &mut batch,
            &mut vectored,
            5,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap();

        assert_eq!(
            batch.capacity(),
            0,
            "vectored path must never allocate or copy into `batch`"
        );
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
        assert!(METRICS.messages.sent_total.get() >= sent_before + 3.0);

        let recorded = calls.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        let flat: Vec<u8> = recorded
            .iter()
            .flat_map(|call| call.iter().flat_map(|s| s.iter().copied()))
            .collect();
        assert_eq!(flat, b"abcdefghijkl");
    }

    #[tokio::test]
    async fn write_timeout_preserves_batch_coalescing() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::test_backpressure();
        let conn = bp.quota.connection_state();
        let (tx, mut rx) = channel(16);
        let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
        let flushes = Arc::new(AtomicUsize::new(0));
        let mut write_half = TransportWriteHalf::boxed(RecordingWriter {
            writes: writes.clone(),
            flushes: flushes.clone(),
            fail: false,
        });
        let mut batch = BytesMut::new();
        let mut vectored = Vec::new();

        let first = ResponseFrame::unaccounted(Bytes::from_static(b"111"));
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"222"),
        )))
        .unwrap();
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"333"),
        )))
        .unwrap();

        write_coalesced(
            &mut write_half,
            first,
            &mut rx,
            &mut batch,
            &mut vectored,
            5,
            &tasks,
            &bp.quota,
            &conn,
        )
        .await
        .unwrap();

        assert_eq!(writes.lock().unwrap().as_slice(), &[b"111222333".to_vec()]);
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn writer_future_size_stays_compact() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::test_backpressure();
        let conn = bp.quota.connection_state();
        let (_tx, rx) = channel::<LynnUserSignal>(64);
        let fut = run_writer_loop(
            TransportWriteHalf::boxed(tokio::io::sink()),
            rx,
            5,
            tasks,
            bp.quota,
            conn,
        );
        let size = std::mem::size_of_val(&fut);
        assert!(
            size <= 512,
            "resident writer future must stay <= 512 B, got {size} B"
        );
        drop(fut);
    }

    #[tokio::test]
    async fn vectored_batch_write_times_out_when_transport_blocks() {
        let (_owner, tasks) = ServerTasks::new();
        let bp = crate::application::server::backpressure::test_backpressure();
        let conn = bp.quota.connection_state();
        let (tx, mut rx) = channel(16);

        struct PendingVectoredWriter;
        impl AsyncWrite for PendingVectoredWriter {
            fn poll_write(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Pending
            }

            fn poll_write_vectored(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &[IoSlice<'_>],
            ) -> Poll<io::Result<usize>> {
                Poll::Pending
            }

            fn is_write_vectored(&self) -> bool {
                true
            }

            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }

            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }

        let mut write_half = TransportWriteHalf::boxed(PendingVectoredWriter);
        let mut batch = BytesMut::new();
        let mut vectored = Vec::new();
        let first = ResponseFrame::unaccounted(Bytes::from_static(b"aaa"));
        tx.try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
            Bytes::from_static(b"bbb"),
        )))
        .unwrap();

        let err = timeout(
            Duration::from_secs(2),
            write_coalesced(
                &mut write_half,
                first,
                &mut rx,
                &mut batch,
                &mut vectored,
                1,
                &tasks,
                &bp.quota,
                &conn,
            ),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(vectored.is_empty());
    }
}
