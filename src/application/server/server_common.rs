use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    task::{Context, Poll, Waker},
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, SemaphorePermit},
    time::{Instant, interval},
};
use tracing::{error, info, warn};

use crate::application::server::{
    backpressure::{
        Backpressure, BackpressurePolicy, ResponseTarget, TryEnqueueError, TryEnqueueOwnedError,
        wait_with_heartbeat,
    },
    connection_session::ConnectionSession,
    lynn_user::{ClientsStructType, LynnUser, now_millis},
    server_tasks::{RequestWork, ServerTasks},
    session_port::new_session_handle,
};
use crate::domain::handler::handler_system::{
    ClientsContext, ClientsDirectoryRef, ClientsDirectorySource, ParamContext,
};
use crate::domain::handler::request_context::MiddlewareRequest;
use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::input_buf_vo::{InputBufVO, InputBufVOTrait};
use crate::domain::model::session::SessionHandle;
use crate::domain::routing::router::{LynnRouter, Route};
use crate::domain::state::state_registry::StateRegistry;
use crate::infrastructure::connection::connection_limiter::ConnectionPermits;
use crate::infrastructure::metrics::metrics::{
    BatchMetricsGuard, METRICS, observe_message_size_local, observe_processing_duration_batched,
    observe_processing_duration_local,
};
use crate::infrastructure::protocol::big_buf_reader::BigBufReader;
use crate::infrastructure::tcp::io_timeout::with_io_timeout;
use crate::infrastructure::tcp::stream::{LynnStream, TransportReadHalf, split_transport};

#[inline(always)]
pub(super) fn observe_processing_duration_global(secs: f64) {
    METRICS.messages.processing_duration_seconds.observe(secs);
}

#[inline(always)]
pub(super) fn observe_processing_duration_route(secs: f64) {
    observe_processing_duration_batched(secs);
}

struct DurationGuard(std::time::Instant);

impl Drop for DurationGuard {
    #[inline(always)]
    fn drop(&mut self) {
        observe_processing_duration_global(self.0.elapsed().as_secs_f64());
    }
}

/// Thread-local duration guard for synchronous handler fast paths.
///
/// Observes elapsed time into the thread-local `LocalHistogram` on drop
/// (including unwind on handler panic) without calling `start_timer()`,
/// avoiding per-request heap allocations and global CAS contention. If the
/// handler yields `Poll::Pending`, convert via [`Self::into_global`] before
/// spawning so completion observes the global histogram immediately.
struct LocalDurationGuard {
    started: std::time::Instant,
    active: bool,
}

impl LocalDurationGuard {
    #[inline(always)]
    fn start() -> Self {
        Self {
            started: std::time::Instant::now(),
            active: true,
        }
    }

    #[inline(always)]
    fn into_global(mut self) -> DurationGuard {
        self.active = false;
        DurationGuard(self.started)
    }
}

impl Drop for LocalDurationGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.active {
            observe_processing_duration_local(self.started.elapsed().as_secs_f64());
        }
    }
}

#[inline(always)]
pub(super) async fn spawn_check_heart(
    server_check_heart_interval: u64,
    server_check_heart_timeout_time: u64,
    clients: ClientsStructType,
) {
    let mut interval = interval(Duration::from_secs(server_check_heart_interval));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    info!(
        "Server - [check heart] start success!!! with [server_check_heart_interval:{}s] [server_check_heart_timeout_time:{}s]",
        server_check_heart_interval, server_check_heart_timeout_time
    );

    let timeout_ms = server_check_heart_timeout_time.saturating_mul(1000);

    loop {
        interval.tick().await;

        let mut remove_list = Vec::with_capacity(clients.len() / 10);
        let now = now_millis();

        for entry in clients.iter() {
            let last = entry.value().last_active_ms();
            if now.saturating_sub(last) > timeout_ms {
                remove_list.push((*entry.key(), entry.value().connection_quota()));
            }
        }

        for (addr, identity) in remove_list {
            if clients
                .remove_if(&addr, |_, user| {
                    Arc::ptr_eq(&user.connection_quota(), &identity)
                })
                .is_some()
            {
                info!(
                    "Clean up addr:{}, that have not sent messages for a long time",
                    addr
                );
            }
        }

        info!("Server check online socket count:{}", clients.len());
    }
}

pub(crate) async fn check_handler_result(
    mut handler_result: HandlerResult,
    clients: ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    tasks: &ServerTasks,
    backpressure: &Backpressure,
) {
    if !handler_result.get_is_send() {
        return;
    }
    if !handler_result.is_with_mark() {
        handler_result.set_marks(message_header_mark, message_tail_mark);
    }
    let Some(response) = handler_result.get_response_bytes() else {
        return;
    };
    let Some(addrs) = handler_result.addrs_slice() else {
        return;
    };
    if let Some(delay_socket) = send_response(&response, addrs, &clients, backpressure).await {
        tasks.record_failure();
        for addr in delay_socket {
            warn!(
                "Failed to find the client correctly, message sending is invalid , target-addr:{addr}"
            );
        }
    }
}

async fn send_response(
    response: &Bytes,
    addrs: &[SocketAddr],
    clients: &ClientsStructType,
    backpressure: &Backpressure,
) -> Option<Vec<SocketAddr>> {
    let mut delay_socket: Option<Vec<SocketAddr>> = None;
    for socket_addr in addrs {
        let target = clients.get(socket_addr).map(|user| user.response_target());
        if let Some(target) = target {
            let _ = target.enqueue(response.clone(), backpressure).await;
        } else {
            METRICS.messages.dropped_total.inc();
            delay_socket.get_or_insert_with(Vec::new).push(*socket_addr);
        }
    }
    delay_socket
}

const ENCODE_BUF_BYPASS_THRESHOLD: usize = 4096;
const ENCODE_BUF_ALLOC_CAPACITY: usize = 8192;
const ACTIVITY_REFRESH_INTERVAL_MS: u64 = 1_000;

#[inline]
fn maybe_refresh_business_activity(
    last_active: &std::sync::atomic::AtomicU64,
    last_activity_refresh_ms: &mut u64,
) {
    let now = now_millis();
    if now.saturating_sub(*last_activity_refresh_ms) >= ACTIVITY_REFRESH_INTERVAL_MS {
        last_active.store(now, Ordering::Relaxed);
        *last_activity_refresh_ms = now;
    }
}

