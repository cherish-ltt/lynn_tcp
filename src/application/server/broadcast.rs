use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use dashmap::DashMap;

use super::{
    backpressure::{EnqueueOutcome, TimeoutAction, TryEnqueueError},
    server_tasks::ServerTasks,
};
use crate::{
    LynnError, Result,
    domain::model::{
        handler_result::HandlerResult,
        lynn_user::{ClientsStructType, LynnUser},
    },
    infrastructure::metrics::metrics::METRICS,
};

/// Per-connection queue outcomes; acceptance does not guarantee delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BroadcastReport {
    pub enqueued: usize,
    pub full: usize,
    pub closed: usize,
}

/// An instance-scoped broadcast capability that does not keep the server alive.
#[derive(Clone)]
pub struct BroadcastHandle {
    clients: Weak<DashMap<std::net::SocketAddr, LynnUser>>,
    started: Arc<AtomicBool>,
    tasks: ServerTasks,
    header: u16,
    tail: u16,
}

impl BroadcastHandle {
    pub(crate) fn new(
        clients: &ClientsStructType,
        started: Arc<AtomicBool>,
        tasks: ServerTasks,
        marks: (u16, u16),
    ) -> Self {
        Self {
            clients: Arc::downgrade(clients),
            started,
            tasks,
            header: marks.0,
            tail: marks.1,
        }
    }

    fn prepare_broadcast(
        &self,
        mut result: HandlerResult,
    ) -> Result<(Vec<super::backpressure::ResponseTarget>, HandlerResult)> {
        if !self.started.load(Ordering::Acquire) {
            return Err(LynnError::server("broadcast server has not started"));
        }
        let clients = self
            .clients
            .upgrade()
            .ok_or_else(|| LynnError::server("broadcast server is closed"))?;
        let targets: Vec<_> = clients.iter().map(|user| user.response_target()).collect();
        result.set_marks(self.header, self.tail);
        Ok((targets, result))
    }

    /// Snapshots current connections and attempts one non-waiting enqueue per target.
    ///
    /// Concurrent connections/disconnections may or may not appear in the snapshot.
    /// Full or closed queues do not prevent attempts for other targets. An in-flight
    /// call can race with server cancellation; accepted frames may then be discarded.
    ///
    /// # Errors
    /// Returns `LynnError::Server` before startup, during draining or after cancellation, and
    /// `LynnError::Protocol` for payloads exceeding 10 MiB minus 5 bytes.
    pub fn broadcast(&self, method_id: u16, payload: Bytes) -> Result<BroadcastReport> {
        let result = HandlerResult::new_with_send(method_id, payload, vec![])?;
        let _admission = self
            .tasks
            .try_admit()
            .ok_or_else(|| LynnError::server("broadcast server is draining or closed"))?;
        let (targets, result) = self.prepare_broadcast(result)?;
        if targets.is_empty() {
            return Ok(BroadcastReport::default());
        }
        let encoded_len = result.encoded_len().expect("send result has a frame");
        let mut encoded: Option<Bytes> = None;
        let mut report = BroadcastReport::default();
        for target in targets {
            let outcome = target.try_enqueue_with(encoded_len, || {
                encoded
                    .get_or_insert_with(|| {
                        result
                            .get_response_bytes()
                            .expect("send result has a frame")
                    })
                    .clone()
            });
            match outcome {
                Ok(()) => report.enqueued += 1,
                Err(TryEnqueueError::Full) => report.full += 1,
                Err(TryEnqueueError::Closed) => report.closed += 1,
            }
        }
        METRICS
            .messages
            .dropped_total
            .inc_by((report.full + report.closed) as f64);
        Ok(report)
    }

    /// Waits up to `timeout` per target for queue and byte capacity.
    ///
    /// Slow or closed targets are counted in the report and do not block the
    /// remaining targets. A timeout does not disconnect the target; it is
    /// counted as `full`.
    pub async fn broadcast_wait(
        &self,
        method_id: u16,
        payload: Bytes,
        timeout: Duration,
    ) -> Result<BroadcastReport> {
        let result = HandlerResult::new_with_send(method_id, payload, vec![])?;
        let _wait_admission = self
            .tasks
            .admit_wait()
            .ok_or_else(|| LynnError::server("broadcast server is draining or closed"))?;
        let (targets, result) = self.prepare_broadcast(result)?;
        if targets.is_empty() {
            return Ok(BroadcastReport::default());
        }
        let encoded_len = result.encoded_len().expect("send result has a frame");
        let mut encoded: Option<Bytes> = None;
        let mut report = BroadcastReport::default();
        for target in targets {
            let outcome = target
                .enqueue_wait_with(
                    encoded_len,
                    || {
                        encoded
                            .get_or_insert_with(|| {
                                result
                                    .get_response_bytes()
                                    .expect("send result has a frame")
                            })
                            .clone()
                    },
                    Some(timeout),
                    TimeoutAction::Drop,
                )
                .await;
            match outcome {
                EnqueueOutcome::Enqueued => report.enqueued += 1,
                EnqueueOutcome::Closed => report.closed += 1,
                EnqueueOutcome::Dropped
                | EnqueueOutcome::TimedOutDrop
                | EnqueueOutcome::TimedOutDisconnect => report.full += 1,
            }
        }
        Ok(report)
    }
}
