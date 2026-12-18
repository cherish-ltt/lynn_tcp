use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use tokio::sync::Notify;

/// The result of an explicit, bounded server shutdown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShutdownOutcome {
    /// Accepted work, queued responses and transport shutdown finished successfully.
    /// This is not a business delivery acknowledgement.
    Drained,
    /// A handler, response enqueue or transport operation failed during draining.
    /// The underlying error is logged; all server tasks have been released.
    Incomplete,
    /// The shared grace period expired; cancellable tasks were forcibly released.
    TimedOut,
}

#[derive(Clone)]
pub(crate) struct Activity(Arc<ActivityInner>);

struct ActivityInner {
    count: AtomicUsize,
    zero: Notify,
}

pub(crate) struct ActivityGuard(Arc<ActivityInner>);

impl Activity {
    pub(crate) fn new() -> Self {
        Self(Arc::new(ActivityInner {
            count: AtomicUsize::new(0),
            zero: Notify::new(),
        }))
    }

    pub(crate) fn enter(&self) -> ActivityGuard {
        self.0.count.fetch_add(1, Ordering::AcqRel);
        ActivityGuard(self.0.clone())
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.0.zero.notified();
            if self.0.count.load(Ordering::Acquire) == 0 {
                return;
            }
            notified.await;
        }
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        if self.0.count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.zero.notify_waiters();
        }
    }
}