fn encode_into_response(
    mut result: HandlerResult,
    message_header_mark: u16,
    message_tail_mark: u16,
    encode_buf: &mut BytesMut,
    expect_more_frames: bool,
) -> Option<(Bytes, HandlerResult)> {
    if !result.get_is_send() {
        return None;
    }
    if !result.is_with_mark() {
        result.set_marks(message_header_mark, message_tail_mark);
    }
    if result.addrs_slice().map_or(0, <[SocketAddr]>::len) == 0 {
        return None;
    }
    let frame_len = result.encoded_len()?;
    // Bypass the 8 KiB slab for large frames (> 4 KiB) or isolated single-frame
    // replies when no slab is currently allocated (`capacity() == 0` and no more
    // frames are buffered in this read batch). This eliminates an 8 KiB malloc+free
    // on every ping-pong turn while still amortizing allocations across pipelined
    // multi-frame batches.
    if frame_len > ENCODE_BUF_BYPASS_THRESHOLD
        || (encode_buf.capacity() == 0 && !expect_more_frames)
    {
        let mut exact = BytesMut::with_capacity(frame_len);
        if !result.encode_into(&mut exact) {
            return None;
        }
        return Some((exact.freeze(), result));
    }
    if encode_buf.capacity() < frame_len {
        encode_buf.reserve(ENCODE_BUF_ALLOC_CAPACITY);
    }
    encode_buf.clear();
    if !result.encode_into(encode_buf) {
        return None;
    }
    let response = encode_buf.split().freeze();
    if encode_buf.capacity() == 0 {
        *encode_buf = BytesMut::new();
    }
    Some((response, result))
}

enum InlineEnqueue {
    Done,
    PendingSelf {
        frame: Bytes,
        work: RequestWork,
    },
    PendingMulti {
        frame: Bytes,
        addrs: Vec<SocketAddr>,
        work: RequestWork,
    },
}

/// Immutable server-wide configuration and shared handles passed to every connection.
///
/// Bundling these into a single `Arc<ServerConnectionContext>` replaces ~10 per-connection
/// parameters on `read_connection`, drastically shrinking each connection's resident Future
/// state machine without changing runtime behavior.
pub(crate) struct ServerConnectionContext {
    pub(crate) clients: ClientsStructType,
    pub(crate) lynn_router: Arc<LynnRouter>,
    pub(crate) states: Arc<StateRegistry>,
    pub(crate) task_slots: Arc<Semaphore>,
    pub(crate) tasks: ServerTasks,
    pub(crate) backpressure: Backpressure,
    pub(crate) process_limit: usize,
    pub(crate) read_timeout_secs: u64,
    pub(crate) max_receive_bytes_size: usize,
    pub(crate) message_header_mark: u16,
    pub(crate) message_tail_mark: u16,
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
fn try_finish_inline_sync(
    result: HandlerResult,
    self_addr: SocketAddr,
    self_target: &ResponseTarget,
    ctx: &ServerConnectionContext,
    encode_buf: &mut BytesMut,
    expect_more_frames: bool,
    admission: std::sync::RwLockReadGuard<'_, bool>,
) -> InlineEnqueue {
    let Some((response, result)) = encode_into_response(
        result,
        ctx.message_header_mark,
        ctx.message_tail_mark,
        encode_buf,
        expect_more_frames,
    ) else {
        drop(admission);
        return InlineEnqueue::Done;
    };
    let Some(addrs) = result.addrs_slice() else {
        drop(admission);
        return InlineEnqueue::Done;
    };
    if addrs.len() == 1 && addrs[0] == self_addr {
        match self_target.try_enqueue_batched(response) {
            Ok(()) => {
                drop(admission);
                return InlineEnqueue::Done;
            },
            Err(TryEnqueueOwnedError::Closed) => {
                METRICS.messages.dropped_total.inc();
                ctx.tasks.record_failure();
                drop(admission);
                return InlineEnqueue::Done;
            },
            Err(TryEnqueueOwnedError::Full(response)) => {
                let work = ctx.tasks.request();
                drop(admission);
                return InlineEnqueue::PendingSelf {
                    frame: response,
                    work,
                };
            },
        }
    }
    let work = ctx.tasks.request();
    drop(admission);
    InlineEnqueue::PendingMulti {
        frame: response,
        addrs: addrs.to_vec(),
        work,
    }
}

async fn complete_pending_inline(
    pending: InlineEnqueue,
    self_addr: SocketAddr,
    self_target: &ResponseTarget,
    ctx: &ServerConnectionContext,
    process_permit: OwnedSemaphorePermit,
) {
    match pending {
        InlineEnqueue::Done => drop(process_permit),
        InlineEnqueue::PendingSelf { frame, work } => match ctx.backpressure.policy {
            BackpressurePolicy::Wait => {
                let _ = self_target.enqueue(frame, &ctx.backpressure).await;
                drop(process_permit);
                work.complete();
            },
            BackpressurePolicy::Drop => {
                spawn_pending_send(
                    vec![self_target.clone()],
                    frame,
                    &ctx.tasks,
                    process_permit,
                    work,
                    ctx.backpressure.clone(),
                );
            },
        },
        InlineEnqueue::PendingMulti { frame, addrs, work } => {
            let mut blocked = Vec::new();
            for target_addr in addrs {
                let target = if target_addr == self_addr {
                    Some(self_target.clone())
                } else {
                    ctx.clients
                        .get(&target_addr)
                        .map(|user| user.response_target())
                };
                let Some(target) = target else {
                    METRICS.messages.dropped_total.inc();
                    ctx.tasks.record_failure();
                    warn!(
                        "Failed to find the client correctly, message sending is invalid , target-addr:{target_addr}"
                    );
                    continue;
                };
                match target.try_enqueue(frame.clone()) {
                    Ok(()) => {},
                    Err(TryEnqueueError::Full) => match ctx.backpressure.policy {
                        BackpressurePolicy::Wait => {
                            let _ = target.enqueue(frame.clone(), &ctx.backpressure).await;
                        },
                        BackpressurePolicy::Drop => blocked.push(target),
                    },
                    Err(TryEnqueueError::Closed) => {
                        METRICS.messages.dropped_total.inc();
                        ctx.tasks.record_failure();
                    },
                }
            }
            if blocked.is_empty() {
                drop(process_permit);
                work.complete();
            } else {
                spawn_pending_send(
                    blocked,
                    frame,
                    &ctx.tasks,
                    process_permit,
                    work,
                    ctx.backpressure.clone(),
                );
            }
        },
    }
}

fn spawn_pending_send(
    senders: Vec<ResponseTarget>,
    frame: Bytes,
    tasks: &ServerTasks,
    process_permit: OwnedSemaphorePermit,
    work: RequestWork,
    backpressure: Backpressure,
) {
    tasks.spawn(async move {
        for target in senders {
            let _ = target.enqueue(frame.clone(), &backpressure).await;
        }
        drop(process_permit);
        work.complete();
    });
}

fn spawn_deferred_result<F>(
    fut: F,
    ctx: &Arc<ServerConnectionContext>,
    owned_proc: OwnedSemaphorePermit,
    work: RequestWork,
) where
    F: std::future::Future<Output = crate::Result<HandlerResult>> + Send + 'static,
{
    let ctx = Arc::clone(ctx);
    let tasks = ctx.tasks.clone();
    tasks.spawn(async move {
        let Ok(_task_permit) = Arc::clone(&ctx.task_slots).acquire_owned().await else {
            return;
        };
        match fut.await {
            Ok(result) => {
                check_handler_result(
                    result,
                    ctx.clients.clone(),
                    ctx.message_header_mark,
                    ctx.message_tail_mark,
                    &ctx.tasks,
                    &ctx.backpressure,
                )
                .await;
            },
            Err(error) => {
                METRICS.messages.dropped_total.inc();
                error!("Request middleware failed: {error}");
                ctx.tasks.record_failure();
            },
        }
        drop(owned_proc);
        work.complete();
    });
}

enum PermitAcquisition {
    Acquired(OwnedSemaphorePermit),
    Dropped,
    TimedOut,
}

async fn wait_for_process_permit(
    process_permit: &Arc<Semaphore>,
    backpressure: &Backpressure,
    last_active: &std::sync::atomic::AtomicU64,
    addr: SocketAddr,
) -> PermitAcquisition {
    METRICS.messages.backpressure_wait_total.inc();
    let started = Instant::now();
    let deadline = backpressure.timeout.map(|timeout| started + timeout);
    let res = wait_with_heartbeat(
        process_permit.clone().acquire_owned(),
        deadline,
        last_active,
    )
    .await;
    METRICS
        .messages
        .backpressure_wait_seconds
        .observe(started.elapsed().as_secs_f64());
    match res {
        Some(Ok(permit)) => PermitAcquisition::Acquired(permit),
        Some(Err(_)) => PermitAcquisition::Dropped,
        None => {
            METRICS.messages.dropped_total.inc();
            METRICS.messages.backpressure_timeout_disconnect_total.inc();
            warn!(
                "addr:{} backpressure timeout waiting for process permit",
                addr
            );
            PermitAcquisition::TimedOut
        },
    }
}

enum PendingFrameAction {
    CompleteInline {
        pending: InlineEnqueue,
        owned_proc: OwnedSemaphorePermit,
    },
    WaitProcessPermit {
        method_id: u16,
        input_buf_vo: InputBufVO,
        handler_method: Arc<Route>,
    },
}

enum FrameStep {
    Drained,
    InvalidFrame,
    NeedsAsync(PendingFrameAction),
}

enum RouteRef<'a> {
    Borrowed(&'a Arc<Route>),
    Owned(Arc<Route>),
}

impl RouteRef<'_> {
    #[inline(always)]
    fn as_route(&self) -> &Route {
        match self {
            Self::Borrowed(r) => r,
            Self::Owned(r) => r,
        }
    }

