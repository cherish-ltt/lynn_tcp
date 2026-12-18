use std::{
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    task::{Context, Poll, Waker},
    time::Duration,
};

use bytes::{Bytes, BytesMut};
use tokio::{
    sync::{
        OwnedSemaphorePermit, Semaphore,
        mpsc::{Sender, error::TrySendError},
    },
    time::interval,
};
use tracing::{error, info, warn};

use crate::application::server::connection_session::ConnectionSession;
use crate::application::server::lynn_server::ReactorEventSender;
use crate::application::server::server_tasks::{RequestWork, ServerTasks};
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
use crate::infrastructure::tcp::reactor::ReactorEvent;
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

/// A function for checking and sending a HandlerResult instance.
///
/// This function checks the HandlerResult instance and sends it through a channel if the send flag is set to true.
#[inline(always)]
pub(crate) async fn check_handler_result(
    mut handler_result: HandlerResult,
    clients: ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    tasks: &ServerTasks,
) {
    if handler_result.get_is_send() {
        if !handler_result.is_with_mark() {
            handler_result.set_marks(message_header_mark, message_tail_mark);
        }
        if let Some(response) = handler_result.get_response_bytes()
            && let Some(addrs) = handler_result.addrs_slice()
            && let Some(delay_socket) = send_response(&response, addrs, &clients).await
            && !delay_socket.is_empty()
        {
            tasks.record_failure();
            for addr in delay_socket {
                warn!(
                    "Failed to find the client correctly, message sending is invalid , target-addr:{}",
                    addr
                );
            }
        }
    }
}

#[inline(always)]
async fn send_response(
    response: &Bytes,
    addrs: &[SocketAddr],
    clients: &ClientsStructType,
) -> Option<Vec<SocketAddr>> {
    if addrs.is_empty() {
        return None;
    }

    let mut delay_socket: Option<Vec<SocketAddr>> = None;

    for socket_addr in addrs {
        let send = clients
            .get(socket_addr)
            .map(|user| user.send_response(response));
        if let Some(send) = send {
            send.await;
        } else {
            METRICS.messages.dropped_total.inc();
            delay_socket.get_or_insert_with(Vec::new).push(*socket_addr);
        }
    }

    delay_socket
}

#[inline(always)]
#[allow(dead_code)]
pub(crate) async fn input_dto_build(
    addr: SocketAddr,
    method_id: u16,
    input_buf_vo: InputBufVO,
    process_permit: Arc<Semaphore>,
    clients: ClientsStructType,
    handler_method: Arc<Route>,
    reactor_event_sender: ReactorEventSender,
    states: Arc<StateRegistry>,
    tasks: &ServerTasks,
    session: SessionHandle,
) {
    let Some(_admission) = tasks.try_admit() else {
        return;
    };
    match process_permit.try_acquire_owned() {
        Ok(permit) => {
            reactor_event_sender.push(ReactorEvent::crate_execute_task_event((
                handler_method,
                HandlerContext::new(
                    input_buf_vo,
                    ClientsContext::new(ClientsStruct(clients.clone())),
                    states,
                    RequestContext::new(method_id, addr, session),
                ),
                clients,
                permit,
                tasks.request(),
            )));
        },
        Err(_) => {
            METRICS.messages.dropped_total.inc();
            warn!("addr:{} PROCESS_PERMIT_SIZE is full", addr)
        },
    }
}

#[inline(always)]
fn deliver_inline_result(
    mut result: HandlerResult,
    self_addr: SocketAddr,
    self_tx: &Sender<LynnUserSignal>,
    clients: &ClientsStructType,
    message_header_mark: u16,
    message_tail_mark: u16,
    tasks: &ServerTasks,
    encode_buf: &mut BytesMut,
) -> Option<(Vec<Sender<LynnUserSignal>>, Bytes)> {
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
    if addrs.len() == 1 && addrs[0] == self_addr {
        return match self_tx.try_send(LynnUserSignal::SendResponse(response)) {
            Ok(()) => None,
            Err(TrySendError::Full(LynnUserSignal::SendResponse(frame))) => {
                Some((vec![self_tx.clone()], frame))
            },
            Err(TrySendError::Full(LynnUserSignal::Shutdown)) => unreachable!(),
            Err(TrySendError::Closed(_)) => {
                METRICS.messages.dropped_total.inc();
                tasks.record_failure();
                None
            },
        };
    }

    let mut blocked = Vec::new();
    for &target in addrs {
        let sender = if target == self_addr {
            Some(self_tx.clone())
        } else {
            clients.get(&target).map(|u| u.response_sender())
        };
        if let Some(sender) = sender {
            match sender.try_reserve() {
                Ok(permit) => permit.send(LynnUserSignal::SendResponse(response.clone())),
                Err(TrySendError::Full(())) => {
                    blocked.push(sender.clone());
                },
                Err(TrySendError::Closed(())) => {
                    METRICS.messages.dropped_total.inc();
                    tasks.record_failure();
                },
            }
        } else {
            METRICS.messages.dropped_total.inc();
            tasks.record_failure();
            warn!(
                "Failed to find the client correctly, message sending is invalid , target-addr:{}",
                target
            );
        }
    }
    if blocked.is_empty() {
        None
    } else {
        Some((blocked, response))
    }
}

