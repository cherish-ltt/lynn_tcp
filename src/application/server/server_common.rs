use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    task::{Context, Poll, Waker},
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc::Sender},
    time::{Instant, interval},
};
use tracing::{error, info, warn};

use crate::application::server::{
    backpressure::{
        Backpressure, BackpressurePolicy, EnqueueOutcome, ResponseTarget, TryEnqueueError,
    },
    connection_session::ConnectionSession,
    server_tasks::{RequestWork, ServerTasks},
};
use crate::domain::handler::handler_system::{ClientsContext, HandlerContext, ParamContext};
use crate::domain::handler::request_context::RequestContext;
use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::input_buf_vo::{InputBufVO, InputBufVOTrait};
use crate::domain::model::lynn_user::{
    ClientsStruct, ClientsStructType, LastActive, LynnUser, LynnUserSignal, now_millis,
};
use crate::domain::model::session::SessionHandle;
use crate::domain::routing::router::{LynnRouter, Route};
use crate::domain::state::state_registry::StateRegistry;
use crate::infrastructure::connection::connection_limiter::ConnectionPermits;
use crate::infrastructure::metrics::metrics::METRICS;
use crate::infrastructure::protocol::big_buf_reader::BigBufReader;
use crate::infrastructure::tcp::io_timeout::with_io_timeout;
use crate::infrastructure::tcp::stream::{BoxedReadHalf, LynnStream, split_transport};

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
            let last_communicate_time = entry.value().get_last_communicate_time();
            let last = last_communicate_time.load(Ordering::Relaxed);
            if now.saturating_sub(last) > timeout_ms {
                remove_list.push((*entry.key(), last_communicate_time));
            }
        }

        for (addr, identity) in remove_list {
            if clients
                .remove_if(&addr, |_, user| {
                    Arc::ptr_eq(&user.get_last_communicate_time(), &identity)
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

#[inline(always)]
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

#[inline(always)]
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

#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
fn deliver_inline_result(
    mut result: HandlerResult,
    self_addr: SocketAddr,
    self_target: &ResponseTarget,
    clients: &ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    tasks: &ServerTasks,
    encode_buf: &mut BytesMut,
) -> Option<(Vec<ResponseTarget>, Bytes)> {
    if !result.get_is_send() {
        return None;
    }
    if !result.is_with_mark() {
        result.set_marks(message_header_mark, message_tail_mark);
    }
    let addrs_len = result.addrs_slice().map_or(0, <[SocketAddr]>::len);
    if addrs_len == 0 {
        return None;
    }
    if encode_buf.capacity() < 256 {
        encode_buf.reserve(8192);
    }
    encode_buf.clear();
    if !result.encode_into(encode_buf) {
        return None;
    }
    let response = encode_buf.split().freeze();
    let addrs = result.addrs_slice()?;
    let mut blocked = Vec::new();
    for &target_addr in addrs {
        let target = if target_addr == self_addr {
            Some(self_target.clone())
        } else {
            clients.get(&target_addr).map(|user| user.response_target())
        };
        match target {
            Some(target) => match target.try_enqueue(response.clone()) {
                Ok(()) => {},
                Err(TryEnqueueError::Full) => blocked.push(target),
                Err(TryEnqueueError::Closed) => {
                    METRICS.messages.dropped_total.inc();
                    tasks.record_failure();
                },
            },
            None => {
                METRICS.messages.dropped_total.inc();
                tasks.record_failure();
                warn!(
                    "Failed to find the client correctly, message sending is invalid , target-addr:{}",
                    target_addr
                );
            },
        }
    }
    if blocked.is_empty() {
        None
    } else {
        Some((blocked, response))
    }
}

fn encode_inline_response(
    mut result: HandlerResult,
    message_header_mark: u16,
    message_tail_mark: u16,
    encode_buf: &mut BytesMut,
) -> Option<(Bytes, Vec<SocketAddr>)> {
    if !result.get_is_send() {
        return None;
    }
    if !result.is_with_mark() {
        result.set_marks(message_header_mark, message_tail_mark);
    }
    if result.addrs_slice().map_or(0, <[SocketAddr]>::len) == 0 {
        return None;
    }
    if encode_buf.capacity() < 256 {
        encode_buf.reserve(8192);
    }
    encode_buf.clear();
    if !result.encode_into(encode_buf) {
        return None;
    }
    let response = encode_buf.split().freeze();
    let addrs = result.addrs_slice()?.to_vec();
    Some((response, addrs))
}

async fn deliver_inline_result_wait(
    result: HandlerResult,
    self_addr: SocketAddr,
    self_target: &ResponseTarget,
    clients: &ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    tasks: &ServerTasks,
    encode_buf: &mut BytesMut,
    backpressure: &Backpressure,
) {
    let Some((response, addrs)) =
        encode_inline_response(result, message_header_mark, message_tail_mark, encode_buf)
    else {
        return;
    };
    for target_addr in addrs {
        let target = if target_addr == self_addr {
            Some(self_target.clone())
        } else {
            clients.get(&target_addr).map(|user| user.response_target())
        };
        let Some(target) = target else {
            METRICS.messages.dropped_total.inc();
            tasks.record_failure();
            warn!(
                "Failed to find the client correctly, message sending is invalid , target-addr:{}",
                target_addr
            );
            continue;
        };
        match target.try_enqueue(response.clone()) {
            Ok(()) => {},
            Err(TryEnqueueError::Full) => {
                let _ = target.enqueue(response.clone(), backpressure).await;
            },
            Err(TryEnqueueError::Closed) => {
                METRICS.messages.dropped_total.inc();
                tasks.record_failure();
            },
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
async fn finish_inline_result(
    result: HandlerResult,
    addr: SocketAddr,
    self_target: &ResponseTarget,
    clients: &ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    tasks: &ServerTasks,
    encode_buf: &mut BytesMut,
    process_permit: OwnedSemaphorePermit,
    work: RequestWork,
    backpressure: &Backpressure,
) {
    match backpressure.policy {
        BackpressurePolicy::Wait => {
            deliver_inline_result_wait(
                result,
                addr,
                self_target,
                clients,
                message_header_mark,
                message_tail_mark,
                tasks,
                encode_buf,
                backpressure,
            )
            .await;
            drop(process_permit);
            work.complete();
        },
        BackpressurePolicy::Drop => {
            if let Some((blocked, frame)) = deliver_inline_result(
                result,
                addr,
                self_target,
                clients,
                message_header_mark,
                message_tail_mark,
                tasks,
                encode_buf,
            ) {
                spawn_pending_send(
                    blocked,
                    frame,
                    tasks,
                    process_permit,
                    work,
                    backpressure.clone(),
                );
            } else {
                drop(process_permit);
                work.complete();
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
    let request_tasks = tasks.clone();
    tasks.spawn(async move {
        for target in senders {
            let _ = target.enqueue(frame.clone(), &backpressure).await;
        }
        drop(process_permit);
        work.complete();
    });
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
fn spawn_deferred_result<F>(
    fut: F,
    task_slots: &Arc<Semaphore>,
    clients: &ClientsStructType,
    marks: (u16, u16),
    tasks: &ServerTasks,
    owned_proc: OwnedSemaphorePermit,
    work: RequestWork,
    backpressure: Backpressure,
) where
    F: std::future::Future<Output = crate::Result<HandlerResult>> + Send + 'static,
{
    let (task_slots, clients, request_tasks) = (task_slots.clone(), clients.clone(), tasks.clone());
    tasks.spawn(async move {
        let Ok(_task_permit) = task_slots.acquire_owned().await else {
            return;
        };
        match fut.await {
            Ok(result) => {
                check_handler_result(
                    result,
                    clients,
                    marks.0,
                    marks.1,
                    &request_tasks,
                    &backpressure,
                )
                .await;
            },
            Err(error) => {
                METRICS.messages.dropped_total.inc();
                error!("Request middleware failed: {error}");
                request_tasks.record_failure();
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

async fn acquire_process_permit(
    process_permit: &Arc<Semaphore>,
    backpressure: &Backpressure,
    last_active: &LastActive,
    addr: SocketAddr,
) -> PermitAcquisition {
    match backpressure.policy {
        BackpressurePolicy::Drop => match process_permit.clone().try_acquire_owned() {
            Ok(permit) => PermitAcquisition::Acquired(permit),
            Err(_) => {
                METRICS.messages.dropped_total.inc();
                warn!("addr:{} PROCESS_PERMIT_SIZE is full", addr);
                PermitAcquisition::Dropped
            },
        },
        BackpressurePolicy::Wait => {
            if let Ok(permit) = process_permit.clone().try_acquire_owned() {
                return PermitAcquisition::Acquired(permit);
            }
            METRICS.messages.backpressure_wait_total.inc();
            let started = Instant::now();
            let deadline = backpressure.timeout.map(|timeout| started + timeout);
            let acquire = process_permit.clone().acquire_owned();
            tokio::pin!(acquire);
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
                    result = &mut acquire => {
                        METRICS
                            .messages
                            .backpressure_wait_seconds
                            .observe(started.elapsed().as_secs_f64());
                        return match result {
                            Ok(permit) => PermitAcquisition::Acquired(permit),
                            Err(_) => PermitAcquisition::Dropped,
                        };
                    },
                    _ = tick.tick() => {
                        last_active.store(now_millis(), Ordering::Relaxed);
                    },
                    _ = &mut deadline_future => {
                        METRICS
                            .messages
                            .backpressure_wait_seconds
                            .observe(started.elapsed().as_secs_f64());
                        METRICS.messages.dropped_total.inc();
                        METRICS.messages.backpressure_timeout_disconnect_total.inc();
                        warn!("addr:{} backpressure timeout waiting for process permit", addr);
                        return PermitAcquisition::TimedOut;
                    },
                }
            }
        },
    }
}

#[inline(always)]
#[allow(
    clippy::too_many_arguments,
    reason = "internal pipeline helpers mirror the dispatch context"
)]
async fn dispatch_request(
    addr: SocketAddr,
    method_id: u16,
    input_buf_vo: InputBufVO,
    process_permit: &Arc<Semaphore>,
    task_slots: &Arc<Semaphore>,
    self_target: &ResponseTarget,
    clients: &ClientsStructType,
    handler_method: Arc<Route>,
    states: &Arc<StateRegistry>,
    tasks: &ServerTasks,
    session: &SessionHandle,
    message_header_mark: u16,
    message_tail_mark: u16,
    encode_buf: &mut BytesMut,
    backpressure: &Backpressure,
    last_active: &LastActive,
) -> bool {
    let owned_proc =
        match acquire_process_permit(process_permit, backpressure, last_active, addr).await {
            PermitAcquisition::Acquired(permit) => permit,
            PermitAcquisition::Dropped => return false,
            PermitAcquisition::TimedOut => {
                tasks.record_failure();
                return true;
            },
        };
    let Some(admission) = tasks.try_admit() else {
        return false;
    };

    if !handler_method.has_middleware() {
        if let Ok(task_guard) = task_slots.try_acquire() {
            let param_ctx = ParamContext {
                input_buf_vo: &input_buf_vo,
                clients: Some(clients),
                states,
                method_id,
                peer_addr: addr,
                session,
                request_context: None,
            };
            let poll_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let (guard, mut fut) = handler_method.start_handler(&param_ctx);
                let mut cx = Context::from_waker(Waker::noop());
                match fut.as_mut().poll(&mut cx) {
                    Poll::Ready(result) => {
                        drop(guard);
                        Ok(result)
                    },
                    Poll::Pending => Err((guard, fut)),
                }
            }));
            match poll_result {
                Ok(Ok(result)) => {
                    drop(task_guard);
                    let work = tasks.request();
                    drop(admission);
                    finish_inline_result(
                        result,
                        addr,
                        self_target,
                        clients,
                        message_header_mark,
                        message_tail_mark,
                        tasks,
                        encode_buf,
                        owned_proc,
                        work,
                        backpressure,
                    )
                    .await;
                },
                Ok(Err((guard, fut))) => {
                    drop(task_guard);
                    let work = tasks.request();
                    drop(admission);
                    spawn_deferred_result(
                        async move {
                            let res = fut.await;
                            drop(guard);
                            Ok(res)
                        },
                        task_slots,
                        clients,
                        (message_header_mark, message_tail_mark),
                        tasks,
                        owned_proc,
                        work,
                        backpressure.clone(),
                    );
                },
                Err(_) => {
                    error!("Handler task panicked on initial poll");
                    tasks.record_failure();
                },
            }
            return false;
        }
        let work = tasks.request();
        drop(admission);
        let context = HandlerContext::new(
            input_buf_vo,
            ClientsContext::new(ClientsStruct(clients.clone())),
            states.clone(),
            RequestContext::new(method_id, addr, session.clone()),
        );
        spawn_deferred_result(
            async move { Ok(handler_method.run_handler(context).await) },
            task_slots,
            clients,
            (message_header_mark, message_tail_mark),
            tasks,
            owned_proc,
            work,
            backpressure.clone(),
        );
        return false;
    }

    let context = HandlerContext::new(
        input_buf_vo,
        ClientsContext::new(ClientsStruct(clients.clone())),
        states.clone(),
        RequestContext::new(method_id, addr, session.clone()),
    );
    match task_slots.clone().try_acquire_owned() {
        Ok(task_permit) => {
            let mut fut = Box::pin(handler_method.run(context));
            let poll_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut cx = Context::from_waker(Waker::noop());
                fut.as_mut().poll(&mut cx)
            }));
            match poll_result {
                Ok(Poll::Ready(Ok(result))) => {
                    drop(task_permit);
                    let work = tasks.request();
                    drop(admission);
                    finish_inline_result(
                        result,
                        addr,
                        self_target,
                        clients,
                        message_header_mark,
                        message_tail_mark,
                        tasks,
                        encode_buf,
                        owned_proc,
                        work,
                        backpressure,
                    )
                    .await;
                },
                Ok(Poll::Ready(Err(error))) => {
                    METRICS.messages.dropped_total.inc();
                    error!("Request middleware failed: {error}");
                    tasks.record_failure();
                },
                Err(_) => {
                    error!("Handler task panicked on initial poll");
                    tasks.record_failure();
                },
                Ok(Poll::Pending) => {
                    let work = tasks.request();
                    drop(admission);
                    let (clients, request_tasks, backpressure) =
                        (clients.clone(), tasks.clone(), backpressure.clone());
                    tasks.spawn(async move {
                        let _task_permit = task_permit;
                        match fut.await {
                            Ok(result) => {
                                check_handler_result(
                                    result,
                                    clients,
                                    message_header_mark,
                                    message_tail_mark,
                                    &request_tasks,
                                    &backpressure,
                                )
                                .await;
                            },
                            Err(error) => {
                                METRICS.messages.dropped_total.inc();
                                error!("Request middleware failed: {error}");
                                request_tasks.record_failure();
                            },
                        }
                        drop(owned_proc);
                        work.complete();
                    });
                },
            }
        },
        Err(_) => {
            let work = tasks.request();
            drop(admission);
            spawn_deferred_result(
                async move { handler_method.run(context).await },
                task_slots,
                clients,
                (message_header_mark, message_tail_mark),
                tasks,
                owned_proc,
                work,
                backpressure.clone(),
            );
        },
    }
    false
}

#[inline(always)]
pub(crate) async fn add_client(
    clients: ClientsStructType,
    stream: LynnStream,
    addr: SocketAddr,
    last_communicate_time: LastActive,
    mut permit: ConnectionPermits,
    write_timeout_secs: u64,
    system_channel_size: usize,
    tasks: ServerTasks,
    marks: (u16, u16),
    backpressure: Backpressure,
) -> Option<(BoxedReadHalf, Sender<LynnUserSignal>, ConnectionSession)> {
    let admission = tasks.try_admit()?;
    if let Some(observation) = &mut permit.observation {
        observation.established = true;
    }
    let (read_half, write_half, observer) = split_transport(stream, tasks.connection());
    let (lynn_user, writer, closed) = LynnUser::new(
        write_half,
        last_communicate_time.clone(),
        write_timeout_secs,
        system_channel_size,
        tasks.clone(),
        backpressure.clone(),
    );
    let response_tx = lynn_user.response_sender();
    let handle = SessionHandle::new(
        &lynn_user,
        observer,
        closed.clone(),
        tasks.clone(),
        marks,
        backpressure,
    );
    clients.insert(addr, lynn_user);
    drop(admission);
    Some((
        read_half,
        response_tx,
        ConnectionSession {
            handle,
            writer,
            closed,
            clients,
            addr,
            last_communicate_time,
            permit,
            tasks,
        },
    ))
}

#[inline(always)]
pub(crate) async fn read_connection(
    mut read_half: BoxedReadHalf,
    process_permit: Arc<Semaphore>,
    addr: SocketAddr,
    clients: ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    lynn_router: Arc<LynnRouter>,
    task_slots: Arc<Semaphore>,
    last_communicate_time: LastActive,
    states: Arc<StateRegistry>,
    mut session: ConnectionSession,
    process_limit: usize,
    read_timeout_secs: u64,
    max_receive_bytes_size: usize,
    backpressure: Backpressure,
) {
    let tasks = session.tasks.clone();
    let Some(self_target) = clients.get(&addr).map(|user| user.response_target()) else {
        return;
    };
    let read = async {
        let mut big_buf = BigBufReader::with_max_receive_bytes_size(
            message_header_mark,
            message_tail_mark,
            max_receive_bytes_size,
        );
        let mut encode_buf = BytesMut::with_capacity(8192);

        'read_loop: loop {
            let result =
                with_io_timeout(read_timeout_secs, big_buf.read_from(&mut read_half)).await;
            match result {
                Ok(0) => break true,
                Ok(_) => {
                    let mut received_in_chunk = 0u64;
                    loop {
                        let payload = match big_buf.next_frame() {
                            Ok(Some(payload)) => payload,
                            Ok(None) => break,
                            Err(error) => {
                                if received_in_chunk > 0 {
                                    METRICS
                                        .messages
                                        .received_total
                                        .inc_by(received_in_chunk as f64);
                                }
                                METRICS.messages.invalid_total.inc();
                                warn!("Invalid frame from {addr}: {error}");
                                tasks.record_failure();
                                break 'read_loop false;
                            },
                        };
                        received_in_chunk += 1;
                        METRICS
                            .messages
                            .size_bytes
                            .observe((payload.len() + 12) as f64);
                        let mut input_buf_vo = InputBufVO::new(payload, addr);
                        if let Some(constructor_id) = input_buf_vo.get_constructor_id() {
                            match constructor_id {
                                2 => {
                                    last_communicate_time.store(now_millis(), Ordering::Relaxed);
                                    continue;
                                },
                                1 => {
                                    if let Some(method_id) = input_buf_vo.get_method_id() {
                                        if let Some(handler_method) =
                                            lynn_router.get_handler_by_method_id(&method_id)
                                        {
                                            let disconnect = dispatch_request(
                                                addr,
                                                method_id,
                                                input_buf_vo,
                                                &process_permit,
                                                &task_slots,
                                                &self_target,
                                                &clients,
                                                handler_method,
                                                &states,
                                                &tasks,
                                                &session.handle,
                                                message_header_mark,
                                                message_tail_mark,
                                                &mut encode_buf,
                                                &backpressure,
                                                &last_communicate_time,
                                            )
                                            .await;
                                            if disconnect {
                                                if received_in_chunk > 0 {
                                                    METRICS
                                                        .messages
                                                        .received_total
                                                        .inc_by(received_in_chunk as f64);
                                                }
                                                break 'read_loop false;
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
                    tasks.record_failure();
                    break false;
                },
            }
        }
    };
    let graceful = tokio::select! {
        biased;
        _ = tasks.draining() => true,
        graceful = read => graceful,
        _ = &mut session.writer => { tasks.record_failure(); false },
        _ = session.closed.changed() => { tasks.record_failure(); false },
    };
    if !graceful {
        return;
    }
    let drain = ConnectionSession::finish_requests(process_permit, process_limit);
    let drained = tokio::select! {
        biased;
        _ = tasks.draining() => true,
        _ = drain => true,
        _ = &mut session.writer => { tasks.record_failure(); false },
        _ = session.closed.changed() => { tasks.record_failure(); false },
    };
    if drained {
        session.close_writer().await;
    }
}
