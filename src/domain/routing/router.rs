use crate::domain::handler::{
    handler_system::{HandlerContext, IHandler, IntoSystem, ParamContext},
    middleware::{Middleware, MiddlewareChain, MiddlewareFuture, Next},
    request_context::MiddlewareRequest,
};
use crate::domain::model::handler_result::HandlerResult;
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

/// Zero-allocation callback invoked when a terminal handler finishes (including panic unwind or cancel).
pub(crate) type DurationObserver = fn(f64);

struct ObserveDurationGuard {
    started: Instant,
    observer: DurationObserver,
}

impl ObserveDurationGuard {
    #[inline(always)]
    fn start(observer: DurationObserver) -> Self {
        Self {
            started: Instant::now(),
            observer,
        }
    }
}

impl Drop for ObserveDurationGuard {
    #[inline(always)]
    fn drop(&mut self) {
        (self.observer)(self.started.elapsed().as_secs_f64());
    }
}

pub(crate) struct Route {
    handler: Arc<dyn IHandler>,
    pub(crate) middleware: Option<Box<[Arc<dyn Middleware>]>>,
    duration_observer: Option<DurationObserver>,
}

impl Route {
    #[inline(always)]
    pub(crate) fn has_middleware(&self) -> bool {
        self.middleware.is_some()
    }

    #[inline(always)]
    pub(crate) fn start_handler(
        &self,
        context: &ParamContext<'_>,
    ) -> Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>> {
        self.handler.handler(context)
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
        let _guard = self.duration_observer.map(ObserveDurationGuard::start);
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
    duration_observer: Option<DurationObserver>,
}

impl LynnRouter {
    pub(crate) fn new() -> Self {
        Self {
            routes: DashMap::new(),
            frozen: OnceLock::new(),
            duration_observer: None,
        }
    }

    pub(crate) fn with_duration_observer(observer: DurationObserver) -> Self {
        Self {
            routes: DashMap::new(),
            frozen: OnceLock::new(),
            duration_observer: Some(observer),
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
                duration_observer: self.duration_observer,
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
                    duration_observer: route.duration_observer,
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

    /// Looks up a frozen route by reference without cloning its `Arc`.
    ///
    /// Returns `Some(route)` when the router is frozen and `method_id` exists;
    /// returns `None` when not yet frozen or when `method_id` is absent.
    #[inline(always)]
    pub(crate) fn get_frozen_ref(&self, method_id: u16) -> Option<&Arc<Route>> {
        let frozen = self.frozen.get()?;
        if (method_id as usize) < FAST_ROUTE_TABLE_LEN {
            frozen.fast[method_id as usize].as_ref()
        } else {
            frozen.slow.get(&method_id)
        }
    }

    #[inline(always)]
    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen.get().is_some()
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

    #[test]
    fn duration_observer_records_on_drop_and_survives_freeze() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        static OBSERVED: AtomicUsize = AtomicUsize::new(0);
        fn record(_secs: f64) {
            OBSERVED.fetch_add(1, Ordering::Relaxed);
        }

        let before = OBSERVED.load(Ordering::Relaxed);
        {
            let _guard = ObserveDurationGuard::start(record);
        }
        assert_eq!(OBSERVED.load(Ordering::Relaxed), before + 1);

        let _ = std::panic::catch_unwind(|| {
            let _guard = ObserveDurationGuard::start(record);
            panic!("intentional unwind");
        });
        assert_eq!(OBSERVED.load(Ordering::Relaxed), before + 2);

        let router = LynnRouter::with_duration_observer(record);
        router.add_router(1, noop);
        router.freeze(MiddlewareChain::new().with(|req, next| next.run(req)));
        let route = router.get_handler_by_method_id(&1).unwrap();
        assert!(route.duration_observer.is_some());
    }

    #[test]
    fn frozen_ref_lookup_skips_arc_clone_on_fast_and_slow_paths() {
        let router = LynnRouter::new();
        router.add_router(1, noop);
        router.add_router(300, noop);
        assert!(!router.is_frozen());
        assert!(router.get_frozen_ref(1).is_none());

        router.freeze(MiddlewareChain::new());
        assert!(router.is_frozen());
        assert!(router.get_frozen_ref(2).is_none());

        let fast_ref = router.get_frozen_ref(1).unwrap();
        let slow_ref = router.get_frozen_ref(300).unwrap();
        let fast_count = Arc::strong_count(fast_ref);
        let slow_count = Arc::strong_count(slow_ref);

        for _ in 0..8 {
            let r1 = router.get_frozen_ref(1).unwrap();
            let r2 = router.get_frozen_ref(300).unwrap();
            assert!(Arc::ptr_eq(r1, fast_ref));
            assert!(Arc::ptr_eq(r2, slow_ref));
            assert_eq!(Arc::strong_count(r1), fast_count);
            assert_eq!(Arc::strong_count(r2), slow_count);
        }
    }
}