    #[inline(always)]
    fn as_arc(&self) -> &Arc<Route> {
        match self {
            Self::Borrowed(r) => r,
            Self::Owned(r) => r,
        }
    }

    #[inline(always)]
    fn into_arc(self) -> Arc<Route> {
        match self {
            Self::Borrowed(r) => Arc::clone(r),
            Self::Owned(r) => r,
        }
    }
}

/// Process permit held during synchronous frame dispatch.
///
/// The fast path borrows a `SemaphorePermit<'_>` (avoiding `Arc::clone` / `Arc::drop`
/// atomic refcount churn on every request). Only when execution escapes into an async
/// continuation (`Pending` handler or backpressured enqueue) is it promoted to an
/// `OwnedSemaphorePermit` with zero permit leakage.
enum SyncProcessPermit<'a> {
    Borrowed {
        permit: SemaphorePermit<'a>,
        semaphore: &'a Arc<Semaphore>,
    },
    Owned(OwnedSemaphorePermit),
}

impl<'a> SyncProcessPermit<'a> {
    /// Returns the underlying borrowed permit for reuse within the same synchronous batch,
    /// or drops an owned permit immediately.
    #[inline(always)]
    fn into_reusable(self) -> Option<SemaphorePermit<'a>> {
        match self {
            Self::Borrowed { permit, .. } => Some(permit),
            Self::Owned(owned) => {
                drop(owned);
                None
            },
        }
    }

    /// Transfers the held permit slot into an `'static` `OwnedSemaphorePermit` without
    /// changing total available permits.
    #[inline]
    fn into_owned(self) -> OwnedSemaphorePermit {
        match self {
            Self::Owned(owned) => owned,
            Self::Borrowed { permit, semaphore } => {
                // Try acquiring a second permit first while holding `permit` so net
                // held permits never drop to 0 if another waiter exists; drop `permit`
                // immediately after so total held stays 1.
                if let Ok(owned) = Arc::clone(semaphore).try_acquire_owned() {
                    drop(permit);
                    return owned;
                }
                // Last remaining permit in the semaphore: `read_connection` is the sole
                // task calling `acquire` on `process_permit` while `read` is active, so
                // dropping `permit` makes that exact permit immediately available.
                drop(permit);
                Arc::clone(semaphore)
                    .try_acquire_owned()
                    .expect("sole reader holds the only active waiter on process_permit")
            },
        }
    }
}

