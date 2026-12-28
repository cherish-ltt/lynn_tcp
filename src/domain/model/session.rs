use std::{
    num::NonZeroU64,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use tokio::sync::{mpsc::WeakSender, watch};

use crate::{
    Result,
    application::server::{
        backpressure::{
            Backpressure, ConnectionQuota, EnqueueOutcome, ResponseTarget, TimeoutAction,
            TryEnqueueError,
        },
        server_tasks::ServerTasks,
    },
    infrastructure::metrics::metrics::METRICS,
};

use super::{
    handler_result::HandlerResult,
    lynn_user::{LastActive, LynnUser},
};

static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// Opaque connection identity, distinct even across server instances.
///
/// Equality is meaningful within this process; this is not an authenticated user ID.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct SessionId(NonZeroU64);

impl SessionId {
    fn next() -> Self {
        let id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(id).expect("session id counter exhausted"))
    }
}

/// Observes final local transport release without keeping the session alive.
#[derive(Clone, Debug)]
pub struct SessionObserver {
    id: SessionId,
    closed: watch::Receiver<()>,
    #[cfg(feature = "kcp")]
    driver: Option<watch::Receiver<Option<String>>>,
    #[cfg(feature = "spate")]
    spate: Option<watch::Receiver<()>>,
}

impl SessionObserver {
    pub(crate) fn new() -> (watch::Sender<()>, Self) {
        let (completion, closed) = watch::channel(());
        (
            completion,
            Self {
                id: SessionId::next(),
                closed,
                #[cfg(feature = "kcp")]
                driver: None,
                #[cfg(feature = "spate")]
                spate: None,
            },
        )
    }

    pub fn id(&self) -> &SessionId {
        &self.id
    }

    pub fn is_closed(&self) -> bool {
        let closed = self.closed.has_changed().is_err();
        #[cfg(feature = "kcp")]
        let closed = closed
            && self
                .driver
                .as_ref()
                .is_none_or(|driver| driver.has_changed().is_err());
        #[cfg(feature = "spate")]
        let closed = closed
            && self
                .spate
                .as_ref()
                .is_none_or(|spate| spate.has_changed().is_err());
        closed
    }

    /// Waits for both transport halves and any KCP driver to be released, including
    /// writer shutdown after normal EOF. Concurrent, repeated and cancelled waits work.
    ///
    /// Do not await this inside a handler or middleware holding this session's
    /// request permit: normal EOF waits for that request to finish first.
    /// This does not acknowledge delivery or completion of all handler side effects.
    pub async fn closed(&self) {
        let mut closed = self.closed.clone();
        while closed.changed().await.is_ok() {}
        #[cfg(feature = "kcp")]
        if let Some(mut driver) = self.driver.clone() {
            while driver.changed().await.is_ok() {}
        }
        #[cfg(feature = "spate")]
        if let Some(mut spate) = self.spate.clone() {
            while spate.changed().await.is_ok() {}
        }
    }

    #[cfg(feature = "kcp")]
    pub(crate) fn with_driver(mut self, driver: watch::Receiver<Option<String>>) -> Self {
        self.driver = Some(driver);
        self
    }

    #[cfg(feature = "spate")]
    pub(crate) fn with_spate_driver(mut self, spate: watch::Receiver<()>) -> Self {
        self.spate = Some(spate);
        self
    }
}

/// A non-waiting enqueue result, not a delivery acknowledgement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSendOutcome {
    Enqueued,
    Full,
    Closed,
}

/// Sends to the original request's connection, never to a replacement at its address.
///
/// Clones retain neither the server owner, transport nor application state. Granting
/// this capability is an application authorization decision; pushes bypass inbound
/// middleware. Use [`Self::observer`] to grant observation without sending capability.
#[derive(Clone)]
pub struct SessionHandle(Arc<SessionHandleInner>);

struct SessionHandleInner {
    observer: SessionObserver,
    sender: WeakSender<crate::domain::model::lynn_user::LynnUserSignal>,
    removed: watch::Receiver<bool>,
    tasks: ServerTasks,
    marks: (u16, u16),
    backpressure: Backpressure,
    conn: Arc<ConnectionQuota>,
    close: watch::Sender<bool>,
    last_active: LastActive,
}

