use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering, fence},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::{
    sync::{Notify, mpsc::error::TrySendError},
    time::Instant,
};
use tracing::{error, warn};

use crate::{
    application::server::{
        lynn_user::{LynnUserSignal, ResponseFrame, now_millis},
        server_tasks::ServerTasks,
    },
    infrastructure::metrics::metrics::{
        METRICS, observe_response_watermarks_local, should_sample_low_watermark,
    },
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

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
enum ReserveFailure {
    GlobalFull,
    ConnectionFull,
    ConnectionBorrowBlocked,
}

impl ReserveFailure {
    #[inline(always)]
    fn into_quota_error(self) -> QuotaError {
        match self {
            Self::GlobalFull => QuotaError::GlobalFull,
            Self::ConnectionFull | Self::ConnectionBorrowBlocked => QuotaError::ConnectionFull,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TryEnqueueError {
    Full,
    Closed,
}

#[derive(Debug)]
pub(crate) enum TryEnqueueOwnedError {
    Full(Bytes),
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

/// Waiter-tracked `Notify` with a monotonic release epoch for bounded
/// one-by-one relay wakeups (eliminates thundering herd while preventing
/// head-of-line starvation when a large waiter cannot fit a small release).
struct FairNotify {
    waiters: AtomicUsize,
    epoch: AtomicU64,
    notify: Notify,
}

#[repr(align(64))]
struct AlignedFairNotify(FairNotify);

impl FairNotify {
    fn new() -> Self {
        Self {
            waiters: AtomicUsize::new(0),
            epoch: AtomicU64::new(0),
            notify: Notify::new(),
        }
    }

    #[inline(always)]
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    #[inline(always)]
    fn notify_release(&self) {
        // Dekker pairing: caller must have already published the quota release
        // followed by a `SeqCst` fence (or RMW) before loading `waiters`.
        if self.waiters.load(Ordering::Acquire) > 0 {
            self.epoch.fetch_add(1, Ordering::Release);
            self.notify.notify_one();
        }
    }

    #[inline(always)]
    fn relay_one(&self) {
        if self.waiters.load(Ordering::Acquire) > 1 {
            self.notify.notify_one();
        }
    }
}

/// Shared response-byte budget for one server instance.
///
/// Uses lock-free atomics for global and per-connection byte accounting so
/// concurrent readers/writers never serialize on a global mutex on the hot path.
/// Waiters are partitioned by condition:
/// - `global_notify` wakes `GlobalFull` waiters one-by-one with bounded relay.
/// - Per-connection `ConnectionQuota::notify` wakes only waiters of that connection.
/// - `borrow_notify` wakes connections blocked at `base_limit` when global usage
///   drops below the 75% borrow threshold.
pub(crate) struct ResponseQuota {
    base_limit: usize,
    hard_limit: usize,
    global_limit: usize,
    threshold: usize,
    global_used: AlignedAtomic,
    global_notify: AlignedFairNotify,
    borrow_waiters: AlignedAtomic,
    borrow_notify: Notify,
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl<'a> WaiterGuard<'a> {
    #[inline(always)]
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for WaiterGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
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
            global_notify: AlignedFairNotify(FairNotify::new()),
            borrow_waiters: AlignedAtomic(AtomicUsize::new(0)),
            borrow_notify: Notify::new(),
        })
    }

    pub(crate) fn connection_state(self: &Arc<Self>, last_active: u64) -> Arc<ConnectionQuota> {
        Arc::new(ConnectionQuota {
            quota: self.clone(),
            used: AtomicUsize::new(0),
            frames: AtomicUsize::new(0),
            last_active: AtomicU64::new(last_active),
            closed: std::sync::atomic::AtomicBool::new(false),
            closed_notify: Notify::new(),
            notify: FairNotify::new(),
            #[cfg(test)]
            wake_count: AtomicUsize::new(0),
        })
    }

    #[cfg(test)]
    pub(crate) fn global_used(&self) -> usize {
        self.global_used.0.load(Ordering::SeqCst)
    }

    #[inline(always)]
    fn try_reserve(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
    ) -> Result<ResponseByteGuard, QuotaError> {
        self.try_reserve_inner(conn, bytes, false)
            .map_err(ReserveFailure::into_quota_error)
    }

    #[inline(always)]
    fn try_reserve_batched(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
    ) -> Result<ResponseByteGuard, QuotaError> {
        self.try_reserve_inner(conn, bytes, true)
            .map_err(ReserveFailure::into_quota_error)
    }

    #[inline(always)]
    fn notify_global_drop(&self, prev_global: usize, next_global: usize) {
        // Caller has already issued `fence(Ordering::SeqCst)` after updating
        // `global_used`, establishing the Dekker pair with `WaiterGuard::enter`
        // + `try_reserve_inner` so waiters cannot be missed.
        if prev_global >= self.threshold
            && next_global < self.threshold
            && self.borrow_waiters.0.load(Ordering::Acquire) > 0
        {
            self.borrow_notify.notify_waiters();
        }
        self.global_notify.0.notify_release();
    }

    #[inline(always)]
    fn rollback_global(&self, bytes: usize) {
        let prev_global = self.global_used.0.fetch_sub(bytes, Ordering::AcqRel);
        let next_global = prev_global.saturating_sub(bytes);
        fence(Ordering::SeqCst);
        self.notify_global_drop(prev_global, next_global);
    }

    #[inline(always)]
    fn try_reserve_inner(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        batched: bool,
    ) -> Result<ResponseByteGuard, ReserveFailure> {
        let prev_global =
            match self
                .global_used
                .0
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    cur.checked_add(bytes)
                        .filter(|&next| next <= self.global_limit)
                }) {
                Ok(prev) => prev,
                Err(_) => return Err(ReserveFailure::GlobalFull),
            };
        let next_global = prev_global + bytes;

        let below_threshold = prev_global < self.threshold;
        let allowed = if below_threshold {
            self.hard_limit
        } else {
            self.base_limit
        };

        let prev_conn = match conn
            .used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                let next = cur.checked_add(bytes)?;
                let single_frame = cur == 0 && bytes > allowed;
                (single_frame || next <= allowed).then_some(next)
            }) {
            Ok(prev) => prev,
            Err(cur) => {
                self.rollback_global(bytes);
                let fits_hard = cur
                    .checked_add(bytes)
                    .is_some_and(|next| next <= self.hard_limit);
                let failure = if !below_threshold && self.base_limit < self.hard_limit && fits_hard
                {
                    ReserveFailure::ConnectionBorrowBlocked
                } else {
                    ReserveFailure::ConnectionFull
                };
                return Err(failure);
            },
        };
        let next_conn = prev_conn + bytes;

        self.record_watermark(conn, next_global, next_conn, batched);
        Ok(ResponseByteGuard {
            conn: conn.clone(),
            bytes,
        })
    }

    #[inline(always)]
    fn record_watermark(
        &self,
        conn: &ConnectionQuota,
        next_global: usize,
        next_conn: usize,
        batched: bool,
    ) {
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
        let prev_global = self.global_used.0.fetch_sub(total_bytes, Ordering::AcqRel);
        let next_global = prev_global.saturating_sub(total_bytes);
        // Single full barrier after both `conn.used` and `global_used` releases so any
        // waiter that ran `WaiterGuard::enter` + `fence(SeqCst)` + `try_reserve_inner`
        // either observes our decremented usage or has its waiter count observed below.
        fence(Ordering::SeqCst);
        conn.notify.notify_release();
        self.notify_global_drop(prev_global, next_global);
    }

    #[inline(always)]
    fn relay_global_if_capacity(&self) {
        if self.global_used.0.load(Ordering::Relaxed) < self.global_limit {
            self.global_notify.0.relay_one();
        }
    }

    async fn wait_global_step(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        epoch_seen: &mut u64,
        last_error: &mut QuotaError,
    ) -> Result<ResponseByteGuard, ReserveFailure> {
        let _w = WaiterGuard::enter(&self.global_notify.0.waiters);
        let notified = self.global_notify.0.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        // Establish Dekker ordering with `release_batch` / `rollback_global`:
        // `waiters` increment + `notified.enable()` must be globally visible
        // before `try_reserve_inner` loads `global_used`.
        fence(Ordering::SeqCst);
        match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => {
                self.relay_global_if_capacity();
                return Ok(guard);
            },
            Err(ReserveFailure::GlobalFull) => *last_error = QuotaError::GlobalFull,
            Err(other) => {
                *last_error = other.into_quota_error();
                return Err(other);
            },
        }
        notified.await;
        #[cfg(test)]
        conn.wake_count.fetch_add(1, Ordering::Relaxed);
        let cur_epoch = self.global_notify.0.epoch();
        match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => {
                self.relay_global_if_capacity();
                Ok(guard)
            },
            Err(ReserveFailure::GlobalFull) => {
                *last_error = QuotaError::GlobalFull;
                if cur_epoch != *epoch_seen {
                    *epoch_seen = cur_epoch;
                    self.relay_global_if_capacity();
                }
                Err(ReserveFailure::GlobalFull)
            },
            Err(other) => {
                self.relay_global_if_capacity();
                *last_error = other.into_quota_error();
                Err(other)
            },
        }
    }

    async fn wait_conn_step(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        epoch_seen: &mut u64,
        last_error: &mut QuotaError,
    ) -> Result<ResponseByteGuard, ReserveFailure> {
        let _w = WaiterGuard::enter(&conn.notify.waiters);
        let notified = conn.notify.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        fence(Ordering::SeqCst);
        match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => {
                conn.notify.relay_one();
                return Ok(guard);
            },
            Err(ReserveFailure::ConnectionFull) => *last_error = QuotaError::ConnectionFull,
            Err(other) => {
                *last_error = other.into_quota_error();
                return Err(other);
            },
        }
        notified.await;
        #[cfg(test)]
        conn.wake_count.fetch_add(1, Ordering::Relaxed);
        let cur_epoch = conn.notify.epoch();
        match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => {
                conn.notify.relay_one();
                Ok(guard)
            },
            Err(ReserveFailure::ConnectionFull) => {
                *last_error = QuotaError::ConnectionFull;
                if cur_epoch != *epoch_seen {
                    *epoch_seen = cur_epoch;
                    conn.notify.relay_one();
                }
                Err(ReserveFailure::ConnectionFull)
            },
            Err(other) => {
                conn.notify.relay_one();
                *last_error = other.into_quota_error();
                Err(other)
            },
        }
    }

    async fn wait_borrow_step(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        epoch_seen: &mut u64,
        last_error: &mut QuotaError,
    ) -> Result<ResponseByteGuard, ReserveFailure> {
        let _cw = WaiterGuard::enter(&conn.notify.waiters);
        let _bw = WaiterGuard::enter(&self.borrow_waiters.0);
        let conn_notified = conn.notify.notify.notified();
        let borrow_notified = self.borrow_notify.notified();
        tokio::pin!(conn_notified);
        tokio::pin!(borrow_notified);
        conn_notified.as_mut().enable();
        borrow_notified.as_mut().enable();
        fence(Ordering::SeqCst);
        match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => {
                conn.notify.relay_one();
                return Ok(guard);
            },
            Err(ReserveFailure::ConnectionBorrowBlocked) => {
                *last_error = QuotaError::ConnectionFull;
            },
            Err(other) => {
                *last_error = other.into_quota_error();
                return Err(other);
            },
        }
        let woken_by_conn = tokio::select! {
            _ = &mut conn_notified => true,
            _ = &mut borrow_notified => false,
        };
        #[cfg(test)]
        conn.wake_count.fetch_add(1, Ordering::Relaxed);
        let cur_epoch = conn.notify.epoch();
        match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => {
                if woken_by_conn {
                    conn.notify.relay_one();
                }
                Ok(guard)
            },
            Err(ReserveFailure::ConnectionBorrowBlocked) => {
                *last_error = QuotaError::ConnectionFull;
                if woken_by_conn && cur_epoch != *epoch_seen {
                    *epoch_seen = cur_epoch;
                    conn.notify.relay_one();
                }
                Err(ReserveFailure::ConnectionBorrowBlocked)
            },
            Err(other) => {
                if woken_by_conn {
                    conn.notify.relay_one();
                }
                *last_error = other.into_quota_error();
                Err(other)
            },
        }
    }

    pub(crate) async fn acquire(
        self: &Arc<Self>,
        conn: &Arc<ConnectionQuota>,
        bytes: usize,
        timeout: Option<Duration>,
        last_active: &AtomicU64,
    ) -> Result<ResponseByteGuard, QuotaError> {
        let initial = match self.try_reserve_inner(conn, bytes, false) {
            Ok(guard) => return Ok(guard),
            Err(failure) => failure,
        };
        METRICS.messages.backpressure_wait_total.inc();
        let started = Instant::now();
        let deadline = timeout.map(|duration| started + duration);
        let mut last_error = initial.into_quota_error();
        let result = wait_with_heartbeat(
            async {
                let mut failure = initial;
                let mut global_epoch_seen = 0u64;
                let mut conn_epoch_seen = 0u64;
                loop {
                    let step = match failure {
                        ReserveFailure::GlobalFull => {
                            self.wait_global_step(
                                conn,
                                bytes,
                                &mut global_epoch_seen,
                                &mut last_error,
                            )
                            .await
                        },
                        ReserveFailure::ConnectionFull => {
                            self.wait_conn_step(conn, bytes, &mut conn_epoch_seen, &mut last_error)
                                .await
                        },
                        ReserveFailure::ConnectionBorrowBlocked => {
                            self.wait_borrow_step(
                                conn,
                                bytes,
                                &mut conn_epoch_seen,
                                &mut last_error,
                            )
                            .await
                        },
                    };
                    match step {
                        Ok(guard) => return Ok(guard),
                        Err(next) => failure = next,
                    }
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
    last_active: AtomicU64,
    closed: std::sync::atomic::AtomicBool,
    closed_notify: Notify,
    notify: FairNotify,
    #[cfg(test)]
    wake_count: AtomicUsize,
}

impl ConnectionQuota {
    #[inline(always)]
    pub(crate) fn quota(&self) -> &Arc<ResponseQuota> {
        &self.quota
    }

    #[inline(always)]
    pub(crate) fn last_active(&self) -> &AtomicU64 {
        &self.last_active
    }

    #[inline(always)]
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub(crate) fn mark_closed(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.closed_notify.notify_waiters();
        }
    }

    #[inline(always)]
    pub(crate) fn closed_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.closed_notify.notified()
    }

    pub(crate) async fn wait_closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            if self.is_closed() {
                return;
            }
            notified.await;
        }
    }
}

