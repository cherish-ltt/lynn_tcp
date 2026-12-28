use crate::domain::handler::{
    handler_system::{HandlerContext, IHandler, IntoSystem, ParamContext},
    middleware::{Middleware, MiddlewareChain, MiddlewareFuture, Next},
    request_context::MiddlewareRequest,
};
use crate::domain::model::handler_result::HandlerResult;
use crate::infrastructure::metrics::metrics::{METRICS, observe_processing_duration_local};
use dashmap::DashMap;
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, OnceLock},
    time::Instant,
};
use tracing::warn;

const FAST_ROUTE_TABLE_LEN: usize = 256;

pub(crate) struct DurationGuard(Instant);

impl DurationGuard {
    #[inline(always)]
    pub(crate) fn start() -> Self {
        Self(Instant::now())
    }
}

impl Drop for DurationGuard {
    #[inline(always)]
    fn drop(&mut self) {
        METRICS
            .messages
            .processing_duration_seconds
            .observe(self.0.elapsed().as_secs_f64());
    }
}

/// Thread-local duration guard for synchronous handler fast paths.
///
/// Observes elapsed time into the thread-local `LocalHistogram` on drop
/// (including unwind on handler panic) without calling `start_timer()`,
/// avoiding per-request heap allocations and global CAS contention. If the
/// handler yields `Poll::Pending`, convert via [`Self::into_global`] before
/// spawning so completion observes the global histogram immediately.
pub(crate) struct LocalDurationGuard {
    started: Instant,
    active: bool,
}

impl LocalDurationGuard {
    #[inline(always)]
    pub(crate) fn start() -> Self {
        Self {
            started: Instant::now(),
            active: true,
        }
    }

    #[inline(always)]
    pub(crate) fn into_global(mut self) -> DurationGuard {
        self.active = false;
        DurationGuard(self.started)
    }
}

impl Drop for LocalDurationGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if self.active {
            observe_processing_duration_local(self.started.elapsed().as_secs_f64());
        }
    }
}

pub(crate) struct Route {
    handler: Arc<dyn IHandler>,
    pub(crate) middleware: Option<Box<[Arc<dyn Middleware>]>>,
}

impl Route {
    #[inline(always)]
    pub(crate) fn has_middleware(&self) -> bool {
        self.middleware.is_some()
    }

    #[inline(always)]
    pub(crate) fn start_handler_local(
        &self,
        context: &ParamContext<'_>,
    ) -> (
        LocalDurationGuard,
        Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>>,
    ) {
        let guard = LocalDurationGuard::start();
        let fut = self.handler.handler(context);
        (guard, fut)
    }

    pub(crate) fn start_middleware(self: Arc<Self>, context: HandlerContext) -> MiddlewareFuture {
        let first = self
            .middleware
            .as_ref()
            .and_then(|entries| entries.first())
            .cloned();
        match first {
            Some(middleware) => middleware.call(
                MiddlewareRequest::new(context),
                Next {
                    route: self,
                    index: 1,
                },
            ),
            None => Box::pin(async move { Ok(self.run_handler(context).await) }),
        }
    }

    pub(crate) async fn run(
        self: Arc<Self>,
        context: HandlerContext,
    ) -> crate::Result<HandlerResult> {
        if self.middleware.is_none() {
            return Ok(self.run_handler(context).await);
        }
        Next {
            route: self,
            index: 0,
        }
        .run(MiddlewareRequest::new(context))
        .await
    }

    pub(crate) async fn run_handler(&self, context: HandlerContext) -> HandlerResult {
        let _guard = DurationGuard::start();
        self.handler.handler(&context.as_param_context()).await
    }
}

struct FrozenRoutes {
    fast: Box<[Option<Arc<Route>>]>,
    slow: HashMap<u16, Arc<Route>>,
}

pub(crate) struct LynnRouter {
    routes: DashMap<u16, Arc<Route>>,
    frozen: OnceLock<FrozenRoutes>,
}

