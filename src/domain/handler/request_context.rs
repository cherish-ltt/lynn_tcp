use std::{
    any::{Any, TypeId},
    net::SocketAddr,
    sync::Arc,
};

use crate::domain::model::input_buf_vo::InputBufVO;
use crate::domain::model::session::SessionHandle;
use crate::domain::state::app_state::AppState;
use crate::domain::state::state_registry::StateRegistry;

use super::handler_system::{ClientsContext, HandlerContext};

type AnyValue = Arc<dyn Any + Send + Sync>;

#[derive(Clone)]
enum RequestData {
    One(TypeId, AnyValue),
    Many(Arc<Vec<(TypeId, AnyValue)>>),
}

impl RequestData {
    fn get(&self, target: TypeId) -> Option<&AnyValue> {
        match self {
            Self::One(type_id, value) => (*type_id == target).then_some(value),
            Self::Many(entries) => entries
                .iter()
                .find(|(type_id, _)| *type_id == target)
                .map(|(_, value)| value),
        }
    }
}

enum StagedData {
    None,
    One(TypeId, AnyValue),
    Many(Vec<(TypeId, AnyValue)>),
}

impl StagedData {
    fn insert(&mut self, type_id: TypeId, value: AnyValue) -> Option<AnyValue> {
        match std::mem::replace(self, Self::None) {
            Self::None => {
                *self = Self::One(type_id, value);
                None
            },
            Self::One(existing_id, existing_value) if existing_id == type_id => {
                *self = Self::One(existing_id, value);
                Some(existing_value)
            },
            Self::One(first_id, first_value) => {
                *self = Self::Many(vec![(first_id, first_value), (type_id, value)]);
                None
            },
            Self::Many(mut entries) => {
                let previous = if let Some((_, existing)) =
                    entries.iter_mut().find(|(id, _)| *id == type_id)
                {
                    Some(std::mem::replace(existing, value))
                } else {
                    entries.push((type_id, value));
                    None
                };
                *self = Self::Many(entries);
                previous
            },
        }
    }

    fn get(&self, target: TypeId) -> Option<&AnyValue> {
        match self {
            Self::None => None,
            Self::One(type_id, value) => (*type_id == target).then_some(value),
            Self::Many(entries) => entries
                .iter()
                .find(|(type_id, _)| *type_id == target)
                .map(|(_, value)| value),
        }
    }

    fn freeze(self) -> Option<RequestData> {
        match self {
            Self::None => None,
            Self::One(type_id, value) => Some(RequestData::One(type_id, value)),
            Self::Many(entries) => Some(RequestData::Many(Arc::new(entries))),
        }
    }

    fn from_request_data(data: Option<RequestData>) -> Self {
        match data {
            None => Self::None,
            Some(RequestData::One(type_id, value)) => Self::One(type_id, value),
            Some(RequestData::Many(entries)) => Self::Many(
                Arc::try_unwrap(entries).unwrap_or_else(|shared| shared.as_ref().clone()),
            ),
        }
    }
}

/// Read-only metadata and typed data belonging to one matched request.
///
/// Missing data returns `None`; server-wide state remains in `AppState<T>`.
#[derive(Clone)]
pub struct RequestContext {
    method_id: u16,
    peer_addr: SocketAddr,
    session: SessionHandle,
    data: Option<RequestData>,
}

impl RequestContext {
    pub(crate) fn new(method_id: u16, peer_addr: SocketAddr, session: SessionHandle) -> Self {
        Self::with_data(method_id, peer_addr, session, None)
    }

    fn with_data(
        method_id: u16,
        peer_addr: SocketAddr,
        session: SessionHandle,
        data: Option<RequestData>,
    ) -> Self {
        Self {
            method_id,
            peer_addr,
            session,
            data,
        }
    }

    fn into_parts(self) -> (u16, SocketAddr, SessionHandle, Option<RequestData>) {
        (self.method_id, self.peer_addr, self.session, self.data)
    }

    pub fn method_id(&self) -> u16 {
        self.method_id
    }

    /// The transport peer address, not an authenticated user identity.
    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    /// The original connection captured before this request was queued.
    pub fn session(&self) -> &SessionHandle {
        &self.session
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.data
            .as_ref()?
            .get(TypeId::of::<T>())?
            .clone()
            .downcast()
            .ok()
    }
}

/// An owned request passed through middleware without changing its route or payload.
pub struct MiddlewareRequest {
    input_buf_vo: InputBufVO,
    clients_context: ClientsContext,
    states: Arc<StateRegistry>,
    method_id: u16,
    peer_addr: SocketAddr,
    session: SessionHandle,
    data: StagedData,
}

impl MiddlewareRequest {
    pub(crate) fn new(context: HandlerContext) -> Self {
        let (method_id, peer_addr, session, data) = context.request_context.into_parts();
        Self {
            input_buf_vo: context.input_buf_vo,
            clients_context: context.clients_context,
            states: context.states,
            method_id,
            peer_addr,
            session,
            data: StagedData::from_request_data(data),
        }
    }