#[cfg(test)]
impl ConnectionQuota {
    pub(crate) fn wake_count(&self) -> usize {
        self.wake_count.load(Ordering::Relaxed)
    }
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
    pub(crate) tasks: ServerTasks,
}

/// Awaits `future` until it resolves or `deadline` expires, refreshing
/// `last_active` every second via a single reusable `Sleep` timer so
/// heartbeat eviction never drops a waiting connection.
pub(crate) async fn wait_with_heartbeat<F, T>(
    future: F,
    deadline: Option<Instant>,
    last_active: &AtomicU64,
) -> Option<T>
where
    F: std::future::Future<Output = T>,
{
    tokio::pin!(future);
    let now = Instant::now();
    last_active.store(now_millis(), Ordering::Relaxed);
    let mut next_heartbeat = now + HEARTBEAT_INTERVAL;
    let first_wake = deadline.map_or(next_heartbeat, |d| d.min(next_heartbeat));
    let sleep = tokio::time::sleep_until(first_wake);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            biased;
            result = &mut future => return Some(result),
            _ = &mut sleep => {
                let now = Instant::now();
                if let Some(d) = deadline
                    && now >= d
                {
                    return None;
                }
                last_active.store(now_millis(), Ordering::Relaxed);
                next_heartbeat = now + HEARTBEAT_INTERVAL;
                let next_wake = deadline.map_or(next_heartbeat, |d| d.min(next_heartbeat));
                sleep.as_mut().reset(next_wake);
            },
        }
    }
}

