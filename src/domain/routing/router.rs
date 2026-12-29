use crate::domain::handler::{
    handler_system::{HandlerContext, IHandler, IntoSystem, ParamContext},
    middleware::{HandlerFuture, Middleware, MiddlewareChain, MiddlewareFuture, Next},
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

pub(crate) struct ObserveDurationGuard {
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
    needs_clients: bool,
}

impl Route {
    #[inline(always)]
    pub(crate) fn has_middleware(&self) -> bool {
        self.middleware.is_some()
    }

    #[inline(always)]
    pub(crate) fn needs_clients(&self) -> bool {
        self.needs_clients
    }

    #[inline(always)]
    pub(crate) fn start_handler(
        &self,
        context: &ParamContext<'_>,
    ) -> Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>> {
        self.handler.handler(context)
    }

    /// Starts the middleware chain by borrowing `&Arc<Route>` so the first layer is invoked
    /// directly via slice borrow (`&*entries[0]`) without cloning `Arc<dyn Middleware>`,
    /// performing only a single `Arc::clone(self)` to build `Next`.
    pub(crate) fn start_middleware(
        self: &Arc<Self>,
        request: MiddlewareRequest,
    ) -> MiddlewareFuture {
        if let Some([first, ..]) = self.middleware.as_deref() {
            return first.call(
                request,
                Next {
                    route: Arc::clone(self),
                    index: 1,
                },
            );
        }
        Box::pin(self.start_observed_handler(request.into_context()))
    }

    pub(crate) async fn run(
        self: Arc<Self>,
        context: HandlerContext,
    ) -> crate::Result<HandlerResult> {
        if self.middleware.is_none() {
            return self.start_observed_handler(context).await;
        }
        Next {
            route: self,
            index: 0,
        }
        .run(MiddlewareRequest::new(context))
        .await
    }

    #[inline]
    pub(crate) fn start_observed_handler(&self, context: HandlerContext) -> HandlerFuture {
        let guard = self.duration_observer.map(ObserveDurationGuard::start);
        let fut = self.handler.handler(&context.as_param_context());
        HandlerFuture::new(guard, fut)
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
        let system = handler.to_system();
        let needs_clients = system.needs_clients();
        self.routes.insert(
            method_id,
            Arc::new(Route {
                handler: Arc::new(system),
                middleware: (!chain.entries.is_empty()).then(|| chain.entries.into_boxed_slice()),
                duration_observer: self.duration_observer,
                needs_clients,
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
                    needs_clients: route.needs_clients,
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

    #[test]
    fn route_needs_clients_reflects_handler_parameter_signature_and_survives_freeze() {
        use crate::domain::handler::handler_system::ClientsContext;
        use crate::domain::handler::request_context::RequestContext;
        use crate::domain::model::input_buf_vo::InputBufVO;

        async fn without_clients(_input: InputBufVO, _ctx: RequestContext) -> HandlerResult {
            HandlerResult::new_without_send()
        }
        async fn with_clients(_input: InputBufVO, _clients: ClientsContext) -> HandlerResult {
            HandlerResult::new_without_send()
        }

        let router = LynnRouter::new();
        router.add_router(1, noop);
        router.add_router(2, without_clients);
        router.add_router(3, with_clients);
        router.freeze(MiddlewareChain::new().with(|req, next| next.run(req)));

        assert!(!router.get_frozen_ref(1).unwrap().needs_clients());
        assert!(!router.get_frozen_ref(2).unwrap().needs_clients());
        assert!(router.get_frozen_ref(3).unwrap().needs_clients());
    }

    #[tokio::test]
    async fn middleware_dispatch_borrows_entries_without_cloning_middleware_arc() {
        use crate::domain::handler::handler_system::ClientsContext;
        use crate::domain::model::input_buf_vo::InputBufVO;
        use crate::domain::model::session::SessionHandle;
        use crate::domain::state::state_registry::StateRegistry;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hops = Arc::new(AtomicUsize::new(0));
        let hops1 = Arc::clone(&hops);
        let hops2 = Arc::clone(&hops);

        let router = LynnRouter::new();
        router.add_router_with_middleware(
            1,
            noop,
            MiddlewareChain::new()
                .with(move |req, next| {
                    let hops1 = Arc::clone(&hops1);
                    async move {
                        hops1.fetch_add(1, Ordering::Relaxed);
                        next.run(req).await
                    }
                })
                .with(move |req, next| {
                    let hops2 = Arc::clone(&hops2);
                    async move {
                        hops2.fetch_add(1, Ordering::Relaxed);
                        next.run(req).await
                    }
                }),
        );
        router.freeze(MiddlewareChain::new());

        let route = router.get_frozen_ref(1).unwrap();
        let entries = route.middleware.as_deref().unwrap();
        assert_eq!(entries.len(), 2);
        let before_counts: Vec<usize> = entries.iter().map(Arc::strong_count).collect();

        let addr = "127.0.0.1:9000".parse().unwrap();
        let req = MiddlewareRequest::from_parts(
            InputBufVO::new([1, 1, 0].as_slice().into(), addr),
            ClientsContext::new_none(),
            Arc::new(StateRegistry::new()),
            1,
            addr,
            SessionHandle::closed_for_test(),
        );
        let fut = route.start_middleware(req);
        // Even while the middleware future is live before completion, no Arc<dyn Middleware>
        // entry should have been cloned.
        for (entry, &before) in entries.iter().zip(&before_counts) {
            assert_eq!(Arc::strong_count(entry), before);
        }
        let result = fut.await.unwrap();
        assert!(!result.get_is_send());
        assert_eq!(hops.load(Ordering::Relaxed), 2);
        for (entry, &before) in entries.iter().zip(&before_counts) {
            assert_eq!(Arc::strong_count(entry), before);
        }
    }
}
