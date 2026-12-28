use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use bytes::Bytes;
use tokio::sync::{mpsc::WeakSender, watch};

use crate::{
    Result,
    application::server::{
        backpressure::{
            Backpressure, ConnectionQuota, EnqueueOutcome, ResponseTarget, TimeoutAction,
            TryEnqueueError,
        },
        lynn_user::{LastActive, LynnUser, LynnUserSignal},
        server_tasks::ServerTasks,
    },
    domain::model::{
        handler_result::HandlerResult,
        session::{SessionHandle, SessionObserver, SessionPort, SessionSendOutcome},
    },
    infrastructure::metrics::metrics::METRICS,
};

struct ServerSessionPort {
    observer: SessionObserver,
    sender: WeakSender<LynnUserSignal>,
    removed: watch::Receiver<bool>,
    tasks: ServerTasks,
    marks: (u16, u16),
    backpressure: Backpressure,
    conn: Arc<ConnectionQuota>,
    close: watch::Sender<bool>,
    last_active: LastActive,
}

impl ServerSessionPort {
    fn prepare_send(&self, method_id: u16, payload: Bytes) -> Result<(HandlerResult, bool)> {
        let result = HandlerResult::new_with_send(method_id, payload, vec![])?;
        let closed = self.observer.is_closed()
            || *self.removed.borrow()
            || self.removed.has_changed().is_err();
        Ok((result, closed))
    }

    fn build_target(
        &self,
        mut result: HandlerResult,
    ) -> Option<(HandlerResult, usize, ResponseTarget)> {
        let sender = self.sender.upgrade()?;
        result.set_marks(self.marks.0, self.marks.1);
        let encoded_len = result.encoded_len().expect("send result has a frame");
        let target = ResponseTarget {
            sender,
            conn: self.conn.clone(),
            quota: self.backpressure.quota.clone(),
            close: self.close.clone(),
            last_active: self.last_active.clone(),
            tasks: self.tasks.clone(),
        };
        Some((result, encoded_len, target))
    }
}

impl SessionPort for ServerSessionPort {
    fn observer(&self) -> &SessionObserver {
        &self.observer
    }

    fn try_send(&self, method_id: u16, payload: Bytes) -> Result<SessionSendOutcome> {
        let (result, is_closed) = self.prepare_send(method_id, payload)?;
        let admission = self.tasks.try_admit();
        let outcome = if admission.is_none() || is_closed {
            SessionSendOutcome::Closed
        } else if let Some((result, encoded_len, target)) = self.build_target(result) {
            match target.try_enqueue_with(encoded_len, || {
                result
                    .get_response_bytes()
                    .expect("send result has a frame")
            }) {
                Ok(()) => SessionSendOutcome::Enqueued,
                Err(TryEnqueueError::Full) => SessionSendOutcome::Full,
                Err(TryEnqueueError::Closed) => SessionSendOutcome::Closed,
            }
        } else {
            SessionSendOutcome::Closed
        };
        drop(admission);
        if outcome != SessionSendOutcome::Enqueued {
            METRICS.messages.dropped_total.inc();
        }
        Ok(outcome)
    }

    fn send_wait(
        self: Arc<Self>,
        method_id: u16,
        payload: Bytes,
        timeout: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<SessionSendOutcome>> + Send>> {
        Box::pin(async move {
            let (result, is_closed) = self.prepare_send(method_id, payload)?;
            let admission = self.tasks.admit_wait();
            let mut attempted = false;
            let outcome = if admission.is_none() || is_closed {
                SessionSendOutcome::Closed
            } else if let Some((result, encoded_len, target)) = self.build_target(result) {
                attempted = true;
                match target
                    .enqueue_wait_with(
                        encoded_len,
                        || {
                            result
                                .get_response_bytes()
                                .expect("send result has a frame")
                        },
                        Some(timeout),
                        TimeoutAction::Drop,
                    )
                    .await
                {
                    EnqueueOutcome::Enqueued => SessionSendOutcome::Enqueued,
                    EnqueueOutcome::Closed | EnqueueOutcome::TimedOutDisconnect => {
                        SessionSendOutcome::Closed
                    },
                    EnqueueOutcome::Dropped | EnqueueOutcome::TimedOutDrop => {
                        SessionSendOutcome::Full
                    },
                }
            } else {
                SessionSendOutcome::Closed
            };
            drop(admission);
            if outcome != SessionSendOutcome::Enqueued && !attempted {
                METRICS.messages.dropped_total.inc();
            }
            Ok(outcome)
        })
    }
}

pub(crate) fn new_session_handle(
    user: &LynnUser,
    observer: SessionObserver,
    removed: watch::Receiver<bool>,
    tasks: ServerTasks,
    marks: (u16, u16),
    backpressure: Backpressure,
) -> SessionHandle {
    let port: Arc<dyn SessionPort> = Arc::new(ServerSessionPort {
        observer,
        sender: user.response_sender().downgrade(),
        removed,
        tasks,
        marks,
        conn: user.connection_quota(),
        close: user.close_sender(),
        last_active: user.last_active(),
        backpressure,
    });
    SessionHandle::from_port(port)
}