fn spawn_pending_send(
    senders: Vec<Sender<LynnUserSignal>>,
    frame: Bytes,
    tasks: &ServerTasks,
    process_permit: OwnedSemaphorePermit,
    work: RequestWork,
) {
    let request_tasks = tasks.clone();
    tasks.spawn(async move {
        for sender in senders {
            if let Err(e) = sender
                .send(LynnUserSignal::SendResponse(frame.clone()))
                .await
            {
                METRICS.messages.dropped_total.inc();
                error!("Send response error:{}", e);
                request_tasks.record_failure();
            }
        }
        drop(process_permit);
        work.complete();
    });
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn dispatch_request(
    addr: SocketAddr,
    method_id: u16,
    input_buf_vo: InputBufVO,
    process_permit: &Arc<Semaphore>,
    task_slots: &Arc<Semaphore>,
    self_tx: &Sender<LynnUserSignal>,
    clients: &ClientsStructType,
    handler_method: Arc<Route>,
    states: &Arc<StateRegistry>,
    tasks: &ServerTasks,
    session: &SessionHandle,
    message_header_mark: u16,
    message_tail_mark: u16,
    encode_buf: &mut BytesMut,
) {
    let Some(admission) = tasks.try_admit() else {
        return;
    };
    let Ok(proc_guard) = process_permit.try_acquire() else {
        METRICS.messages.dropped_total.inc();
        warn!("addr:{} PROCESS_PERMIT_SIZE is full", addr);
        return;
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
                    if let Some((blocked, frame)) = deliver_inline_result(
                        result,
                        addr,
                        self_tx,
                        clients,
                        message_header_mark,
                        message_tail_mark,
                        tasks,
                        encode_buf,
                    ) {
                        drop(proc_guard);
                        let owned_proc = process_permit
                            .clone()
                            .try_acquire_owned()
                            .expect("reader owns process_permit");
                        let work = tasks.request();
                        drop(admission);
                        spawn_pending_send(blocked, frame, tasks, owned_proc, work);
                    }
                },
                Ok(Err((guard, fut))) => {
                    drop(proc_guard);
                    drop(task_guard);
                    let owned_proc = process_permit
                        .clone()
                        .try_acquire_owned()
                        .expect("reader owns process_permit");
                    let work = tasks.request();
                    drop(admission);
                    let task_slots = task_slots.clone();
                    let clients = clients.clone();
                    let request_tasks = tasks.clone();
                    tasks.spawn(async move {
                        let Ok(_task_permit) = task_slots.acquire_owned().await else {
                            return;
                        };
                        let result = fut.await;
                        drop(guard);
                        check_handler_result(
                            result,
                            clients,
                            message_header_mark,
                            message_tail_mark,
                            &request_tasks,
                        )
                        .await;
                        drop(owned_proc);
                        work.complete();
                    });
                },
                Err(_) => {
                    error!("Handler task panicked on initial poll");
                    tasks.record_failure();
                },
            }
            return;
        }
        drop(proc_guard);
        let owned_proc = process_permit
            .clone()
            .try_acquire_owned()
            .expect("reader owns process_permit");
        let work = tasks.request();
        drop(admission);
        let context = HandlerContext::new(
            input_buf_vo,
            ClientsContext::new(ClientsStruct(clients.clone())),
            states.clone(),
            RequestContext::new(method_id, addr, session.clone()),
        );
        let task_slots = task_slots.clone();
        let clients = clients.clone();
        let request_tasks = tasks.clone();
        tasks.spawn(async move {
            let Ok(_task_permit) = task_slots.acquire_owned().await else {
                return;
            };
            let result = handler_method.run_handler(context).await;
            check_handler_result(
                result,
                clients,
                message_header_mark,
                message_tail_mark,
                &request_tasks,
            )
            .await;
            drop(owned_proc);
            work.complete();
        });
        return;
    }

    drop(proc_guard);
    let owned_proc = process_permit
        .clone()
        .try_acquire_owned()
        .expect("reader owns process_permit");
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
                    if let Some((blocked, frame)) = deliver_inline_result(
                        result,
                        addr,
                        self_tx,
                        clients,
                        message_header_mark,
                        message_tail_mark,
                        tasks,
                        encode_buf,
                    ) {
                        let work = tasks.request();
                        drop(admission);
                        spawn_pending_send(blocked, frame, tasks, owned_proc, work);
                    }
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
                    let clients = clients.clone();
                    let request_tasks = tasks.clone();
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
            let task_slots = task_slots.clone();
            let clients = clients.clone();
            let request_tasks = tasks.clone();
            tasks.spawn(async move {
                let Ok(_task_permit) = task_slots.acquire_owned().await else {
                    return;
                };
                match handler_method.run(context).await {
                    Ok(result) => {
                        check_handler_result(
                            result,
                            clients,
                            message_header_mark,
                            message_tail_mark,
                            &request_tasks,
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
}

#[inline(always)]
pub(crate) async fn add_client(
    clients: ClientsStructType,
    stream: LynnStream,
    addr: SocketAddr,
    last_communicate_time: LastActive,
    mut permit: ConnectionPermits,
    write_timeout_secs: u64,
    tasks: ServerTasks,
    marks: (u16, u16),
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
        tasks.clone(),
    );
    let response_tx = lynn_user.response_sender();
    let handle = SessionHandle::new(&lynn_user, observer, closed.clone(), tasks.clone(), marks);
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
    self_tx: Sender<LynnUserSignal>,
    last_communicate_time: LastActive,
    states: Arc<StateRegistry>,
    mut session: ConnectionSession,
    process_limit: usize,
    read_timeout_secs: u64,
) {
    let tasks = session.tasks.clone();
    let read = async {
        let mut big_buf = BigBufReader::new(message_header_mark, message_tail_mark);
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
                                            dispatch_request(
                                                addr,
                                                method_id,
                                                input_buf_vo,
                                                &process_permit,
                                                &task_slots,
                                                &self_tx,
                                                &clients,
                                                handler_method,
                                                &states,
                                                &tasks,
                                                &session.handle,
                                                message_header_mark,
                                                message_tail_mark,
                                                &mut encode_buf,
                                            );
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
