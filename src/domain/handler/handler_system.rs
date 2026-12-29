use std::{future::Future, marker::PhantomData, net::SocketAddr, pin::Pin, sync::Arc};

use super::request_context::RequestContext;
use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::input_buf_vo::InputBufVO;
use crate::domain::model::session::SessionHandle;
use crate::domain::state::state_registry::StateRegistry;

/// Domain port implemented by the server online-client directory.
pub(crate) trait ClientsDirectory: Send + Sync {
    fn all_client_addrs(&self) -> Vec<SocketAddr>;
}

pub(crate) type ClientsDirectoryRef = Arc<dyn ClientsDirectory>;

/// Borrowable source that materializes a [`ClientsDirectoryRef`] only when a handler extracts
/// [`ClientsContext`], keeping the hot path free of extra clones or casts.
pub(crate) trait ClientsDirectorySource: Send + Sync {
    fn to_directory(&self) -> ClientsDirectoryRef;
}

impl ClientsDirectorySource for ClientsDirectoryRef {
    fn to_directory(&self) -> ClientsDirectoryRef {
        Arc::clone(self)
    }
}

pub(crate) struct ParamContext<'a> {
    pub(crate) input_buf_vo: &'a InputBufVO,
    pub(crate) clients: Option<&'a dyn ClientsDirectorySource>,
    pub(crate) states: &'a Arc<StateRegistry>,
    pub(crate) method_id: u16,
    pub(crate) peer_addr: SocketAddr,
    pub(crate) session: &'a SessionHandle,
    pub(crate) request_context: Option<&'a RequestContext>,
}

#[derive(Clone)]
pub(crate) struct HandlerContext {
    pub(crate) input_buf_vo: InputBufVO,
    pub(crate) clients_context: ClientsContext,
    pub(crate) states: Arc<StateRegistry>,
    pub(crate) request_context: RequestContext,
}

impl HandlerContext {
    pub(crate) fn new(
        input_buf_vo: InputBufVO,
        clients_context: ClientsContext,
        states: Arc<StateRegistry>,
        request_context: RequestContext,
    ) -> Self {
        HandlerContext {
            input_buf_vo,
            clients_context,
            states,
            request_context,
        }
    }

    pub(crate) fn as_param_context(&self) -> ParamContext<'_> {
        ParamContext {
            input_buf_vo: &self.input_buf_vo,
            clients: self
                .clients_context
                .clients
                .as_ref()
                .map(|c| c as &dyn ClientsDirectorySource),
            states: &self.states,
            method_id: self.request_context.method_id(),
            peer_addr: self.request_context.peer_addr(),
            session: self.request_context.session(),
            request_context: Some(&self.request_context),
        }
    }
}

#[derive(Clone)]
#[cfg(feature = "server")]
pub struct ClientsContext {
    clients: Option<ClientsDirectoryRef>,
}

impl ClientsContext {
    pub(crate) fn new(clients: ClientsDirectoryRef) -> Self {
        Self {
            clients: Some(clients),
        }
    }

    pub(crate) fn new_none() -> Self {
        Self { clients: None }
    }

    #[cfg(feature = "server")]
    pub async fn get_all_clients_addrs(&self) -> Vec<SocketAddr> {
        match &self.clients {
            Some(clients) => clients.all_client_addrs(),
            None => Vec::new(),
        }
    }
}

pub(crate) trait IHandler: Send + Sync + 'static {
    fn handler(
        &self,
        context: &ParamContext<'_>,
    ) -> Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>>;

    /// Reports whether this handler's parameters include [`ClientsContext`].
    ///
    /// Routes whose terminal handler never extracts `ClientsContext` skip cloning
    /// and trait-object coercing `ClientsDirectoryRef` on every middleware request.
    #[inline(always)]
    fn needs_clients(&self) -> bool {
        true
    }
}

impl<Param: SystemParam, F: SystemParamFunction<Param>> IHandler for FunctionSystem<F, Param> {
    fn handler(
        &self,
        context: &ParamContext<'_>,
    ) -> Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>> {
        let param = Param::State::get_param(&self.1, context);
        self.0.run(param)
    }

    #[inline(always)]
    fn needs_clients(&self) -> bool {
        Param::NEEDS_CLIENTS
    }
}

pub(crate) trait SystemParam: Send + Sync + 'static {
    type State: SystemParamState<Item = Self>;

    /// Whether extracting this parameter requires `ParamContext::clients`.
    const NEEDS_CLIENTS: bool = false;
}

pub(crate) trait SystemParamState: Send + Sync + 'static {
    type Item: SystemParam<State = Self>;

    fn init() -> Self;

    fn get_param(state: &Self, context: &ParamContext<'_>) -> Self::Item;
}

#[derive(Clone)]
pub(crate) struct FunctionSystem<F, Param>(F, Param::State, PhantomData<Param>)
where
    Param: SystemParam + 'static,
    F: SystemParamFunction<Param> + 'static;

pub(crate) trait SystemParamFunction<Param>: Send + Sync + 'static {
    fn run(&self, params: Param) -> Pin<Box<dyn Future<Output = HandlerResult> + Send + 'static>>;
}

pub(crate) trait IntoSystem<Param>: Sized {
    type System: IHandler;
    fn to_system(self) -> Self::System;
}

impl<Param: SystemParam + 'static, F: SystemParamFunction<Param> + 'static> IntoSystem<Param>
    for F
{
    type System = FunctionSystem<F, Param>;

    fn to_system(self) -> Self::System {
        FunctionSystem(self, Param::State::init(), PhantomData)
    }
}
