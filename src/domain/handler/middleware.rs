use std::{future::Future, pin::Pin, sync::Arc};

use crate::{
    Result,
    domain::{model::handler_result::HandlerResult, routing::router::Route},
};

use super::request_context::MiddlewareRequest;

pub(crate) type MiddlewareFuture =
    Pin<Box<dyn Future<Output = Result<HandlerResult>> + Send + 'static>>;

pub(crate) trait Middleware: Send + Sync + 'static {
    fn call(&self, request: MiddlewareRequest, next: Next) -> MiddlewareFuture;
}

impl<F, Fut> Middleware for F
where
    F: Fn(MiddlewareRequest, Next) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<HandlerResult>> + Send + 'static,
{
    fn call(&self, request: MiddlewareRequest, next: Next) -> MiddlewareFuture {
        Box::pin(self(request, next))
    }
}

/// An ordered route-local chain. Earlier registrations wrap later ones.
#[derive(Default)]
pub struct MiddlewareChain {
    pub(crate) entries: Vec<Arc<dyn Middleware>>,
}

impl MiddlewareChain {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with<F, Fut>(mut self, middleware: F) -> Self
    where
        F: Fn(MiddlewareRequest, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<HandlerResult>> + Send + 'static,
    {
        self.entries.push(Arc::new(middleware));
        self
    }
}

/// The remaining middleware and handler, consumable at most once.
///
/// A second use cannot compile:
/// ```compile_fail
/// use lynn_tcp::lynn_middleware::{MiddlewareRequest, Next};
/// async fn twice(first: MiddlewareRequest, second: MiddlewareRequest, next: Next) {
///     let _ = next.run(first).await;
///     let _ = next.run(second).await;
/// }
/// ```
/// Nor can the continuation be cloned:
/// ```compile_fail
/// use lynn_tcp::lynn_middleware::Next;
/// fn duplicate(next: Next) { let _ = next.clone(); }
/// ```
pub struct Next {
    pub(crate) route: Arc<Route>,
    pub(crate) index: usize,
}

/// Terminal handler future that preserves exact duration observation on completion,
/// panic unwind, or cancellation without adding an extra outer async state machine.
pub(crate) struct HandlerFuture {
    _guard: Option<crate::domain::routing::router::ObserveDurationGuard>,
    inner: Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>>,
}

impl HandlerFuture {
    #[inline(always)]
    pub(crate) fn new(
        guard: Option<crate::domain::routing::router::ObserveDurationGuard>,
        inner: Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>>,
    ) -> Self {
        Self {
            _guard: guard,
            inner,
        }
    }
}

impl Future for HandlerFuture {
    type Output = Result<HandlerResult>;

    #[inline(always)]
    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        self.inner.as_mut().poll(cx).map(Ok)
    }
}

/// Future returned by [`Next::run`], dispatching the next middleware layer or terminal
/// handler synchronously on `run()` without an extra async state machine or `Arc<dyn Middleware>`
/// refcount clone.
struct NextFuture(NextFutureInner);

enum NextFutureInner {
    Middleware(MiddlewareFuture),
    Handler(HandlerFuture),
}

impl Future for NextFuture {
    type Output = Result<HandlerResult>;

    #[inline(always)]
    fn poll(
        self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match &mut self.get_mut().0 {
            NextFutureInner::Middleware(fut) => fut.as_mut().poll(cx),
            NextFutureInner::Handler(fut) => Pin::new(fut).poll(cx),
        }
    }
}

impl Next {
    /// Runs the remaining chain. The result has not been queued or sent yet.
    pub fn run(
        self,
        request: MiddlewareRequest,
    ) -> impl Future<Output = Result<HandlerResult>> + Send + 'static {
        if let Some(entries) = self.route.middleware.as_deref()
            && let Some(middleware) = entries.get(self.index)
        {
            // Borrow `&*middleware` directly from `self.route` while cloning only the
            // `Arc<Route>` handle for the next `Next`, avoiding `Arc<dyn Middleware>`
            // refcount churn and an extra `async fn` state machine.
            let next = Next {
                route: Arc::clone(&self.route),
                index: self.index + 1,
            };
            let fut = middleware.call(request, next);
            return NextFuture(NextFutureInner::Middleware(fut));
        }
        NextFuture(NextFutureInner::Handler(
            self.route.start_observed_handler(request.into_context()),
        ))
    }
}