impl LynnRouter {
    pub(crate) fn new() -> Self {
        Self {
            routes: DashMap::new(),
            frozen: OnceLock::new(),
        }
    }

    pub(crate) fn add_router<Param>(&self, method_id: u16, handler: impl IntoSystem<Param>) {
        self.add_router_with_middleware(method_id, handler, MiddlewareChain::new());
    }

    pub(crate) fn add_router_with_middleware<Param>(
        &self,
        method_id: u16,
        handler: impl IntoSystem<Param>,
        chain: MiddlewareChain,
    ) {
        if self.routes.contains_key(&method_id) {
            warn!(
                "Router - Duplicate method_id {} detected, existing handler will be overwritten",
                method_id
            );
        }
        self.routes.insert(
            method_id,
            Arc::new(Route {
                handler: Arc::new(handler.to_system()),
                middleware: (!chain.entries.is_empty()).then(|| chain.entries.into_boxed_slice()),
            }),
        );
    }

    pub(crate) fn freeze(&self, global: MiddlewareChain) {
        if !global.entries.is_empty() {
            for mut route in self.routes.iter_mut() {
                let mut entries = global.entries.clone();
                if let Some(local) = &route.middleware {
                    entries.extend(local.iter().cloned());
                }
                *route = Arc::new(Route {
                    handler: route.handler.clone(),
                    middleware: Some(entries.into_boxed_slice()),
                });
            }
        }
        let mut fast: Vec<Option<Arc<Route>>> = vec![None; FAST_ROUTE_TABLE_LEN];
        let mut slow = HashMap::new();
        for entry in self.routes.iter() {
            let id = *entry.key();
            let route = entry.value().clone();
            if (id as usize) < FAST_ROUTE_TABLE_LEN {
                fast[id as usize] = Some(route);
            } else {
                slow.insert(id, route);
            }
        }
        let _ = self.frozen.set(FrozenRoutes {
            fast: fast.into_boxed_slice(),
            slow,
        });
    }

    #[inline(always)]
    pub(crate) fn get_handler_by_method_id(&self, method_id: &u16) -> Option<Arc<Route>> {
        let id = *method_id;
        if let Some(frozen) = self.frozen.get() {
            return if (id as usize) < FAST_ROUTE_TABLE_LEN {
                frozen.fast[id as usize].clone()
            } else {
                frozen.slow.get(&id).cloned()
            };
        }
        self.routes.get(method_id).map(|ref_| ref_.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::model::handler_result::HandlerResult;

    async fn noop() -> HandlerResult {
        HandlerResult::new_without_send()
    }

    #[test]
    fn register_and_lookup() {
        let router = LynnRouter::new();
        assert!(router.get_handler_by_method_id(&1).is_none());

        router.add_router(1, noop);
        assert!(router.get_handler_by_method_id(&1).is_some());
        assert!(router.get_handler_by_method_id(&2).is_none());
    }

    #[test]
    fn duplicate_registration_overwrites_without_panicking() {
        let router = LynnRouter::new();
        router.add_router(1, noop);
        router.add_router(1, noop); // triggers the duplicate warning path
        assert!(router.get_handler_by_method_id(&1).is_some());
    }

    #[test]
    fn empty_chain_freezes_without_a_middleware_allocation() {
        let router = LynnRouter::new();
        router.add_router(1, noop);
        let before = router.get_handler_by_method_id(&1).unwrap();
        router.freeze(MiddlewareChain::new());
        let after = router.get_handler_by_method_id(&1).unwrap();
        assert!(Arc::ptr_eq(&before, &after));
        assert!(after.middleware.is_none());
    }

    #[test]
    fn concurrent_registration_and_lookup() {
        let router = Arc::new(LynnRouter::new());
        let mut handles = Vec::new();
        for i in 0..8u16 {
            let router = router.clone();
            handles.push(std::thread::spawn(move || {
                router.add_router(i, noop);
                assert!(router.get_handler_by_method_id(&i).is_some());
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
    }
}
