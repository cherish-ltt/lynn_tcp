use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    sync::{Notify, mpsc::error::TrySendError, watch},
    time::Instant,
};
use tracing::{error, warn};

use crate::{
    application::server::server_tasks::ServerTasks,
    domain::model::lynn_user::{LastActive, LynnUserSignal, ResponseFrame, now_millis},
    infrastructure::metrics::metrics::{
        METRICS, observe_response_watermarks_local, should_sample_low_watermark,
    },
};

/// How the server handles full processing permits and response queues.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackpressurePolicy {
    /// Wait for capacity and apply the configured backpressure timeout.
    #[default]
    Wait,
    /// Legacy behaviour: drop immediately when capacity is full.
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuotaError {
    GlobalFull,
    ConnectionFull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TryEnqueueError {
    Full,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimeoutAction {
    Disconnect,
    Drop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnqueueOutcome {
    Enqueued,
    Dropped,
    TimedOutDrop,
    TimedOutDisconnect,
    Closed,
}

#[repr(align(64))]
struct AlignedAtomic(AtomicUsize);

/// Shared response-byte budget for one server instance.
///
/// Uses lock-free atomics for global and per-connection byte accounting so
/// concurrent readers/writers never serialize on a global mutex on the hot path.
/// Waiters increment `waiters` before parking; releases only call `notify_waiters`
/// when at least one waiter is present.
pub(crate) struct ResponseQuota {
    base_limit: usize,
    hard_limit: usize,
    global_limit: usize,
    threshold: usize,
    global_used: AlignedAtomic,
    waiters: AlignedAtomic,
    notify: Notify,
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl ResponseQuota {
    pub(crate) fn new(base_limit: usize, hard_limit: usize, global_limit: usize) -> Arc<Self> {
        Arc::new(Self {
            base_limit,
            hard_limit,
            global_limit,
            threshold: global_limit / 4 * 3,
            global_used: AlignedAtomic(AtomicUsize::new(0)),
            waiters: AlignedAtomic(AtomicUsize::new(0)),
            notify: Notify::new(),
        })
    }

    pub(crate) fn connection_state(self: &Arc<Self>) -> Arc<ConnectionQuota> {
        Arc::new(ConnectionQuota {
            quota: self.clone(),
            used: AtomicUsize::new(0),
            frames: AtomicUsize::new(0),
        })
    }

    #[inline(always)]
    fn try_reserve(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
    ) -> Result<ResponseByteGuard, QuotaError> {
        self.try_reserve_inner(conn, bytes, false)
    }

    #[inline(always)]
    fn try_reserve_batched(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
    ) -> Result<ResponseByteGuard, QuotaError> {
        self.try_reserve_inner(conn, bytes, true)
    }

    #[inline(always)]
    fn try_reserve_inner(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        batched: bool,
    ) -> Result<ResponseByteGuard, QuotaError> {
        let prev_global = self.global_used.0.fetch_add(bytes, Ordering::AcqRel);
        let Some(next_global) = prev_global.checked_add(bytes) else {
            self.global_used.0.fetch_sub(bytes, Ordering::AcqRel);
            return Err(QuotaError::GlobalFull);
        };
        if next_global > self.global_limit {
            self.global_used.0.fetch_sub(bytes, Ordering::AcqRel);
            return Err(QuotaError::GlobalFull);
        }

        let allowed = if prev_global < self.threshold {
            self.hard_limit
        } else {
            self.base_limit
        };

        let prev_conn = conn.used.fetch_add(bytes, Ordering::AcqRel);
        let single_frame = prev_conn == 0 && bytes > allowed;
        let Some(next_conn) = prev_conn.checked_add(bytes) else {
            conn.used.fetch_sub(bytes, Ordering::AcqRel);
            self.global_used.0.fetch_sub(bytes, Ordering::AcqRel);
            return Err(QuotaError::ConnectionFull);
        };
        if !single_frame && next_conn > allowed {
            conn.used.fetch_sub(bytes, Ordering::AcqRel);
            self.global_used.0.fetch_sub(bytes, Ordering::AcqRel);
            return Err(QuotaError::ConnectionFull);
        }

        let frames = conn.frames.fetch_add(1, Ordering::Relaxed) + 1;
        let should_sample = frames == 2
            || frames.is_multiple_of(16)
            || next_conn >= self.base_limit / 2
            || (frames == 1 && should_sample_low_watermark());
        if should_sample {
            if batched {
                observe_response_watermarks_local(
                    next_global as f64,
                    next_conn as f64,
                    frames as f64,
                );
            } else {
                METRICS
                    .messages
                    .global_response_bytes
                    .observe(next_global as f64);
                METRICS
                    .messages
                    .response_queue_bytes
                    .observe(next_conn as f64);
                METRICS.messages.response_queue_len.observe(frames as f64);
            }
        }
        Ok(ResponseByteGuard {
            conn: conn.clone(),
            bytes,
        })
    }

    #[inline(always)]
    fn release_global(&self, bytes: usize) {
        self.global_used.0.fetch_sub(bytes, Ordering::AcqRel);
        if self.waiters.0.load(Ordering::Acquire) > 0 {
            self.notify.notify_waiters();
        }
    }

    /// Releases `total_bytes` across `frame_count` frames for `conn` in one atomic pass.
    #[inline(always)]
    pub(crate) fn release_batch(
        &self,
        conn: &ConnectionQuota,
        total_bytes: usize,
        frame_count: usize,
    ) {
        if frame_count == 0 {
            return;
        }
        conn.used.fetch_sub(total_bytes, Ordering::AcqRel);
        conn.frames.fetch_sub(frame_count, Ordering::Relaxed);
        self.release_global(total_bytes);
    }

    pub(crate) async fn acquire(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        timeout: Option<Duration>,
        last_active: &LastActive,
    ) -> Result<ResponseByteGuard, QuotaError> {
        let initial = match self.try_reserve(conn, bytes) {
            Ok(guard) => return Ok(guard),
            Err(error) => error,
        };
        METRICS.messages.backpressure_wait_total.inc();
        let _waiter = {
            self.waiters.0.fetch_add(1, Ordering::AcqRel);
            WaiterGuard(&self.waiters.0)
        };
        let started = Instant::now();
        let deadline = timeout.map(|duration| started + duration);
        let mut last_error = initial;
        let result = wait_with_heartbeat(
            async {
                loop {
                    let notified = self.notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    match self.try_reserve(conn, bytes) {
                        Ok(guard) => return Ok(guard),
                        Err(error) => last_error = error,
                    }
                    notified.await;
                }
            },
            deadline,
            last_active,
        )
        .await;
        METRICS
            .messages
            .backpressure_wait_seconds
            .observe(started.elapsed().as_secs_f64());
        result.unwrap_or(Err(last_error))
    }
}

pub(crate) struct ConnectionQuota {
    quota: Arc<ResponseQuota>,
    used: AtomicUsize,
    frames: AtomicUsize,
}

pub(crate) struct ResponseByteGuard {
    conn: Arc<ConnectionQuota>,
    bytes: usize,
}

impl ResponseByteGuard {
    /// Disarms this guard and returns its accounted byte size for batched release.
    #[inline(always)]
    pub(crate) fn disarm(mut self) -> usize {
        let bytes = self.bytes;
        self.bytes = 0;
        bytes
    }
}

impl Drop for ResponseByteGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        self.conn.quota.release_batch(&self.conn, self.bytes, 1);
    }
}

/// Cloneable handle used to enqueue a response for one connection.
#[derive(Clone)]
pub(crate) struct ResponseTarget {
    pub(crate) sender: tokio::sync::mpsc::Sender<LynnUserSignal>,
    pub(crate) conn: Arc<ConnectionQuota>,
    pub(crate) quota: Arc<ResponseQuota>,
    pub(crate) close: watch::Sender<bool>,
    pub(crate) last_active: LastActive,
    pub(crate) tasks: ServerTasks,
}

/// Awaits `future` until it resolves or `deadline` expires, refreshing
/// `last_active` every second so heartbeat eviction never drops a waiting connection.
pub(crate) async fn wait_with_heartbeat<F, T>(
    future: F,
    deadline: Option<Instant>,
    last_active: &LastActive,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(future);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let deadline_future = async {
        match deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(deadline_future);
    loop {
        tokio::select! {
            result = &mut future => return Some(result),
            _ = tick.tick() => last_active.store(now_millis(), Ordering::Relaxed),
            _ = &mut deadline_future => return None,
        }
    }
}

impl ResponseTarget {
    pub(crate) fn try_enqueue(&self, bytes: Bytes) -> Result<(), TryEnqueueError> {
        self.try_enqueue_inner(bytes, false)
    }

    pub(crate) fn try_enqueue_batched(&self, bytes: Bytes) -> Result<(), TryEnqueueError> {
        self.try_enqueue_inner(bytes, true)
    }

    #[inline(always)]
    fn try_enqueue_inner(&self, bytes: Bytes, batched: bool) -> Result<(), TryEnqueueError> {
        let guard = if batched {
            self.quota.try_reserve_batched(&self.conn, bytes.len())
        } else {
            self.quota.try_reserve(&self.conn, bytes.len())
        }
        .map_err(|_| TryEnqueueError::Full)?;
        match self.sender.try_reserve() {
            Ok(permit) => {
                permit.send(LynnUserSignal::SendResponse(ResponseFrame::new(
                    bytes,
                    Some(guard),
                )));
                Ok(())
            },
            Err(TrySendError::Full(())) => Err(TryEnqueueError::Full),
            Err(TrySendError::Closed(())) => Err(TryEnqueueError::Closed),
        }
    }

    pub(crate) async fn enqueue(
        &self,
        bytes: Bytes,
        backpressure: &Backpressure,
    ) -> EnqueueOutcome {
        match backpressure.policy {
            BackpressurePolicy::Wait => {
                self.enqueue_wait(bytes, backpressure.timeout, TimeoutAction::Disconnect)
                    .await
            },
            BackpressurePolicy::Drop => self.enqueue_legacy(bytes).await,
        }
    }

    fn handle_timeout(&self, action: TimeoutAction, msg: &str) -> EnqueueOutcome {
        METRICS.messages.dropped_total.inc();
        match action {
            TimeoutAction::Disconnect => {
                METRICS.messages.backpressure_timeout_disconnect_total.inc();
                warn!("{msg}; disconnecting slow connection");
                self.close.send_replace(true);
                self.tasks.record_failure();
                EnqueueOutcome::TimedOutDisconnect
            },
            TimeoutAction::Drop => {
                METRICS.messages.backpressure_timeout_drop_total.inc();
                warn!("{msg}; dropping one response");
                EnqueueOutcome::TimedOutDrop
            },
        }
    }

    pub(crate) async fn enqueue_wait(
        &self,
        bytes: Bytes,
        timeout: Option<Duration>,
        timeout_action: TimeoutAction,
    ) -> EnqueueOutcome {
        let deadline = timeout.map(|duration| Instant::now() + duration);
        let rem = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let guard = match self
            .quota
            .acquire(&self.conn, bytes.len(), rem, &self.last_active)
            .await
        {
            Ok(guard) => guard,
            Err(QuotaError::GlobalFull) => {
                METRICS.messages.dropped_total.inc();
                METRICS.messages.backpressure_timeout_drop_total.inc();
                warn!("Global response byte budget is full; dropping one response");
                return EnqueueOutcome::TimedOutDrop;
            },
            Err(QuotaError::ConnectionFull) => {
                return self.handle_timeout(timeout_action, "Response queue limit timed out");
            },
        };
        match self.sender.try_reserve() {
            Ok(permit) => {
                permit.send(LynnUserSignal::SendResponse(ResponseFrame::new(
                    bytes,
                    Some(guard),
                )));
                return EnqueueOutcome::Enqueued;
            },
            Err(TrySendError::Closed(())) => {
                METRICS.messages.dropped_total.inc();
                error!("Send response error: response channel closed");
                self.tasks.record_failure();
                return EnqueueOutcome::Closed;
            },
            Err(TrySendError::Full(())) => {},
        }
        METRICS.messages.backpressure_wait_total.inc();
        let wait_started = Instant::now();
        let reserved =
            wait_with_heartbeat(self.sender.reserve(), deadline, &self.last_active).await;
        METRICS
            .messages
            .backpressure_wait_seconds
            .observe(wait_started.elapsed().as_secs_f64());
        match reserved {
            Some(Ok(permit)) => {
                permit.send(LynnUserSignal::SendResponse(ResponseFrame::new(
                    bytes,
                    Some(guard),
                )));
                EnqueueOutcome::Enqueued
            },
            Some(Err(_)) => {
                METRICS.messages.dropped_total.inc();
                error!("Send response error: response channel closed");
                self.tasks.record_failure();
                EnqueueOutcome::Closed
            },
            None => self.handle_timeout(timeout_action, "Response queue timed out"),
        }
    }

    pub(crate) async fn enqueue_legacy(&self, bytes: Bytes) -> EnqueueOutcome {
        let guard = match self.quota.try_reserve(&self.conn, bytes.len()) {
            Ok(guard) => guard,
            Err(_) => {
                METRICS.messages.dropped_total.inc();
                warn!("Response byte quota is full; dropping response");
                return EnqueueOutcome::Dropped;
            },
        };
        match self
            .sender
            .send(LynnUserSignal::SendResponse(ResponseFrame::new(
                bytes,
                Some(guard),
            )))
            .await
        {
            Ok(()) => EnqueueOutcome::Enqueued,
            Err(error) => {
                METRICS.messages.dropped_total.inc();
                error!("Send response error:{}", error);
                self.tasks.record_failure();
                EnqueueOutcome::Closed
            },
        }
    }
}

/// Runtime backpressure settings shared by the server paths.
#[derive(Clone)]
pub(crate) struct Backpressure {
    pub(crate) policy: BackpressurePolicy,
    pub(crate) timeout: Option<Duration>,
    pub(crate) quota: Arc<ResponseQuota>,
}

impl Backpressure {
    pub(crate) fn new(
        policy: BackpressurePolicy,
        timeout_secs: u64,
        base_limit: usize,
        hard_limit: usize,
        global_limit: usize,
    ) -> Self {
        Self {
            policy,
            timeout: (timeout_secs > 0).then(|| Duration::from_secs(timeout_secs)),
            quota: ResponseQuota::new(base_limit, hard_limit, global_limit),
        }
    }
}

#[cfg(test)]
pub(crate) fn test_backpressure() -> Backpressure {
    Backpressure::new(
        BackpressurePolicy::Wait,
        30,
        1024 * 1024,
        4 * 1024 * 1024,
        256 * 1024 * 1024,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::model::lynn_user::new_last_active;
    use tokio::{
        sync::mpsc::channel,
        time::{sleep, timeout},
    };

    fn make_target(
        quota: &Arc<ResponseQuota>,
        channel_size: usize,
    ) -> (
        ResponseTarget,
        tokio::sync::mpsc::Receiver<LynnUserSignal>,
        watch::Receiver<bool>,
    ) {
        let (sender, receiver) = channel(channel_size);
        let (close, closed) = watch::channel(false);
        let (_owner, tasks) = crate::application::server::server_tasks::ServerTasks::new();
        (
            ResponseTarget {
                sender,
                conn: quota.connection_state(),
                quota: quota.clone(),
                close,
                last_active: new_last_active(),
                tasks,
            },
            receiver,
            closed,
        )
    }

    #[tokio::test]
    async fn quota_enforces_base_hard_borrow_and_single_frame_exception() {
        let quota = ResponseQuota::new(100, 200, 1000);
        let first = quota.connection_state();
        let guard = quota.try_reserve(&first, 150).expect("within hard limit");
        assert_eq!(
            quota.try_reserve(&first, 100).err().unwrap(),
            QuotaError::ConnectionFull
        );
        drop(guard);

        // Borrowing stops once global usage reaches 75% (750 bytes).
        let holders: Vec<_> = (0..3)
            .map(|_| {
                let conn = quota.connection_state();
                (conn.clone(), quota.try_reserve(&conn, 200).expect("borrow"))
            })
            .collect();
        assert!(holders.iter().map(|(_, guard)| guard.bytes).sum::<usize>() == 600);
        let fourth = quota.connection_state();
        let guard = quota.try_reserve(&fourth, 200).expect("below threshold");
        let fifth = quota.connection_state();
        let small = quota.try_reserve(&fifth, 1).expect("base limit fits");
        assert_eq!(
            quota.try_reserve(&fifth, 100).err().unwrap(),
            QuotaError::ConnectionFull,
            "above 75% only the base limit is allowed"
        );
        drop(small);
        drop(guard);
        drop(holders);

        // An empty connection may admit one valid frame larger than the current limit.
        let large = quota.connection_state();
        let guard = quota
            .try_reserve(&large, 900)
            .expect("single frame exception");
        assert_eq!(
            quota.try_reserve(&large, 1).err().unwrap(),
            QuotaError::ConnectionFull
        );
        drop(guard);
    }

    #[tokio::test]
    async fn global_full_times_out_dropping_response_without_closing_connection() {
        let quota = ResponseQuota::new(100, 200, 250);
        let holder = quota.connection_state();
        let guard = quota
            .try_reserve(&holder, 250)
            .expect("fills global budget");
        let (target, mut receiver, closed) = make_target(&quota, 4);
        let before = METRICS.messages.backpressure_timeout_drop_total.get();
        let outcome = target
            .enqueue_wait(
                Bytes::from_static(b"dropped"),
                Some(Duration::from_millis(30)),
                TimeoutAction::Disconnect,
            )
            .await;
        assert_eq!(outcome, EnqueueOutcome::TimedOutDrop);
        assert!(!*closed.borrow());
        assert!(METRICS.messages.backpressure_timeout_drop_total.get() > before);
        drop(guard);
        let outcome = target
            .enqueue_wait(
                Bytes::from_static(b"ok"),
                Some(Duration::from_secs(1)),
                TimeoutAction::Disconnect,
            )
            .await;
        assert_eq!(outcome, EnqueueOutcome::Enqueued);
        let frame = match receiver.recv().await {
            Some(LynnUserSignal::SendResponse(frame)) => frame,
            _ => panic!("expected response frame"),
        };
        assert_eq!(frame.bytes, b"ok"[..]);
    }

    #[tokio::test]
    async fn connection_limit_timeout_disconnects_when_requested_and_keeps_connection_for_push() {
        let quota = ResponseQuota::new(100, 200, 1000);
        let (target, _receiver, closed) = make_target(&quota, 4);
        let held = quota
            .try_reserve(&target.conn, 200)
            .expect("connection quota held");
        let outcome = target
            .enqueue_wait(
                Bytes::from_static(b"x"),
                Some(Duration::from_millis(20)),
                TimeoutAction::Disconnect,
            )
            .await;
        assert_eq!(outcome, EnqueueOutcome::TimedOutDisconnect);
        assert!(*closed.borrow());
        drop(held);

        let (target, _receiver, closed) = make_target(&quota, 4);
        let held = quota
            .try_reserve(&target.conn, 200)
            .expect("connection quota held");
        let outcome = target
            .enqueue_wait(
                Bytes::from_static(b"x"),
                Some(Duration::from_millis(20)),
                TimeoutAction::Drop,
            )
            .await;
        assert_eq!(outcome, EnqueueOutcome::TimedOutDrop);
        assert!(!*closed.borrow());
        drop(held);
    }

    #[tokio::test]
    async fn wait_succeeds_after_capacity_is_released() {
        let quota = ResponseQuota::new(100, 200, 1000);
        let (target, mut receiver, _closed) = make_target(&quota, 4);
        let held = quota
            .try_reserve(&target.conn, 195)
            .expect("connection quota held");
        let waiter = {
            let target = target.clone();
            tokio::spawn(async move {
                target
                    .enqueue_wait(
                        Bytes::from_static(b"waited"),
                        Some(Duration::from_secs(1)),
                        TimeoutAction::Disconnect,
                    )
                    .await
            })
        };
        sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        drop(held);
        assert_eq!(
            timeout(Duration::from_secs(1), waiter)
                .await
                .unwrap()
                .unwrap(),
            EnqueueOutcome::Enqueued
        );
        let frame = match receiver.recv().await {
            Some(LynnUserSignal::SendResponse(frame)) => frame,
            _ => panic!("expected response frame"),
        };
        assert_eq!(frame.bytes, b"waited"[..]);
    }

    #[tokio::test]
    async fn try_enqueue_reports_full_until_frame_is_released() {
        let quota = ResponseQuota::new(100, 100, 1000);
        let (target, mut receiver, _closed) = make_target(&quota, 1);
        target
            .try_enqueue(Bytes::from_static(b"a"))
            .expect("first frame");
        assert_eq!(
            target.try_enqueue(Bytes::from_static(b"b")),
            Err(TryEnqueueError::Full)
        );
        let frame = match receiver.recv().await {
            Some(LynnUserSignal::SendResponse(frame)) => frame,
            _ => panic!("expected response frame"),
        };
        drop(frame);
        target
            .try_enqueue(Bytes::from_static(b"c"))
            .expect("released");
    }

    #[test]
    fn batched_watermark_sampling_flushes_on_guard_drop() {
        use crate::infrastructure::metrics::metrics::BatchMetricsGuard;

        let quota = ResponseQuota::new(1024, 2048, 4096);
        let (target, mut receiver, _closed) = make_target(&quota, 8);
        let before_len = METRICS.messages.response_queue_len.get_sample_count();
        let before_bytes = METRICS.messages.response_queue_bytes.get_sample_count();
        let before_global = METRICS.messages.global_response_bytes.get_sample_count();

        {
            let _guard = BatchMetricsGuard::new();
            target
                .try_enqueue_batched(Bytes::from_static(b"f1"))
                .unwrap();
            // Second in-flight frame (`frames == 2`) is always sampled into TLS.
            target
                .try_enqueue_batched(Bytes::from_static(b"f2"))
                .unwrap();
        }

        assert!(METRICS.messages.response_queue_len.get_sample_count() > before_len);
        assert!(METRICS.messages.response_queue_bytes.get_sample_count() > before_bytes);
        assert!(METRICS.messages.global_response_bytes.get_sample_count() > before_global);

        while receiver.try_recv().is_ok() {}
    }
}
