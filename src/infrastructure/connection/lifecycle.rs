use std::{
    cell::Cell,
    future::Future,
    sync::{
        Arc, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};

/// Reference-counted activity tracker that notifies waiters when the active count reaches zero.
#[derive(Clone)]
pub(crate) struct Activity(Arc<ActivityInner>);

struct ActivityInner {
    count: AtomicUsize,
    zero: Notify,
}

/// RAII guard keeping an [`Activity`] counter incremented until dropped.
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

const ADMISSION_SHARDS: usize = 16;

#[repr(align(64))]
struct AdmissionShard(RwLock<bool>);

static NEXT_SHARD: AtomicUsize = AtomicUsize::new(0);

std::thread_local! {
    static LOCAL_SHARD: Cell<usize> = Cell::new(NEXT_SHARD.fetch_add(1, Ordering::Relaxed) & (ADMISSION_SHARDS - 1));
}

/// Shared cancellation, admission, draining and background-task lifecycle coordinator.
#[derive(Clone)]
pub(crate) struct TaskLifecycle(Arc<TaskState>);

struct TaskState {
    cancelled: watch::Receiver<()>,
    accepting: [AdmissionShard; ADMISSION_SHARDS],
    draining: AtomicBool,
    draining_notify: Notify,
    requests: Activity,
    waiters: Activity,
    connections: Activity,
    active: Activity,
    failed: AtomicBool,
}

pub(crate) struct RequestWork {
    _active: ActivityGuard,
    tasks: TaskLifecycle,
    completed: bool,
}

impl RequestWork {
    pub(crate) fn complete(mut self) {
        self.completed = true;
    }
}

impl Drop for RequestWork {
    fn drop(&mut self) {
        if !self.completed {
            self.tasks.record_failure();
        }
    }
}

impl TaskLifecycle {
    pub(crate) fn new() -> (watch::Sender<()>, Self) {
        let (owner, cancelled) = watch::channel(());
        (
            owner,
            Self(Arc::new(TaskState {
                cancelled,
                accepting: std::array::from_fn(|_| AdmissionShard(RwLock::new(true))),
                draining: AtomicBool::new(false),
                draining_notify: Notify::new(),
                requests: Activity::new(),
                waiters: Activity::new(),
                connections: Activity::new(),
                active: Activity::new(),
                failed: AtomicBool::new(false),
            })),
        )
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.cancelled.has_changed().unwrap_or(true)
    }

    #[inline(always)]
    pub(crate) fn try_admit(&self) -> Option<RwLockReadGuard<'_, bool>> {
        let shard = LOCAL_SHARD.with(|cell| cell.get());
        let admission = self.0.accepting[shard]
            .0
            .read()
            .expect("admission lock poisoned");
        (*admission && !self.is_cancelled()).then_some(admission)
    }

    pub(crate) fn begin_draining(&self) {
        for shard in &self.0.accepting {
            let mut accepting = shard.0.write().expect("admission lock poisoned");
            *accepting = false;
        }
        self.0.draining.store(true, Ordering::Release);
        self.0.draining_notify.notify_waiters();
    }

    pub(crate) fn admit_wait(&self) -> Option<ActivityGuard> {
        let admission = self.try_admit()?;
        let guard = self.0.waiters.enter();
        drop(admission);
        Some(guard)
    }

    #[inline(always)]
    pub(crate) fn is_draining(&self) -> bool {
        self.0.draining.load(Ordering::Acquire)
    }

    pub(crate) fn draining_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.0.draining_notify.notified()
    }

    pub(crate) async fn draining(&self) {
        loop {
            let notified = self.0.draining_notify.notified();
            if self.is_draining() {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn request(&self) -> RequestWork {
        RequestWork {
            _active: self.0.requests.enter(),
            tasks: self.clone(),
            completed: false,
        }
    }

    pub(crate) fn connection(&self) -> ActivityGuard {
        self.0.connections.enter()
    }

    pub(crate) async fn requests_finished(&self) {
        self.0.requests.wait().await;
    }

    pub(crate) async fn drained(&self) {
        self.0.requests.wait().await;
        self.0.waiters.wait().await;
        self.0.connections.wait().await;
    }

    pub(crate) async fn finished(&self) {
        self.0.active.wait().await;
    }

    pub(crate) fn record_failure(&self) {
        if self.is_draining() {
            self.0.failed.store(true, Ordering::Release);
        }
    }

    pub(crate) fn has_failed(&self) -> bool {
        self.0.failed.load(Ordering::Acquire)
    }

    pub(crate) fn track<T: Send + 'static>(
        &self,
        task: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        // Tuple fields drop in order, even when cancellation precedes the first poll.
        let tracked = (task, self.0.active.enter());
        tokio::spawn(async move {
            let task_and_guard = tracked;
            let (task, _active) = task_and_guard;
            task.await
        })
    }

    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> JoinHandle<()> {
        let mut cancelled = self.0.cancelled.clone();
        self.track(async move {
            tokio::select! {
                biased;
                _ = cancelled.changed() => {},
                _ = task => {},
            }
        })
    }
}