impl SessionHandle {
    pub(crate) fn new(
        user: &LynnUser,
        observer: SessionObserver,
        removed: watch::Receiver<bool>,
        tasks: ServerTasks,
        marks: (u16, u16),
        backpressure: Backpressure,
    ) -> Self {
        Self(Arc::new(SessionHandleInner {
            observer,
            sender: user.response_sender().downgrade(),
            removed,
            tasks,
            marks,
            conn: user.connection_quota(),
            close: user.close_sender(),
            last_active: user.last_active(),
            backpressure,
        }))
    }

    pub fn id(&self) -> &SessionId {
        self.0.observer.id()
    }

    pub fn observer(&self) -> SessionObserver {
        self.0.observer.clone()
    }

    fn prepare_send(&self, method_id: u16, payload: Bytes) -> Result<(HandlerResult, bool)> {
        let result = HandlerResult::new_with_send(method_id, payload, vec![])?;
        let closed = self.0.observer.is_closed()
            || *self.0.removed.borrow()
            || self.0.removed.has_changed().is_err();
        Ok((result, closed))
    }

    fn build_target(
        &self,
        mut result: HandlerResult,
    ) -> Option<(HandlerResult, usize, ResponseTarget)> {
        let sender = self.0.sender.upgrade()?;
        result.set_marks(self.0.marks.0, self.0.marks.1);
        let encoded_len = result.encoded_len().expect("send result has a frame");
        let target = ResponseTarget {
            sender,
            conn: self.0.conn.clone(),
            quota: self.0.backpressure.quota.clone(),
            close: self.0.close.clone(),
            last_active: self.0.last_active.clone(),
            tasks: self.0.tasks.clone(),
        };
        Some((result, encoded_len, target))
    }

    /// Attempts one bounded enqueue without waiting for capacity.
    ///
    /// Concurrent closure may discard an accepted frame. Once closure has been
    /// observed, a valid-size send returns `Closed`. Normal handler replies retain
    /// their existing waiting backpressure. Server draining also returns `Closed`.
    ///
    /// # Errors
    /// Returns `LynnError::Protocol` for payloads exceeding 10 MiB minus 5 bytes.
    pub fn try_send(&self, method_id: u16, payload: Bytes) -> Result<SessionSendOutcome> {
        let (result, is_closed) = self.prepare_send(method_id, payload)?;
        let admission = self.0.tasks.try_admit();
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

    /// Waits up to `timeout` for bounded queue and byte capacity.
    ///
    /// Reserves byte quota and a channel slot before encoding the frame so
    /// concurrent backpressured waiters do not retain extra encoded heap copies.
    /// Returns `Enqueued` once accepted, `Full` when the wait times out or the
    /// global budget rejects the response, and `Closed` when the session is
    /// draining or closed. A timeout does not disconnect the session.
    pub async fn send_wait(
        &self,
        method_id: u16,
        payload: Bytes,
        timeout: Duration,
    ) -> Result<SessionSendOutcome> {
        let (result, is_closed) = self.prepare_send(method_id, payload)?;
        let admission = self.0.tasks.admit_wait();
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
                EnqueueOutcome::Dropped | EnqueueOutcome::TimedOutDrop => SessionSendOutcome::Full,
            }
        } else {
            SessionSendOutcome::Closed
        };
        drop(admission);
        if outcome != SessionSendOutcome::Enqueued && !attempted {
            METRICS.messages.dropped_total.inc();
        }
        Ok(outcome)
    }

    #[cfg(test)]
    pub(crate) fn closed_for_test() -> Self {
        let (_, observer) = SessionObserver::new();
        let (_, removed) = watch::channel(false);
        let (_, tasks) = ServerTasks::new();
        let (sender, _) = tokio::sync::mpsc::channel(1);
        let (close, _) = watch::channel(false);
        let backpressure = crate::application::server::backpressure::test_backpressure();
        let conn = backpressure.quota.connection_state();
        Self(Arc::new(SessionHandleInner {
            observer,
            sender: sender.downgrade(),
            removed,
            tasks,
            marks: (9177, 7719),
            backpressure,
            conn,
            close,
            last_active: super::lynn_user::new_last_active(),
        }))
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