enum SyncDispatchOutcome<'a> {
    Done(Option<SemaphorePermit<'a>>),
    CompleteInline {
        pending: InlineEnqueue,
        owned_proc: OwnedSemaphorePermit,
    },
    Spawned,
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
fn dispatch_with_permit_sync<'a>(
    addr: SocketAddr,
    method_id: u16,
    input_buf_vo: InputBufVO,
    proc_permit: SyncProcessPermit<'a>,
    self_target: &ResponseTarget,
    handler_method: RouteRef<'_>,
    ctx: &Arc<ServerConnectionContext>,
    session: &SessionHandle,
    encode_buf: &mut BytesMut,
    expect_more_frames: bool,
) -> SyncDispatchOutcome<'a> {
    let Some(admission) = ctx.tasks.try_admit() else {
        return SyncDispatchOutcome::Done(None);
    };

    if !handler_method.as_route().has_middleware() {
        let param_ctx = ParamContext {
            input_buf_vo: &input_buf_vo,
            clients: Some(&ctx.clients as &dyn ClientsDirectorySource),
            states: &ctx.states,
            method_id,
            peer_addr: addr,
            session,
            request_context: None,
        };
        let poll_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let guard = LocalDurationGuard::start();
            let mut fut = handler_method.as_route().start_handler(&param_ctx);
            let mut cx = Context::from_waker(Waker::noop());
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(result) => {
                    drop(guard);
                    Ok(result)
                },
                Poll::Pending => Err((guard.into_global(), fut)),
            }
        }));
        return match poll_result {
            Ok(Ok(result)) => {
                let pending = try_finish_inline_sync(
                    result,
                    addr,
                    self_target,
                    ctx,
                    encode_buf,
                    expect_more_frames,
                    admission,
                );
                if matches!(pending, InlineEnqueue::Done) {
                    SyncDispatchOutcome::Done(proc_permit.into_reusable())
                } else {
                    SyncDispatchOutcome::CompleteInline {
                        pending,
                        owned_proc: proc_permit.into_owned(),
                    }
                }
            },
            Ok(Err((guard, fut))) => {
                let work = ctx.tasks.request();
                drop(admission);
                spawn_deferred_result(
                    async move {
                        let res = fut.await;
                        drop(guard);
                        Ok(res)
                    },
                    ctx,
                    proc_permit.into_owned(),
                    work,
                );
                SyncDispatchOutcome::Spawned
            },
            Err(_) => {
                error!("Handler task panicked on initial poll");
                ctx.tasks.record_failure();
                SyncDispatchOutcome::Done(None)
            },
        };
    }

    let route_arc = handler_method.as_arc();
    let clients_context = if route_arc.needs_clients() {
        ClientsContext::new(Arc::clone(&ctx.clients) as ClientsDirectoryRef)
    } else {
        ClientsContext::new_none()
    };
    let request = MiddlewareRequest::from_parts(
        input_buf_vo,
        clients_context,
        ctx.states.clone(),
        method_id,
        addr,
        session.clone(),
    );
    let mut fut = route_arc.start_middleware(request);
    let poll_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut cx = Context::from_waker(Waker::noop());
        fut.as_mut().poll(&mut cx)
    }));
    match poll_result {
        Ok(Poll::Ready(Ok(result))) => {
            let pending = try_finish_inline_sync(
                result,
                addr,
                self_target,
                ctx,
                encode_buf,
                expect_more_frames,
                admission,
            );
            if matches!(pending, InlineEnqueue::Done) {
                SyncDispatchOutcome::Done(proc_permit.into_reusable())
            } else {
                SyncDispatchOutcome::CompleteInline {
                    pending,
                    owned_proc: proc_permit.into_owned(),
                }
            }
        },
        Ok(Poll::Ready(Err(error))) => {
            METRICS.messages.dropped_total.inc();
            error!("Request middleware failed: {error}");
            ctx.tasks.record_failure();
            SyncDispatchOutcome::Done(proc_permit.into_reusable())
        },
        Err(_) => {
            error!("Handler task panicked on initial poll");
            ctx.tasks.record_failure();
            SyncDispatchOutcome::Done(None)
        },
        Ok(Poll::Pending) => {
            let work = ctx.tasks.request();
            drop(admission);
            spawn_deferred_result(fut, ctx, proc_permit.into_owned(), work);
            SyncDispatchOutcome::Spawned
        },
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
fn drain_ready_frames(
    big_buf: &mut BigBufReader,
    received_in_chunk: &mut u64,
    addr: SocketAddr,
    process_permit: &Arc<Semaphore>,
    self_target: &ResponseTarget,
    ctx: &Arc<ServerConnectionContext>,
    session: &SessionHandle,
    encode_buf: &mut BytesMut,
    last_communicate_time: &std::sync::atomic::AtomicU64,
    last_activity_refresh_ms: &mut u64,
) -> FrameStep {
    let _metrics_guard = BatchMetricsGuard::new();
    let mut saw_business_frame = false;
    // Amortize `process_permit` acquire/release across consecutive synchronous
    // inline frames in the same read batch; dropped automatically on return.
    let mut cached_permit: Option<SemaphorePermit<'_>> = None;
    let step = loop {
        let payload = match big_buf.next_frame() {
            Ok(Some(payload)) => payload,
            Ok(None) => break FrameStep::Drained,
            Err(error) => {
                METRICS.messages.invalid_total.inc();
                warn!("Invalid frame from {addr}: {error}");
                ctx.tasks.record_failure();
                break FrameStep::InvalidFrame;
            },
        };
        *received_in_chunk += 1;
        observe_message_size_local((payload.len() + 12) as f64);
        let mut input_buf_vo = InputBufVO::new(payload, addr);
        if let Some(constructor_id) = input_buf_vo.get_constructor_id() {
            match constructor_id {
                2 => {
                    let now = now_millis();
                    last_communicate_time.store(now, Ordering::Relaxed);
                    *last_activity_refresh_ms = now;
                },
                1 => {
                    if let Some(method_id) = input_buf_vo.get_method_id() {
                        saw_business_frame = true;
                        let route = if ctx.lynn_router.is_frozen() {
                            ctx.lynn_router
                                .get_frozen_ref(method_id)
                                .map(RouteRef::Borrowed)
                        } else {
                            ctx.lynn_router
                                .get_handler_by_method_id(&method_id)
                                .map(RouteRef::Owned)
                        };
                        if let Some(handler_method) = route {
                            let permit = match cached_permit.take() {
                                Some(permit) => permit,
                                None => match process_permit.try_acquire() {
                                    Ok(permit) => permit,
                                    Err(_) => match ctx.backpressure.policy {
                                        BackpressurePolicy::Drop => {
                                            METRICS.messages.dropped_total.inc();
                                            warn!("addr:{} PROCESS_PERMIT_SIZE is full", addr);
                                            continue;
                                        },
                                        BackpressurePolicy::Wait => {
                                            break FrameStep::NeedsAsync(
                                                PendingFrameAction::WaitProcessPermit {
                                                    method_id,
                                                    input_buf_vo,
                                                    handler_method: handler_method.into_arc(),
                                                },
                                            );
                                        },
                                    },
                                },
                            };
                            let proc_permit = SyncProcessPermit::Borrowed {
                                permit,
                                semaphore: process_permit,
                            };
                            match dispatch_with_permit_sync(
                                addr,
                                method_id,
                                input_buf_vo,
                                proc_permit,
                                self_target,
                                handler_method,
                                ctx,
                                session,
                                encode_buf,
                                big_buf.has_buffered_data(),
                            ) {
                                SyncDispatchOutcome::Done(reusable) => {
                                    cached_permit = reusable;
                                },
                                SyncDispatchOutcome::Spawned => {},
                                SyncDispatchOutcome::CompleteInline {
                                    pending,
                                    owned_proc,
                                } => {
                                    break FrameStep::NeedsAsync(
                                        PendingFrameAction::CompleteInline {
                                            pending,
                                            owned_proc,
                                        },
                                    );
                                },
                            }
                        } else {
                            METRICS.messages.dropped_total.inc();
                            warn!("router_map_async no method match,{}", method_id);
                        }
                    } else {
                        METRICS.messages.dropped_total.inc();
                        warn!("router_map_async input_buf_vo no method_id");
                    }
                },
                _ => {
                    METRICS.messages.dropped_total.inc();
                    warn!("Unknown constructor_id: {}", constructor_id);
                },
            }
        }
    };
    if saw_business_frame {
        maybe_refresh_business_activity(last_communicate_time, last_activity_refresh_ms);
    }
    step
}

pub(crate) async fn add_client(
    clients: ClientsStructType,
    stream: LynnStream,
    addr: SocketAddr,
    mut permit: ConnectionPermits,
    write_timeout_secs: u64,
    system_channel_size: usize,
    tasks: ServerTasks,
    marks: (u16, u16),
    backpressure: &Backpressure,
) -> Option<(TransportReadHalf, ResponseTarget, ConnectionSession)> {
    let admission = tasks.try_admit()?;
    if let Some(observation) = &mut permit.observation {
        observation.established = true;
    }
    let (read_half, write_half, observer) = split_transport(stream, tasks.connection());
    let (lynn_user, writer) = LynnUser::new(
        write_half,
        write_timeout_secs,
        system_channel_size,
        tasks.clone(),
        backpressure,
    );
    let self_target = lynn_user.response_target();
    let conn = lynn_user.connection_quota();
    let handle = new_session_handle(&lynn_user, observer, tasks.clone(), marks);
    clients.insert(addr, lynn_user);
    drop(admission);
    Some((
        read_half,
        self_target,
        ConnectionSession {
            handle,
            writer,
            clients,
            addr,
            conn,
            permit,
            tasks,
        },
    ))
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
async fn handle_wait_process_permit(
    addr: SocketAddr,
    method_id: u16,
    input_buf_vo: InputBufVO,
    handler_method: Arc<Route>,
    process_permit: &Arc<Semaphore>,
    self_target: &ResponseTarget,
    ctx: &Arc<ServerConnectionContext>,
    session_handle: &SessionHandle,
    encode_buf: &mut BytesMut,
    last_communicate_time: &std::sync::atomic::AtomicU64,
) -> bool {
    let owned_proc = match wait_for_process_permit(
        process_permit,
        &ctx.backpressure,
        last_communicate_time,
        addr,
    )
    .await
    {
        PermitAcquisition::Acquired(permit) => permit,
        PermitAcquisition::Dropped => return true,
        PermitAcquisition::TimedOut => {
            ctx.tasks.record_failure();
            return false;
        },
    };
    let pending = {
        let _metrics_guard = BatchMetricsGuard::new();
        match dispatch_with_permit_sync(
            addr,
            method_id,
            input_buf_vo,
            SyncProcessPermit::Owned(owned_proc),
            self_target,
            RouteRef::Owned(handler_method),
            ctx,
            session_handle,
            encode_buf,
            false,
        ) {
            SyncDispatchOutcome::CompleteInline {
                pending,
                owned_proc,
            } => Some((pending, owned_proc)),
            SyncDispatchOutcome::Done(_) | SyncDispatchOutcome::Spawned => None,
        }
    };
    if let Some((pending, owned_proc)) = pending {
        complete_pending_inline(pending, addr, self_target, ctx, owned_proc).await;
    }
    true
}

async fn finish_and_close_connection(
    session: &mut ConnectionSession,
    tasks: &ServerTasks,
    process_permit: Arc<Semaphore>,
    process_limit: usize,
) {
    let drain = ConnectionSession::finish_requests(process_permit, process_limit);
    let conn = session.conn.clone();
    let drained = tokio::select! {
        biased;
        _ = tasks.draining() => true,
        _ = drain => true,
        _ = &mut session.writer => { tasks.record_failure(); false },
        _ = conn.wait_closed() => { tasks.record_failure(); false },
    };
    if drained {
        session.close_writer().await;
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_and_maybe_handle(
    big_buf: &mut BigBufReader,
    received_in_chunk: &mut u64,
    session: &ConnectionSession,
    process_permit: &Arc<Semaphore>,
    self_target: &ResponseTarget,
    ctx: &Arc<ServerConnectionContext>,
    encode_buf: &mut BytesMut,
    last_activity_refresh_ms: &mut u64,
) -> FrameStep {
    drain_ready_frames(
        big_buf,
        received_in_chunk,
        session.addr,
        process_permit,
        self_target,
        ctx,
        &session.handle,
        encode_buf,
        session.conn.last_active(),
        last_activity_refresh_ms,
    )
}

pub(crate) async fn read_connection(
    mut read_half: TransportReadHalf,
    self_target: ResponseTarget,
    process_permit: Arc<Semaphore>,
    ctx: Arc<ServerConnectionContext>,
    mut session: ConnectionSession,
) {
    let mut big_buf = BigBufReader::with_max_receive_bytes_size(
        ctx.message_header_mark,
        ctx.message_tail_mark,
        ctx.max_receive_bytes_size,
    );
    let mut encode_buf = BytesMut::new();
    let mut last_activity_refresh_ms = session.conn.last_active().load(Ordering::Relaxed);

    let graceful = 'read_loop: loop {
        let result = {
            let mut read_io = std::pin::pin!(with_io_timeout(
                ctx.read_timeout_secs,
                big_buf.read_from_with_on_idle(&mut read_half, || {
                    encode_buf = BytesMut::new();
                }),
            ));
            let mut draining_notified = std::pin::pin!(ctx.tasks.draining_notified());
            let mut closed_notified = std::pin::pin!(session.conn.closed_notified());
            let mut writer_done = false;
            let race = std::future::poll_fn(|cx| {
                // Register notify waiters before checking the flags so no wake can be lost.
                let draining_ready = draining_notified.as_mut().poll(cx).is_ready();
                if draining_ready || ctx.tasks.is_draining() {
                    return Poll::Ready(None);
                }
                if let Poll::Ready(res) = read_io.as_mut().poll(cx) {
                    return Poll::Ready(Some(res));
                }
                if std::pin::Pin::new(&mut session.writer).poll(cx).is_ready() {
                    writer_done = true;
                    return Poll::Ready(None);
                }
                let closed_ready = closed_notified.as_mut().poll(cx).is_ready();
                if closed_ready || session.conn.is_closed() {
                    writer_done = true;
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await;
            match race {
                Some(res) => res,
                None if writer_done => {
                    ctx.tasks.record_failure();
                    break 'read_loop false;
                },
                None => break 'read_loop true,
            }
        };
        match result {
            Ok(0) => break true,
            Ok(_) => {
                let mut received_in_chunk = 0u64;
                loop {
                    match drain_and_maybe_handle(
                        &mut big_buf,
                        &mut received_in_chunk,
                        &session,
                        &process_permit,
                        &self_target,
                        &ctx,
                        &mut encode_buf,
                        &mut last_activity_refresh_ms,
                    ) {
                        FrameStep::Drained => break,
                        FrameStep::InvalidFrame => {
                            if received_in_chunk > 0 {
                                METRICS
                                    .messages
                                    .received_total
                                    .inc_by(received_in_chunk as f64);
                            }
                            break 'read_loop false;
                        },
                        FrameStep::NeedsAsync(action) => {
                            let keep_reading = Box::pin(handle_pending_frame_action(
                                action,
                                &mut session,
                                &self_target,
                                &process_permit,
                                &ctx,
                                &mut encode_buf,
                            ))
                            .await;
                            match keep_reading {
                                PendingActionResult::Continue => {},
                                PendingActionResult::Draining => break 'read_loop true,
                                PendingActionResult::Stop => {
                                    if received_in_chunk > 0 {
                                        METRICS
                                            .messages
                                            .received_total
                                            .inc_by(received_in_chunk as f64);
                                    }
                                    break 'read_loop false;
                                },
                            }
                        },
                    }
                }
                if received_in_chunk > 0 {
                    METRICS
                        .messages
                        .received_total
                        .inc_by(received_in_chunk as f64);
                }
            },
            Err(e) => {
                error!("Failed to read from socket: {}", e.to_string());
                ctx.tasks.record_failure();
                break false;
            },
        }
    };
    if !graceful {
        return;
    }
    Box::pin(finish_and_close_connection(
        &mut session,
        &ctx.tasks,
        process_permit,
        ctx.process_limit,
    ))
    .await;
}

enum PendingActionResult {
    Continue,
    Draining,
    Stop,
}

async fn handle_pending_frame_action(
    action: PendingFrameAction,
    session: &mut ConnectionSession,
    self_target: &ResponseTarget,
    process_permit: &Arc<Semaphore>,
    ctx: &Arc<ServerConnectionContext>,
    encode_buf: &mut BytesMut,
) -> PendingActionResult {
    match action {
        PendingFrameAction::CompleteInline {
            pending,
            owned_proc,
        } => {
            let step = complete_pending_inline(pending, session.addr, self_target, ctx, owned_proc);
            let conn = session.conn.clone();
            tokio::select! {
                biased;
                _ = ctx.tasks.draining() => PendingActionResult::Draining,
                () = step => PendingActionResult::Continue,
                _ = &mut session.writer => { ctx.tasks.record_failure(); PendingActionResult::Stop },
                _ = conn.wait_closed() => { ctx.tasks.record_failure(); PendingActionResult::Stop },
            }
        },
        PendingFrameAction::WaitProcessPermit {
            method_id,
            input_buf_vo,
            handler_method,
        } => {
            let step = handle_wait_process_permit(
                session.addr,
                method_id,
                input_buf_vo,
                handler_method,
                process_permit,
                self_target,
                ctx,
                &session.handle,
                encode_buf,
                session.conn.last_active(),
            );
            let conn = session.conn.clone();
            tokio::select! {
                biased;
                _ = ctx.tasks.draining() => PendingActionResult::Draining,
                keep = step => if keep { PendingActionResult::Continue } else { PendingActionResult::Stop },
                _ = &mut session.writer => { ctx.tasks.record_failure(); PendingActionResult::Stop },
                _ = conn.wait_closed() => { ctx.tasks.record_failure(); PendingActionResult::Stop },
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::server::lynn_user::new_last_active;
    use crate::infrastructure::connection::connection_limiter::ConnectionLimiter;
    use dashmap::DashMap;

    #[tokio::test]
    async fn read_connection_future_size_stays_compact() {
        let (_owner, tasks) = ServerTasks::new();
        let addr: SocketAddr = "127.0.0.1:9177".parse().unwrap();
        let clients = Arc::new(DashMap::new());
        let limiter = Arc::new(ConnectionLimiter::new(0, 1));
        let permit = limiter.acquire(addr.ip()).await;
        let (user, writer) = LynnUser::new(
            Box::new(tokio::io::sink()).into(),
            0,
            64,
            tasks.clone(),
            &crate::application::server::backpressure::test_backpressure(),
        );
        let self_target = user.response_target();
        let conn = user.connection_quota();
        clients.insert(addr, user);
        let session = ConnectionSession {
            handle: SessionHandle::closed_for_test(),
            writer,
            clients: clients.clone(),
            addr,
            conn,
            permit: ConnectionPermits {
                per_ip: permit,
                global: None,
                observation: None,
            },
            tasks: tasks.clone(),
        };
        let (read, _peer) = tokio::io::duplex(64);
        let ctx = Arc::new(ServerConnectionContext {
            clients: clients.clone(),
            lynn_router: Arc::new(LynnRouter::new()),
            states: Arc::new(StateRegistry::new()),
            task_slots: Arc::new(Semaphore::new(1)),
            tasks: tasks.clone(),
            backpressure: crate::application::server::backpressure::test_backpressure(),
            process_limit: 1,
            read_timeout_secs: 0,
            max_receive_bytes_size: 16384,
            message_header_mark: 9177,
            message_tail_mark: 7719,
        });
        let fut = read_connection(
            Box::new(read).into(),
            self_target,
            Arc::new(Semaphore::new(1)),
            ctx,
            session,
        );
        let fut_size = std::mem::size_of_val(&fut);
        eprintln!("[GUARD] read_connection_fut={fut_size} B");
        assert!(
            fut_size <= 800,
            "read_connection future size must stay <= 800 B, got {fut_size} B"
        );
        drop(fut);
    }

    #[test]
    fn encode_into_response_bypasses_encode_buf_for_large_frames() {
        let addr: SocketAddr = "127.0.0.1:9177".parse().unwrap();
        let mut encode_buf = BytesMut::new();
        assert_eq!(encode_buf.capacity(), 0);

        // Large response (> 4096 B) bypasses `encode_buf` completely.
        let large_payload = Bytes::from(vec![b'x'; 256 * 1024]);
        let large = HandlerResult::new_with_send(1, large_payload, vec![addr]).unwrap();
        let (encoded_large, _) =
            encode_into_response(large, 9177, 7719, &mut encode_buf, true).unwrap();
        assert_eq!(encoded_large.len(), 256 * 1024 + 15);
        assert_eq!(
            encode_buf.capacity(),
            0,
            "large response must bypass encode_buf without allocating it"
        );

        // Isolated single small response (expect_more_frames == false) also bypasses
        // the 8 KiB slab so ping-pong connections stay at 0 B encode_buf capacity.
        let single_small =
            HandlerResult::new_with_send(1, Bytes::from(vec![b's'; 128]), vec![addr]).unwrap();
        let (encoded_single, _) =
            encode_into_response(single_small, 9177, 7719, &mut encode_buf, false).unwrap();
        assert_eq!(encoded_single.len(), 128 + 15);
        assert_eq!(
            encode_buf.capacity(),
            0,
            "isolated single small response must not allocate the 8 KiB slab"
        );

        // Small response in a pipelined batch (expect_more_frames == true) uses 8 KiB slab amortization.
        let small =
            HandlerResult::new_with_send(1, Bytes::from(vec![b'a'; 128]), vec![addr]).unwrap();
        let (encoded_small, _) =
            encode_into_response(small, 9177, 7719, &mut encode_buf, true).unwrap();
        assert_eq!(encoded_small.len(), 128 + 15);
        assert!(encode_buf.capacity() > 0 && encode_buf.capacity() <= ENCODE_BUF_ALLOC_CAPACITY);
        let cap_after_small = encode_buf.capacity();

        // Another large response after small ones must still not grow `encode_buf`.
        let large2 =
            HandlerResult::new_with_send(2, Bytes::from(vec![b'y'; 8192]), vec![addr]).unwrap();
        let (encoded_large2, _) =
            encode_into_response(large2, 9177, 7719, &mut encode_buf, true).unwrap();
        assert_eq!(encoded_large2.len(), 8192 + 15);
        assert_eq!(encode_buf.capacity(), cap_after_small);
    }

    #[tokio::test]
    async fn business_frame_refreshes_last_active_with_throttle() {
        let addr: SocketAddr = "127.0.0.1:9177".parse().unwrap();
        let (_owner, tasks) = ServerTasks::new();
        let clients = Arc::new(DashMap::new());
        // Seed last_active well behind current monotonic time so the first refresh fires.
        let initial_now = now_millis();
        let stale = initial_now.saturating_sub(ACTIVITY_REFRESH_INTERVAL_MS + 50);
        let last_active = Arc::new(std::sync::atomic::AtomicU64::new(stale));
        let mut last_refresh_ms = stale;
        // Ensure at least ACTIVITY_REFRESH_INTERVAL_MS has elapsed since process epoch if test runs very early.
        if initial_now <= ACTIVITY_REFRESH_INTERVAL_MS {
            tokio::time::sleep(Duration::from_millis(
                ACTIVITY_REFRESH_INTERVAL_MS - initial_now + 20,
            ))
            .await;
        }
        let backpressure = crate::application::server::backpressure::test_backpressure();
        let (user, _writer) = LynnUser::new(
            Box::new(tokio::io::sink()).into(),
            0,
            64,
            tasks.clone(),
            &backpressure,
        );
        let self_target = user.response_target();
        clients.insert(addr, user);

        let mut big_buf = BigBufReader::new(9177, 7719);
        let frame = HandlerResult::new_with_send(1, Bytes::from_static(b"hello"), vec![addr])
            .unwrap()
            .get_response_data()
            .unwrap();
        big_buf.extend_from_slice(&frame).unwrap();

        let ctx = Arc::new(ServerConnectionContext {
            clients: clients.clone(),
            lynn_router: Arc::new(LynnRouter::new()),
            states: Arc::new(StateRegistry::new()),
            task_slots: Arc::new(Semaphore::new(4)),
            tasks: tasks.clone(),
            backpressure: backpressure.clone(),
            process_limit: 4,
            read_timeout_secs: 0,
            max_receive_bytes_size: 16384,
            message_header_mark: 9177,
            message_tail_mark: 7719,
        });
        let mut received = 0u64;
        let mut encode_buf = BytesMut::new();
        let step = drain_ready_frames(
            &mut big_buf,
            &mut received,
            addr,
            &Arc::new(Semaphore::new(4)),
            &self_target,
            &ctx,
            &SessionHandle::closed_for_test(),
            &mut encode_buf,
            &last_active,
            &mut last_refresh_ms,
        );
        assert!(matches!(step, FrameStep::Drained));
        assert_eq!(received, 1);
        let refreshed = last_active.load(Ordering::Relaxed);
        assert!(
            refreshed > stale,
            "valid business frame must refresh last_communicate_time when >= 1s elapsed"
        );
        assert_eq!(last_refresh_ms, refreshed);

        // Immediately receiving another business frame within 1s is throttled (no extra atomic write).
        last_active.store(12345, Ordering::Relaxed);
        big_buf.extend_from_slice(&frame).unwrap();
        let step = drain_ready_frames(
            &mut big_buf,
            &mut received,
            addr,
            &Arc::new(Semaphore::new(4)),
            &self_target,
            &ctx,
            &SessionHandle::closed_for_test(),
            &mut encode_buf,
            &last_active,
            &mut last_refresh_ms,
        );
        assert!(matches!(step, FrameStep::Drained));
        assert_eq!(
            last_active.load(Ordering::Relaxed),
            12345,
            "business activity refresh within 1s window must be throttled"
        );
    }

    #[tokio::test]
    async fn active_business_frames_keep_client_alive_across_heartbeat_check() {
        let addr: SocketAddr = "127.0.0.1:9199".parse().unwrap();
        let (_owner, tasks) = ServerTasks::new();
        let clients = Arc::new(DashMap::new());
        let backpressure = crate::application::server::backpressure::test_backpressure();
        let (user, _writer) = LynnUser::new(
            Box::new(tokio::io::sink()).into(),
            0,
            64,
            tasks.clone(),
            &backpressure,
        );
        let self_target = user.response_target();
        let conn = user.connection_quota();
        let last_active = conn.last_active();
        clients.insert(addr, user);

        // Heartbeat sweep checks every 1s with a 2s timeout.
        let heart_task = tokio::spawn(spawn_check_heart(1, 2, clients.clone()));

        let mut big_buf = BigBufReader::new(9177, 7719);
        let frame = HandlerResult::new_with_send(1, Bytes::from_static(b"work"), vec![addr])
            .unwrap()
            .get_response_data()
            .unwrap();
        let mut last_refresh_ms = last_active.load(Ordering::Relaxed);
        let process_permit = Arc::new(Semaphore::new(4));
        let task_slots = Arc::new(Semaphore::new(4));
        let router = Arc::new(LynnRouter::new());
        let states = Arc::new(StateRegistry::new());
        let session = SessionHandle::closed_for_test();
        let mut encode_buf = BytesMut::new();
        let ctx = Arc::new(ServerConnectionContext {
            clients: clients.clone(),
            lynn_router: router,
            states,
            task_slots,
            tasks: tasks.clone(),
            backpressure: backpressure.clone(),
            process_limit: 4,
            read_timeout_secs: 0,
            max_receive_bytes_size: 16384,
            message_header_mark: 9177,
            message_tail_mark: 7719,
        });

        // Send only business frames (constructor_id == 1), never heartbeat frames, for 3.2s (> 2s timeout).
        for _ in 0..8 {
            tokio::time::sleep(Duration::from_millis(400)).await;
            big_buf.extend_from_slice(&frame).unwrap();
            let mut received = 0u64;
            let step = drain_ready_frames(
                &mut big_buf,
                &mut received,
                addr,
                &process_permit,
                &self_target,
                &ctx,
                &session,
                &mut encode_buf,
                last_active,
                &mut last_refresh_ms,
            );
            assert!(matches!(step, FrameStep::Drained));
        }

        assert!(
            clients.contains_key(&addr),
            "connection actively sending business frames must not be evicted by spawn_check_heart"
        );
        heart_task.abort();
    }

    #[tokio::test]
    async fn sync_process_permit_conserves_permits_across_batch_reuse_panic_and_escape() {
        let addr: SocketAddr = "127.0.0.1:9201".parse().unwrap();
        let (_owner, tasks) = ServerTasks::new();
        let clients = Arc::new(DashMap::new());
        let backpressure = crate::application::server::backpressure::test_backpressure();
        let (user, _writer) = LynnUser::new(
            Box::new(tokio::io::sink()).into(),
            0,
            1, // channel capacity = 1 so the 2nd response triggers InlineEnqueue::PendingSelf
            tasks.clone(),
            &backpressure,
        );
        let self_target = user.response_target();
        let conn = user.connection_quota();
        let last_active = conn.last_active();
        clients.insert(addr, user);

        let router = LynnRouter::new();
        router.add_router(1, |input: InputBufVO| async move {
            input.reply(1, Bytes::from_static(b"ok")).unwrap()
        });
        router.add_router(2, || async {
            panic!("intentional sync handler panic");
        });
        router.freeze(crate::domain::handler::middleware::MiddlewareChain::new());

        let process_permit = Arc::new(Semaphore::new(1));
        let task_slots = Arc::new(Semaphore::new(4));
        let states = Arc::new(StateRegistry::new());
        let session = SessionHandle::closed_for_test();
        let mut encode_buf = BytesMut::new();
        let mut last_refresh_ms = last_active.load(Ordering::Relaxed);
        let ctx = Arc::new(ServerConnectionContext {
            clients: clients.clone(),
            lynn_router: Arc::new(router),
            states,
            task_slots,
            tasks: tasks.clone(),
            backpressure: backpressure.clone(),
            process_limit: 1,
            read_timeout_secs: 0,
            max_receive_bytes_size: 16384,
            message_header_mark: 9177,
            message_tail_mark: 7719,
        });

        let mk_req = |method: u16| {
            HandlerResult::new_with_send(method, Bytes::from_static(b"x"), vec![addr])
                .unwrap()
                .get_response_data()
                .unwrap()
        };

        // 1. Panic frame followed by a normal frame must not leak the single permit.
        let mut big_buf = BigBufReader::new(9177, 7719);
        big_buf.extend_from_slice(&mk_req(2)).unwrap();
        big_buf.extend_from_slice(&mk_req(1)).unwrap();
        let mut received = 0u64;
        let step = drain_ready_frames(
            &mut big_buf,
            &mut received,
            addr,
            &process_permit,
            &self_target,
            &ctx,
            &session,
            &mut encode_buf,
            last_active,
            &mut last_refresh_ms,
        );
        assert!(matches!(step, FrameStep::Drained));
        assert_eq!(received, 2);
        assert_eq!(
            process_permit.available_permits(),
            1,
            "permit must be returned after drain_ready_frames completes"
        );

        // 2. When the single-slot response channel is full, the cached borrowed permit
        //    is promoted into an OwnedSemaphorePermit without exceeding limit = 1.
        big_buf.extend_from_slice(&mk_req(1)).unwrap();
        big_buf.extend_from_slice(&mk_req(1)).unwrap();
        let step = drain_ready_frames(
            &mut big_buf,
            &mut received,
            addr,
            &process_permit,
            &self_target,
            &ctx,
            &session,
            &mut encode_buf,
            last_active,
            &mut last_refresh_ms,
        );
        match step {
            FrameStep::NeedsAsync(PendingFrameAction::CompleteInline {
                pending,
                owned_proc,
            }) => {
                assert!(matches!(pending, InlineEnqueue::PendingSelf { .. }));
                assert_eq!(
                    process_permit.available_permits(),
                    0,
                    "promoted OwnedSemaphorePermit must hold the sole permit"
                );
                drop(owned_proc);
                assert_eq!(
                    process_permit.available_permits(),
                    1,
                    "dropping promoted permit restores exact permit count"
                );
            },
            _ => panic!("expected NeedsAsync(CompleteInline) when response channel is full"),
        }
    }
}
