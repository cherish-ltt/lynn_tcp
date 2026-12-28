use std::time::{Duration, Instant};

use lynn_tcp::{
    lynn_client::LynnClient,
    lynn_tcp_dependents::{HandlerResult, InputBufVO},
};
use tokio::sync::mpsc;

/// Time boundaries for a single model-2 benchmark window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Model2Schedule {
    pub(crate) measure_start: Instant,
    pub(crate) deadline: Instant,
    pub(crate) drain: Duration,
}

impl Model2Schedule {
    #[inline]
    pub(crate) fn drain_end(&self) -> Instant {
        self.deadline + self.drain
    }
}

/// Classification of a single model-2 response arrival timestamp relative to
/// `[measure_start, deadline)` and `[deadline, deadline + DRAIN)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Model2Window {
    Warmup,
    Measured,
    Drained,
    AfterDrain,
}

/// Classifies `received_at` into warmup / measured / drained / after-drain windows.
#[inline]
pub(crate) fn classify_model2_arrival(
    received_at: Instant,
    measure_start: Instant,
    deadline: Instant,
    drain_end: Instant,
) -> Model2Window {
    if received_at < measure_start {
        Model2Window::Warmup
    } else if received_at < deadline {
        Model2Window::Measured
    } else if received_at < drain_end {
        Model2Window::Drained
    } else {
        Model2Window::AfterDrain
    }
}