impl ResponseTarget {
    pub(crate) fn try_enqueue(&self, bytes: Bytes) -> Result<(), TryEnqueueError> {
        let len = bytes.len();
        self.try_enqueue_inner(len, move || bytes, false)
    }

    pub(crate) fn try_enqueue_batched(&self, bytes: Bytes) -> Result<(), TryEnqueueOwnedError> {
        let len = bytes.len();
        let guard = match self.conn.quota.try_reserve_batched(&self.conn, len) {
            Ok(guard) => guard,
            Err(_) => return Err(TryEnqueueOwnedError::Full(bytes)),
        };
        match self.sender.try_reserve() {
            Ok(permit) => {
                permit.send(LynnUserSignal::SendResponse(ResponseFrame::new(
                    bytes,
                    Some(guard),
                )));
                Ok(())
            },
            Err(TrySendError::Full(())) => Err(TryEnqueueOwnedError::Full(bytes)),
            Err(TrySendError::Closed(())) => Err(TryEnqueueOwnedError::Closed),
        }
    }

    /// Reserves byte quota and a channel slot for `encoded_len` before invoking `encode`.
    pub(crate) fn try_enqueue_with<F>(
        &self,
        encoded_len: usize,
        encode: F,
    ) -> Result<(), TryEnqueueError>
    where
        F: FnOnce() -> Bytes,
    {
        self.try_enqueue_inner(encoded_len, encode, false)
    }

