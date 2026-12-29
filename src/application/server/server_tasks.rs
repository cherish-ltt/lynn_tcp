pub(crate) use crate::infrastructure::connection::lifecycle::{
    RequestWork, TaskLifecycle as ServerTasks,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::Future,
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        task::{Context, Poll, Waker},
        time::Duration,
    };

    struct ResourceTask {
        tasks: ServerTasks,
        polled: Arc<AtomicBool>,
        destroyed: Arc<AtomicBool>,
        finished_before_drop: Arc<AtomicBool>,
        ready: bool,
        panic: bool,
    }

    impl Future for ResourceTask {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
            self.polled.store(true, Ordering::Release);
            assert!(!self.panic, "intentional tracked future panic");
            if self.ready {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }
    }

    impl Drop for ResourceTask {
        fn drop(&mut self) {
            let mut finished = std::pin::pin!(self.tasks.finished());
            let mut context = Context::from_waker(Waker::noop());
            self.finished_before_drop.store(
                finished.as_mut().poll(&mut context).is_ready(),
                Ordering::Release,
            );
            self.destroyed.store(true, Ordering::Release);
        }
    }

    #[tokio::test]
    async fn completion_follows_resource_drop_for_never_polled_and_pending_tasks() {
        for poll_first in [false, true] {
            let (_owner, tasks) = ServerTasks::new();
            let polled = Arc::new(AtomicBool::new(false));
            let destroyed = Arc::new(AtomicBool::new(false));
            let finished_before_drop = Arc::new(AtomicBool::new(false));
            let task = tasks.track(ResourceTask {
                tasks: tasks.clone(),
                polled: polled.clone(),
                destroyed: destroyed.clone(),
                finished_before_drop: finished_before_drop.clone(),
                ready: false,
                panic: false,
            });
            if poll_first {
                tokio::task::yield_now().await;
            }
            assert_eq!(polled.load(Ordering::Acquire), poll_first);
            task.abort();
            tokio::time::timeout(Duration::from_secs(1), tasks.finished())
                .await
                .unwrap();
            assert!(task.await.unwrap_err().is_cancelled());
            assert!(destroyed.load(Ordering::Acquire));
            assert!(
                !finished_before_drop.load(Ordering::Acquire),
                "completion was observable before the task's resource destructor (polled={poll_first})"
            );
        }
    }

    #[tokio::test]
    async fn completion_follows_resource_drop_for_a_completed_task() {
        let (_owner, tasks) = ServerTasks::new();
        let polled = Arc::new(AtomicBool::new(false));
        let destroyed = Arc::new(AtomicBool::new(false));
        let finished_before_drop = Arc::new(AtomicBool::new(false));
        let task = tasks.track(ResourceTask {
            tasks: tasks.clone(),
            polled: polled.clone(),
            destroyed: destroyed.clone(),
            finished_before_drop: finished_before_drop.clone(),
            ready: true,
            panic: false,
        });
        tokio::time::timeout(Duration::from_secs(1), tasks.finished())
            .await
            .unwrap();
        task.await.unwrap();
        assert!(polled.load(Ordering::Acquire));
        assert!(destroyed.load(Ordering::Acquire));
        assert!(!finished_before_drop.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn completion_follows_resource_drop_for_a_panicking_task() {
        let (_owner, tasks) = ServerTasks::new();
        let destroyed = Arc::new(AtomicBool::new(false));
        let finished_before_drop = Arc::new(AtomicBool::new(false));
        let task = tasks.track(ResourceTask {
            tasks: tasks.clone(),
            polled: Arc::new(AtomicBool::new(false)),
            destroyed: destroyed.clone(),
            finished_before_drop: finished_before_drop.clone(),
            ready: false,
            panic: true,
        });
        tokio::time::timeout(Duration::from_secs(1), tasks.finished())
            .await
            .unwrap();
        assert!(task.await.unwrap_err().is_panic());
        assert!(destroyed.load(Ordering::Acquire));
        assert!(!finished_before_drop.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn owner_drop_cancels_existing_and_late_tasks() {
        let (owner, tasks) = ServerTasks::new();
        let state = Arc::new(());
        let weak = Arc::downgrade(&state);
        let pending = tasks.spawn(async move {
            let _state = state;
            std::future::pending::<()>().await;
        });
        tokio::task::yield_now().await;
        drop(owner);
        pending.await.unwrap();
        assert!(weak.upgrade().is_none());
        tasks
            .spawn(async { panic!("cancelled task must not start") })
            .await
            .unwrap();
    }

    #[test]
    fn stop_boundary_waits_for_in_flight_admission_and_prevents_later_requests() {
        let (_owner, tasks) = ServerTasks::new();
        let before = tasks.try_admit().unwrap();
        let stopped = tasks.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            entered_tx.send(()).unwrap();
            stopped.begin_draining();
            finished_tx.send(()).unwrap();
        });
        entered_rx.recv().unwrap();
        assert!(
            finished_rx
                .recv_timeout(std::time::Duration::from_millis(20))
                .is_err()
        );
        let request = tasks.request();
        drop(before);
        finished_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        assert!(tasks.try_admit().is_none());
        request.complete();
        thread.join().unwrap();
    }

    #[tokio::test]
    async fn accepted_waits_hold_draining_without_blocking_request_drain() {
        let (_owner, tasks) = ServerTasks::new();
        let waiter = tasks.admit_wait().unwrap();
        tasks.begin_draining();
        assert!(tasks.admit_wait().is_none());
        tokio::time::timeout(Duration::from_millis(20), tasks.requests_finished())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), tasks.drained())
                .await
                .is_err()
        );
        drop(waiter);
        tasks.drained().await;
    }
}