/// Checks whether a response payload matches the expected benchmark pattern (`payload` bytes of `b'a'`).
#[inline]
pub(crate) fn is_valid_echo_payload(response: &InputBufVO, payload: usize) -> bool {
    let bytes = response.payload_slice();
    bytes.len() == payload && bytes.iter().all(|byte| *byte == b'a')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Model2SenderResult {
    /// Requests successfully enqueued with send start time in `[measure_start, deadline)`.
    pub(crate) requests: u64,
    /// Warmup requests successfully enqueued with send start time `< measure_start`.
    pub(crate) warmup_requests: u64,
    pub(crate) exit: &'static str,
    pub(crate) failure_in_warmup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Model2ReceiverResult {
    /// Valid responses whose post-receive timestamp fell in `[measure_start, deadline)`.
    pub(crate) responses: u64,
    /// Valid responses received during warmup (`< measure_start`).
    pub(crate) warmup_responses: u64,
    /// Valid responses received during drain (`[deadline, deadline + DRAIN)`), excluded from steady-state throughput.
    pub(crate) drained_responses: u64,
    pub(crate) exit: &'static str,
    pub(crate) failure_in_warmup: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Model2ClientResult {
    pub(crate) requests: u64,
    pub(crate) responses: u64,
    pub(crate) warmup_requests: u64,
    pub(crate) warmup_responses: u64,
    pub(crate) drained_responses: u64,
    pub(crate) exit: &'static str,
    pub(crate) failure_in_warmup: bool,
}

impl Model2ClientResult {
    pub(crate) fn from_parts(sender: Model2SenderResult, receiver: Model2ReceiverResult) -> Self {
        let (exit, failure_in_warmup) = if receiver.exit != "window_complete" {
            (receiver.exit, receiver.failure_in_warmup)
        } else {
            (sender.exit, sender.failure_in_warmup)
        };
        Self {
            requests: sender.requests,
            responses: receiver.responses,
            warmup_requests: sender.warmup_requests,
            warmup_responses: receiver.warmup_responses,
            drained_responses: receiver.drained_responses,
            exit,
            failure_in_warmup,
        }
    }

    /// Total requests sent across warmup + measured windows.
    #[inline]
    pub(crate) fn total_sent(&self) -> u64 {
        self.warmup_requests.saturating_add(self.requests)
    }

    /// Total valid responses received across warmup + measured + drain windows.
    #[inline]
    pub(crate) fn total_received(&self) -> u64 {
        self.warmup_responses
            .saturating_add(self.responses)
            .saturating_add(self.drained_responses)
    }

    /// Returns whether this single model-2 client completed cleanly and has consistent accounting.
    #[inline]
    pub(crate) fn succeeded(&self) -> bool {
        self.exit == "window_complete" && self.total_received() <= self.total_sent()
    }
}

/// Evaluates whether an aggregated model-2 cell succeeded across all clients.
///
/// - Rejects any `payload_mismatch`, task panic, missing sender, or violation of
///   total conservation (`total_received > total_sent`).
/// - Rejects silent servers (`responses == 0`) or zero sent requests (`requests == 0`).
/// - Clean transport disconnect (`receive_closed` / `send_failed`) is recorded per
///   client in `client_outcomes` for auditability; when *all* clients fail to complete
///   or no measured responses arrive, the cell fails.
#[inline]
pub(crate) fn model2_cell_succeeded(
    expected_clients: usize,
    clients: &[Model2ClientResult],
    server_stop_succeeded: bool,
) -> bool {
    if !server_stop_succeeded || clients.len() != expected_clients {
        return false;
    }
    let mut requests = 0u64;
    let mut responses = 0u64;
    let mut warmup_requests = 0u64;
    let mut warmup_responses = 0u64;
    let mut drained_responses = 0u64;
    let mut completed_clients = 0usize;
    for client in clients {
        // Hard integrity violations always fail the cell.
        if client.exit == "payload_mismatch"
            || client.exit == "missing_sender"
            || client.exit == "sender_task_failed"
            || client.exit == "receiver_task_failed"
            || client.exit == "task_failed"
            || client.total_received() > client.total_sent()
        {
            return false;
        }
        if client.succeeded() {
            completed_clients += 1;
        }
        requests = requests.saturating_add(client.requests);
        responses = responses.saturating_add(client.responses);
        warmup_requests = warmup_requests.saturating_add(client.warmup_requests);
        warmup_responses = warmup_responses.saturating_add(client.warmup_responses);
        drained_responses = drained_responses.saturating_add(client.drained_responses);
    }
    let total_sent = warmup_requests.saturating_add(requests);
    let total_received = warmup_responses
        .saturating_add(responses)
        .saturating_add(drained_responses);
    completed_clients > 0 && requests > 0 && responses > 0 && total_received <= total_sent
}

/// Sends requests as fast as the bounded write channel allows until `deadline`.
///
/// The enqueue timestamp is sampled immediately before `send` so every frame
/// accepted into the client channel is strictly partitioned into warmup
/// (`< measure_start`) or measured (`[measure_start, deadline)`).
pub(crate) async fn model2_sender(
    tx: mpsc::Sender<HandlerResult>,
    request: HandlerResult,
    measure_start: Instant,
    deadline: Instant,
) -> Model2SenderResult {
    let mut result = Model2SenderResult {
        requests: 0,
        warmup_requests: 0,
        exit: "window_complete",
        failure_in_warmup: false,
    };
    let deadline_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
    tokio::pin!(deadline_sleep);
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let sent = tokio::select! {
            biased;
            res = tx.send(request.clone()) => res,
            () = &mut deadline_sleep => break,
        };
        if sent.is_err() {
            result.exit = "send_failed";
            result.failure_in_warmup = now < measure_start;
            break;
        }
        if now >= measure_start {
            result.requests += 1;
        } else {
            result.warmup_requests += 1;
        }
    }
    result
}

/// Receives responses until `schedule.drain_end()`, timestamping each reply **after**
/// it is received and validating its payload.
///
/// Responses arriving in `[measure_start, deadline)` count toward steady-state
/// `responses` (used for `throughput_rps = responses / duration`). Responses
/// arriving in `[deadline, deadline + drain)` are accounted separately in
/// `drained_responses` and never inflate steady-state throughput.
pub(crate) async fn model2_receiver(
    mut client: LynnClient<'static>,
    payload: usize,
    schedule: Model2Schedule,
) -> Model2ReceiverResult {
    let measure_start = schedule.measure_start;
    let deadline = schedule.deadline;
    let drain_end = schedule.drain_end();
    let mut result = Model2ReceiverResult {
        responses: 0,
        warmup_responses: 0,
        drained_responses: 0,
        exit: "window_complete",
        failure_in_warmup: false,
    };
    let drain_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(drain_end));
    tokio::pin!(drain_sleep);
    loop {
        let maybe_response = tokio::select! {
            biased;
            resp = client.get_receive_data() => resp,
            () = &mut drain_sleep => break,
        };
        match maybe_response {
            Some(response) => {
                let received_at = Instant::now();
                if !is_valid_echo_payload(&response, payload) {
                    result.exit = "payload_mismatch";
                    result.failure_in_warmup = received_at < measure_start;
                    break;
                }
                match classify_model2_arrival(received_at, measure_start, deadline, drain_end) {
                    Model2Window::Warmup => result.warmup_responses += 1,
                    Model2Window::Measured => result.responses += 1,
                    Model2Window::Drained => result.drained_responses += 1,
                    Model2Window::AfterDrain => break,
                }
            },
            None => {
                let closed_at = Instant::now();
                if closed_at < deadline {
                    result.exit = "receive_closed";
                    result.failure_in_warmup = closed_at < measure_start;
                }
                break;
            },
        }
    }
    result
}

/// Runs one model-2 client (concurrent sender + receiver tasks) over the given schedule.
pub(crate) async fn model2_client(
    client: LynnClient<'static>,
    request: HandlerResult,
    payload: usize,
    schedule: Model2Schedule,
) -> Model2ClientResult {
    let Some(tx) = client.sender() else {
        return Model2ClientResult {
            requests: 0,
            responses: 0,
            warmup_requests: 0,
            warmup_responses: 0,
            drained_responses: 0,
            exit: "missing_sender",
            failure_in_warmup: Instant::now() < schedule.measure_start,
        };
    };
    let sender = tokio::spawn(model2_sender(
        tx,
        request,
        schedule.measure_start,
        schedule.deadline,
    ));
    let receiver = tokio::spawn(model2_receiver(client, payload, schedule));
    let sender_res = match sender.await {
        Ok(res) => res,
        Err(_) => Model2SenderResult {
            requests: 0,
            warmup_requests: 0,
            exit: "sender_task_failed",
            failure_in_warmup: false,
        },
    };
    let receiver_res = match receiver.await {
        Ok(res) => res,
        Err(_) => Model2ReceiverResult {
            responses: 0,
            warmup_responses: 0,
            drained_responses: 0,
            exit: "receiver_task_failed",
            failure_in_warmup: false,
        },
    };
    Model2ClientResult::from_parts(sender_res, receiver_res)
}