    #[inline(always)]
    fn try_enqueue_inner<F>(
        &self,
        encoded_len: usize,
        encode: F,
        batched: bool,
    ) -> Result<(), TryEnqueueError>
    where
        F: FnOnce() -> Bytes,
    {
        let guard = if batched {
            self.conn.quota.try_reserve_batched(&self.conn, encoded_len)
        } else {
            self.conn.quota.try_reserve(&self.conn, encoded_len)
        }
        .map_err(|_| TryEnqueueError::Full)?;
        match self.sender.try_reserve() {
            Ok(permit) => {
                let bytes = encode();
                debug_assert_eq!(bytes.len(), encoded_len);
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
                self.conn.mark_closed();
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
        let len = bytes.len();
        self.enqueue_wait_with(len, move || bytes, timeout, timeout_action)
            .await
    }

    /// Acquires byte quota and a channel slot for `encoded_len` before invoking `encode`,
    /// avoiding holding extra encoded frame copies on the heap while backpressured.
    pub(crate) async fn enqueue_wait_with<F>(
        &self,
        encoded_len: usize,
        encode: F,
        timeout: Option<Duration>,
        timeout_action: TimeoutAction,
    ) -> EnqueueOutcome
    where
        F: FnOnce() -> Bytes,
    {
        let deadline = timeout.map(|duration| Instant::now() + duration);
        let rem = deadline.map(|d| d.saturating_duration_since(Instant::now()));
        let guard = match self
            .conn
            .quota
            .acquire(&self.conn, encoded_len, rem, self.conn.last_active())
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
                let bytes = encode();
                debug_assert_eq!(bytes.len(), encoded_len);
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
            wait_with_heartbeat(self.sender.reserve(), deadline, self.conn.last_active()).await;
        METRICS
            .messages
            .backpressure_wait_seconds
            .observe(wait_started.elapsed().as_secs_f64());
        match reserved {
            Some(Ok(permit)) => {
                let bytes = encode();
                debug_assert_eq!(bytes.len(), encoded_len);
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
        let guard = match self.conn.quota.try_reserve(&self.conn, bytes.len()) {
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
    use crate::application::server::lynn_user::new_last_active;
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
        Arc<ConnectionQuota>,
    ) {
        let (sender, receiver) = channel(channel_size);
        let conn = quota.connection_state(now_millis());
        let (_owner, tasks) = crate::application::server::server_tasks::ServerTasks::new();
        (
            ResponseTarget {
                sender,
                conn: conn.clone(),
                tasks,
            },
            receiver,
            conn,
        )
    }

    #[tokio::test]
    async fn quota_enforces_base_hard_borrow_and_single_frame_exception() {
        let quota = ResponseQuota::new(100, 200, 1000);
        let first = quota.connection_state(now_millis());
        let guard = quota.try_reserve(&first, 150).expect("within hard limit");
        assert_eq!(
            quota.try_reserve(&first, 100).err().unwrap(),
            QuotaError::ConnectionFull
        );
        drop(guard);

        // Borrowing stops once global usage reaches 75% (750 bytes).
        let holders: Vec<_> = (0..3)
            .map(|_| {
                let conn = quota.connection_state(now_millis());
                (conn.clone(), quota.try_reserve(&conn, 200).expect("borrow"))
            })
            .collect();
        assert!(holders.iter().map(|(_, guard)| guard.bytes).sum::<usize>() == 600);
        let fourth = quota.connection_state(now_millis());
        let guard = quota.try_reserve(&fourth, 200).expect("below threshold");
        let fifth = quota.connection_state(now_millis());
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
        let large = quota.connection_state(now_millis());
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
        let holder = quota.connection_state(now_millis());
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
        assert!(!closed.is_closed());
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
        assert!(closed.is_closed());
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
        assert!(!closed.is_closed());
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

    #[tokio::test]
    async fn unrelated_connection_release_does_not_spuriously_wake_connection_full_waiter() {
        let quota = ResponseQuota::new(100, 200, 1000);
        let conn_a = quota.connection_state(now_millis());
        let (target_b, mut rx_b, _closed_b) = make_target(&quota, 4);
        let held_b = quota
            .try_reserve(&target_b.conn, 200)
            .expect("fill conn B to hard limit");

        let waiter_b = {
            let target_b = target_b.clone();
            tokio::spawn(async move {
                target_b
                    .enqueue_wait(
                        Bytes::from(vec![b'b'; 50]),
                        Some(Duration::from_secs(2)),
                        TimeoutAction::Disconnect,
                    )
                    .await
            })
        };

        // Wait until waiter_b is parked on conn B's notify.
        sleep(Duration::from_millis(20)).await;
        assert!(!waiter_b.is_finished());
        assert_eq!(target_b.conn.wake_count(), 0);

        // Unrelated connection A repeatedly reserves and releases bytes.
        for _ in 0..50 {
            let guard_a = quota.try_reserve(&conn_a, 100).expect("conn A reserve");
            drop(guard_a);
            tokio::task::yield_now().await;
        }
        sleep(Duration::from_millis(20)).await;
        assert!(!waiter_b.is_finished());
        assert_eq!(
            target_b.conn.wake_count(),
            0,
            "unrelated connection A releases must never spuriously wake conn B"
        );

        // Releasing conn B's own bytes wakes waiter_b exactly once.
        drop(held_b);
        assert_eq!(
            timeout(Duration::from_secs(1), waiter_b)
                .await
                .unwrap()
                .unwrap(),
            EnqueueOutcome::Enqueued
        );
        assert_eq!(target_b.conn.wake_count(), 1);
        let frame = match rx_b.recv().await {
            Some(LynnUserSignal::SendResponse(frame)) => frame,
            _ => panic!("expected response frame"),
        };
        assert_eq!(frame.bytes.len(), 50);
        drop(frame);
        assert_eq!(quota.global_used(), 0);
    }

    #[tokio::test]
    async fn borrow_threshold_drop_wakes_connection_full_waiter_without_own_release() {
        const MIB: usize = 1024 * 1024;
        // base = 1 MiB, hard = 4 MiB, global = 12 MiB (75% threshold = 9 MiB).
        let quota = ResponseQuota::new(MIB, 4 * MIB, 12 * MIB);
        let (target_a, mut rx_a, _closed_a) = make_target(&quota, 4);
        let conn_b = quota.connection_state(now_millis());
        let conn_c = quota.connection_state(now_millis());

        // A occupies 1 MiB (base), B occupies 4 MiB, C occupies 4 MiB -> global = 9 MiB (>= 75%).
        let held_a = quota.try_reserve(&target_a.conn, MIB).expect("A base");
        let held_b = quota.try_reserve(&conn_b, 4 * MIB).expect("B hard");
        let held_c = quota.try_reserve(&conn_c, 4 * MIB).expect("C hard");
        assert_eq!(quota.global_used(), 9 * MIB);

        // A tries to send 143 B: blocked at base_limit because global >= 75%.
        let waiter_a = {
            let target_a = target_a.clone();
            tokio::spawn(async move {
                target_a
                    .enqueue_wait(
                        Bytes::from(vec![b'a'; 143]),
                        Some(Duration::from_secs(3)),
                        TimeoutAction::Disconnect,
                    )
                    .await
            })
        };

        sleep(Duration::from_millis(20)).await;
        assert!(!waiter_a.is_finished());

        // Only B releases bytes so global drops below 75%; A releases nothing!
        drop(held_b);
        assert_eq!(
            timeout(Duration::from_millis(500), waiter_a)
                .await
                .expect("A must wake immediately when global drops below 75%")
                .unwrap(),
            EnqueueOutcome::Enqueued
        );

        let frame = match rx_a.recv().await {
            Some(LynnUserSignal::SendResponse(frame)) => frame,
            _ => panic!("expected response frame"),
        };
        assert_eq!(frame.bytes.len(), 143);
        drop(frame);
        drop(held_a);
        drop(held_c);
        assert_eq!(quota.global_used(), 0);
    }

    #[tokio::test]
    async fn large_release_cascades_to_small_waiters_without_hol_starvation() {
        // Part 1: One large release wakes multiple smaller global waiters via relay.
        let quota = ResponseQuota::new(1000, 1000, 1000);
        let holder = quota.connection_state(now_millis());
        let held = quota.try_reserve(&holder, 900).expect("hold 900");

        let mut handles = Vec::new();
        let mut receivers = Vec::new();
        for i in 0..5u8 {
            let (target, rx, _closed) = make_target(&quota, 4);
            receivers.push(rx);
            handles.push(tokio::spawn(async move {
                target
                    .enqueue_wait(
                        Bytes::from(vec![i; 100]),
                        Some(Duration::from_secs(2)),
                        TimeoutAction::Disconnect,
                    )
                    .await
            }));
        }
        sleep(Duration::from_millis(20)).await;
        drop(held);
        for handle in handles {
            assert_eq!(
                timeout(Duration::from_secs(1), handle)
                    .await
                    .unwrap()
                    .unwrap(),
                EnqueueOutcome::Enqueued
            );
        }
        for mut rx in receivers {
            let _ = rx.recv().await;
        }
        assert_eq!(quota.global_used(), 0);

        // Part 2: A large head-of-line waiter must not starve a smaller waiter behind it.
        let h1 = quota.connection_state(now_millis());
        let h2 = quota.connection_state(now_millis());
        let g1 = quota.try_reserve(&h1, 800).expect("hold 800");
        let g2 = quota.try_reserve(&h2, 100).expect("hold 100");

        let (big_target, mut big_rx, _) = make_target(&quota, 4);
        let (small_target, mut small_rx, _) = make_target(&quota, 4);

        let big_waiter = tokio::spawn(async move {
            big_target
                .enqueue_wait(
                    Bytes::from(vec![b'B'; 500]),
                    Some(Duration::from_secs(2)),
                    TimeoutAction::Disconnect,
                )
                .await
        });
        sleep(Duration::from_millis(20)).await;
        let small_waiter = tokio::spawn(async move {
            small_target
                .enqueue_wait(
                    Bytes::from(vec![b'S'; 150]),
                    Some(Duration::from_secs(2)),
                    TimeoutAction::Disconnect,
                )
                .await
        });
        sleep(Duration::from_millis(20)).await;

        // Release 100 B (200 B free): not enough for big (500 B), enough for small (150 B).
        drop(g2);
        assert_eq!(
            timeout(Duration::from_millis(500), small_waiter)
                .await
                .expect("small waiter must not be starved by large HOL waiter")
                .unwrap(),
            EnqueueOutcome::Enqueued
        );
        assert!(!big_waiter.is_finished());

        // Release 800 B: now big waiter succeeds.
        drop(g1);
        assert_eq!(
            timeout(Duration::from_millis(500), big_waiter)
                .await
                .unwrap()
                .unwrap(),
            EnqueueOutcome::Enqueued
        );
        let _ = small_rx.recv().await;
        let _ = big_rx.recv().await;
        assert_eq!(quota.global_used(), 0);
    }

    #[tokio::test]
    async fn enqueue_wait_with_defers_encoding_and_restores_quota_on_cancel_or_timeout() {
        let quota = ResponseQuota::new(100, 200, 200);
        let holder = quota.connection_state(now_millis());
        let held = quota.try_reserve(&holder, 200).expect("fill global");

        let encode_calls = Arc::new(AtomicUsize::new(0));
        let mut cancel_handles = Vec::new();
        let mut timeout_handles = Vec::new();

        for _ in 0..16 {
            let (target, _rx, _) = make_target(&quota, 4);
            let calls = encode_calls.clone();
            cancel_handles.push(tokio::spawn(async move {
                target
                    .enqueue_wait_with(
                        100,
                        move || {
                            calls.fetch_add(1, Ordering::Relaxed);
                            Bytes::from(vec![b'c'; 100])
                        },
                        Some(Duration::from_secs(5)),
                        TimeoutAction::Drop,
                    )
                    .await
            }));
        }
        for _ in 0..16 {
            let (target, _rx, _) = make_target(&quota, 4);
            let calls = encode_calls.clone();
            timeout_handles.push(tokio::spawn(async move {
                target
                    .enqueue_wait_with(
                        100,
                        move || {
                            calls.fetch_add(1, Ordering::Relaxed);
                            Bytes::from(vec![b't'; 100])
                        },
                        Some(Duration::from_millis(30)),
                        TimeoutAction::Drop,
                    )
                    .await
            }));
        }

        sleep(Duration::from_millis(10)).await;
        for h in cancel_handles {
            h.abort();
            let _ = h.await;
        }
        for h in timeout_handles {
            assert_eq!(h.await.unwrap(), EnqueueOutcome::TimedOutDrop);
        }
        assert_eq!(
            encode_calls.load(Ordering::Relaxed),
            0,
            "backpressured waiters must not encode frames before reserving capacity"
        );
        drop(held);
        assert_eq!(quota.global_used(), 0);
        assert_eq!(quota.global_notify.0.waiters.load(Ordering::SeqCst), 0);
        assert_eq!(quota.borrow_waiters.0.load(Ordering::SeqCst), 0);

        // Also verify cancellation while waiting for a full channel slot releases byte quota.
        let (target, mut rx, _) = make_target(&quota, 1);
        target.try_enqueue(Bytes::from(vec![b'1'; 50])).unwrap();
        let calls = encode_calls.clone();
        let ch_waiter = {
            let target = target.clone();
            tokio::spawn(async move {
                target
                    .enqueue_wait_with(
                        50,
                        move || {
                            calls.fetch_add(1, Ordering::Relaxed);
                            Bytes::from(vec![b'2'; 50])
                        },
                        Some(Duration::from_secs(5)),
                        TimeoutAction::Drop,
                    )
                    .await
            })
        };
        sleep(Duration::from_millis(20)).await;
        assert_eq!(quota.global_used(), 100);
        ch_waiter.abort();
        let _ = ch_waiter.await;
        assert_eq!(encode_calls.load(Ordering::Relaxed), 0);
        assert_eq!(quota.global_used(), 50);
        let _ = rx.recv().await;
        assert_eq!(quota.global_used(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_with_heartbeat_single_timer_refreshes_and_times_out_precisely() {
        let last_active = new_last_active();
        last_active.store(0, Ordering::Relaxed);

        // 1. Short deadline (< 1s): times out cleanly at deadline.
        let short_deadline = Some(Instant::now() + Duration::from_millis(200));
        let short =
            wait_with_heartbeat(std::future::pending::<()>(), short_deadline, &last_active).await;
        assert!(short.is_none());
        assert!(last_active.load(Ordering::Relaxed) > 0);

        // 2. Multi-second deadline: refreshes every 1s and returns None at deadline.
        let started = Instant::now();
        let long_deadline = Some(started + Duration::from_millis(2500));
        let long =
            wait_with_heartbeat(std::future::pending::<()>(), long_deadline, &last_active).await;
        assert!(long.is_none());
        assert!(started.elapsed() >= Duration::from_millis(2500));

        // 3. No deadline: completes when future resolves after multiple heartbeats.
        let resolved = wait_with_heartbeat(
            async {
                tokio::time::sleep(Duration::from_millis(2300)).await;
                42usize
            },
            None,
            &last_active,
        )
        .await;
        assert_eq!(resolved, Some(42));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_reserve_and_release_stress_has_zero_lost_wakeups() {
        // Stress all three wait partitions: GlobalFull, ConnectionFull, and ConnectionBorrowBlocked.
        // base = 100, hard = 200, global = 400 (75% borrow threshold = 300).
        let quota = ResponseQuota::new(100, 200, 400);
        let conns: Vec<_> = (0..6)
            .map(|_| quota.connection_state(now_millis()))
            .collect();
        let last_active = new_last_active();

        let mut handles = Vec::new();
        for worker in 0..12usize {
            let quota = quota.clone();
            let conn = conns[worker % conns.len()].clone();
            let last_active = last_active.clone();
            handles.push(tokio::spawn(async move {
                for iter in 0..250usize {
                    let bytes = match (worker + iter) % 3 {
                        0 => 60,
                        1 => 100,
                        _ => 150,
                    };
                    let guard = timeout(
                        Duration::from_secs(3),
                        quota.acquire(&conn, bytes, Some(Duration::from_secs(3)), &last_active),
                    )
                    .await
                    .expect("waiter must not suffer lost wakeup")
                    .expect("reserve must succeed under bounded stress");
                    if iter % 4 == 0 {
                        tokio::task::yield_now().await;
                    }
                    drop(guard);
                }
            }));
        }

        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(quota.global_used(), 0);
        assert_eq!(quota.global_notify.0.waiters.load(Ordering::SeqCst), 0);
        assert_eq!(quota.borrow_waiters.0.load(Ordering::SeqCst), 0);
        for conn in &conns {
            assert_eq!(conn.used.load(Ordering::SeqCst), 0);
            assert_eq!(conn.frames.load(Ordering::Relaxed), 0);
            assert_eq!(conn.notify.waiters.load(Ordering::SeqCst), 0);
        }
    }
}