    pub(crate) fn from_parts(
        input_buf_vo: InputBufVO,
        clients_context: ClientsContext,
        states: Arc<StateRegistry>,
        method_id: u16,
        peer_addr: SocketAddr,
        session: SessionHandle,
    ) -> Self {
        Self {
            input_buf_vo,
            clients_context,
            states,
            method_id,
            peer_addr,
            session,
            data: StagedData::None,
        }
    }

    pub fn method_id(&self) -> u16 {
        self.method_id
    }

    pub fn peer_addr(&self) -> SocketAddr {
        self.peer_addr
    }

    pub fn session(&self) -> &SessionHandle {
        &self.session
    }

    /// Borrows the original business payload without advancing the handler's cursor.
    pub fn payload(&self) -> &[u8] {
        self.input_buf_vo.payload()
    }

    pub fn app_state<T: Send + Sync + 'static>(&self) -> Option<AppState<T>> {
        self.states.get::<T>().map(AppState::new)
    }

    /// Replaces data of the same type and returns the previous value, if any.
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) -> Option<Arc<T>> {
        self.data
            .insert(TypeId::of::<T>(), Arc::new(value))?
            .downcast()
            .ok()
    }

    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.data.get(TypeId::of::<T>())?.clone().downcast().ok()
    }

    pub(crate) fn into_context(self) -> HandlerContext {
        HandlerContext::new(
            self.input_buf_vo,
            self.clients_context,
            self.states,
            RequestContext::with_data(
                self.method_id,
                self.peer_addr,
                self.session,
                self.data.freeze(),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        handler::handler_system::ClientsContext, model::input_buf_vo::InputBufVO,
        state::state_registry::StateRegistry,
    };

    fn context() -> HandlerContext {
        let addr = "127.0.0.1:1234".parse().unwrap();
        HandlerContext::new(
            InputBufVO::new([1, 7, 0, 42].as_slice().into(), addr),
            ClientsContext::new_none(),
            Arc::new(StateRegistry::new()),
            RequestContext::new(7, addr, SessionHandle::closed_for_test()),
        )
    }

    #[test]
    fn empty_request_never_creates_a_data_map_or_shared_snapshot() {
        let context = context();
        assert!(context.request_context.data.is_none());
        let request = MiddlewareRequest::new(context);
        assert!(matches!(request.data, StagedData::None));
        assert_eq!(request.payload(), &[42]);
        assert!(request.get::<u32>().is_none());
        let frozen = request.into_context().request_context;
        assert!(frozen.data.is_none());
        assert!(frozen.get::<u32>().is_none());
        let cloned = frozen.clone();
        assert!(cloned.data.is_none());
        assert!(cloned.get::<u32>().is_none());
    }

    #[test]
    fn single_entry_replaces_in_place_and_preserves_clone_ptr_eq() {
        let mut first = MiddlewareRequest::new(context());
        let second = MiddlewareRequest::new(context());
        assert!(first.insert(10_u32).is_none());
        assert!(matches!(first.data, StagedData::One(_, _)));
        assert_eq!(*first.insert(20_u32).unwrap(), 10);
        assert!(matches!(first.data, StagedData::One(_, _)));
        let value = first.get::<u32>().unwrap();
        assert!(first.get::<u64>().is_none());
        let frozen = first.into_context().request_context;
        assert!(matches!(frozen.data, Some(RequestData::One(_, _))));
        let frozen_val = frozen.get::<u32>().unwrap();
        assert!(Arc::ptr_eq(&value, &frozen_val));
        let cloned = frozen.clone();
        assert!(Arc::ptr_eq(&frozen_val, &cloned.get::<u32>().unwrap()));
        assert!(second.get::<u32>().is_none());
        assert!(frozen.get::<u64>().is_none());
        assert!(cloned.get::<u64>().is_none());
    }

    #[test]
    fn many_entries_support_insert_replace_missing_and_clone_ptr_eq() {
        let mut request = MiddlewareRequest::new(context());
        assert!(request.insert(1_u32).is_none());
        assert!(request.insert("alice".to_string()).is_none());
        assert!(matches!(request.data, StagedData::Many(_)));
        assert!(request.insert(true).is_none());
        assert_eq!(*request.insert(2_u32).unwrap(), 1);
        assert_eq!(*request.insert("bob".to_string()).unwrap(), "alice");

        let num = request.get::<u32>().unwrap();
        let name = request.get::<String>().unwrap();
        let flag = request.get::<bool>().unwrap();
        assert_eq!(*num, 2);
        assert_eq!(name.as_str(), "bob");
        assert!(*flag);
        assert!(request.get::<u64>().is_none());

        let frozen = request.into_context().request_context;
        assert!(matches!(frozen.data, Some(RequestData::Many(_))));
        let cloned = frozen.clone();
        assert!(Arc::ptr_eq(&num, &frozen.get::<u32>().unwrap()));
        assert!(Arc::ptr_eq(&num, &cloned.get::<u32>().unwrap()));
        assert!(Arc::ptr_eq(&name, &cloned.get::<String>().unwrap()));
        assert!(Arc::ptr_eq(&flag, &cloned.get::<bool>().unwrap()));
        assert!(frozen.get::<u64>().is_none());
        assert!(cloned.get::<u64>().is_none());
    }
}
