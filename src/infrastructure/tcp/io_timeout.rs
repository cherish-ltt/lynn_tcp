use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use tokio::time::{Sleep, sleep};

/// Runs `operation` with an optional I/O timeout in seconds (`0` disables the timer).
///
/// Implemented as a manual `Future` holding a single `operation` plus an optional
/// lazily-allocated `Pin<Box<Sleep>>` so the enclosing task future neither duplicates
/// `operation` across two `async fn` await states nor pays `size_of::<Sleep>()`
/// per idle connection when timeout is `0` or the first poll completes synchronously.
pub(crate) fn with_io_timeout<T>(
    seconds: u64,
    operation: impl Future<Output = io::Result<T>>,
) -> IoTimeout<impl Future<Output = io::Result<T>>> {
    IoTimeout {
        operation,
        seconds,
        deadline: None,
    }
}

pub(crate) struct IoTimeout<F> {
    operation: F,
    seconds: u64,
    deadline: Option<Pin<Box<Sleep>>>,
}

impl<T, F> Future for IoTimeout<F>
where
    F: Future<Output = io::Result<T>>,
{
    type Output = io::Result<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: `operation` is structurally pinned; `seconds` and `deadline` are `Unpin`.
        let (operation, seconds, deadline) = unsafe {
            let this = self.get_unchecked_mut();
            (
                Pin::new_unchecked(&mut this.operation),
                this.seconds,
                &mut this.deadline,
            )
        };
        if let Poll::Ready(res) = operation.poll(cx) {
            return Poll::Ready(res);
        }
        if seconds == 0 {
            return Poll::Pending;
        }
        let timer = deadline.get_or_insert_with(|| Box::pin(sleep(Duration::from_secs(seconds))));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "configured I/O timeout elapsed",
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn timeout_wrapper_preserves_results_and_errors() {
        for seconds in [0, 1] {
            assert_eq!(
                with_io_timeout(seconds, async { Ok(42) }).await.unwrap(),
                42
            );
            let error =
                with_io_timeout::<()>(seconds, async { Err(io::ErrorKind::BrokenPipe.into()) })
                    .await
                    .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        }
    }

    #[tokio::test]
    async fn expired_operation_is_an_explicit_timeout_error() {
        let error = with_io_timeout::<()>(1, std::future::pending())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
