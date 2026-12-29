use std::{net::SocketAddr, sync::Arc};

use tokio::{
    sync::{Semaphore, mpsc::Sender},
    task::JoinHandle,
};

use crate::{
    application::server::{
        backpressure::ConnectionQuota,
        lynn_user::{ClientsStructType, LynnUserSignal},
        server_tasks::ServerTasks,
    },
    infrastructure::connection::connection_limiter::ConnectionPermits,
};

#[cfg(test)]
#[path = "connection_lifetime_tests.rs"]
mod lifetime_tests;

pub(crate) struct ConnectionSession {
    pub(crate) handle: crate::domain::model::session::SessionHandle,
    pub(crate) writer: JoinHandle<std::io::Result<()>>,
    pub(crate) addr: SocketAddr,
    pub(crate) conn: Arc<ConnectionQuota>,
    pub(crate) permit: ConnectionPermits,
    pub(crate) clients: ClientsStructType,
    pub(crate) tasks: ServerTasks,
}

impl ConnectionSession {
    pub(crate) async fn finish_requests(permits: Arc<Semaphore>, mut remaining: usize) {
        // A peer's EOF drains only its requests; the server boundary drains all requests.
        while remaining > 0 {
            let batch = remaining.min(u32::MAX as usize) as u32;
            let Ok(permit) = permits.acquire_many(batch).await else {
                return;
            };
            permit.forget();
            remaining -= batch as usize;
        }
    }

    pub(crate) async fn close_writer(&mut self) {
        let sender = self
            .clients
            .get(&self.addr)
            .filter(|user| Arc::ptr_eq(&user.connection_quota(), &self.conn))
            .map(|user| user.response_sender());
        let tasks = &self.tasks;
        let conn = &self.conn;
        tokio::select! {
            _ = async {
                if let Some(sender) = sender {
                    queue_shutdown(sender, tasks).await;
                } else {
                    tasks.record_failure();
                }
                if !matches!((&mut self.writer).await, Ok(Ok(()))) {
                    tasks.record_failure();
                }
            } => {},
            _ = conn.wait_closed() => tasks.record_failure(),
        }
    }
}

async fn queue_shutdown(sender: Sender<LynnUserSignal>, tasks: &ServerTasks) {
    loop {
        if tasks.is_draining() {
            tasks.requests_finished().await;
            if sender.send(LynnUserSignal::Shutdown).await.is_err() {
                tasks.record_failure();
            }
            return;
        }
        let permit = tokio::select! {
            biased;
            _ = tasks.draining() => continue,
            permit = sender.reserve() => permit,
        };
        let Ok(permit) = permit else {
            tasks.record_failure();
            return;
        };
        if let Some(_admission) = tasks.try_admit() {
            permit.send(LynnUserSignal::Shutdown);
            return;
        }
    }
}

impl Drop for ConnectionSession {
    fn drop(&mut self) {
        self.writer.abort();
        self.clients.remove_if(&self.addr, |_, user| {
            Arc::ptr_eq(&user.connection_quota(), &self.conn)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        application::server::{
            lynn_user::{LynnUser, ResponseFrame},
            server_common::read_connection,
        },
        domain::{routing::router::LynnRouter, state::state_registry::StateRegistry},
        infrastructure::connection::connection_limiter::ConnectionLimiter,
        infrastructure::tcp::stream::{TransportReadHalf, TransportWriteHalf},
    };
    use bytes::BytesMut;
    use dashmap::DashMap;
    use std::{
        io,
        pin::Pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Poll, Waker},
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWrite},
        sync::Semaphore,
        time::{sleep, timeout},
    };

    #[tokio::test]
    async fn eof_waiting_for_queue_capacity_obeys_the_later_global_barrier() {
        let (_owner, tasks) = ServerTasks::new();
        let request = tasks.request();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        assert!(
            sender
                .try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
                    bytes::Bytes::from_static(b"queued"),
                )))
                .is_ok()
        );
        let mut shutdown = std::pin::pin!(queue_shutdown(sender.clone(), &tasks));
        let mut context = Context::from_waker(Waker::noop());
        assert!(shutdown.as_mut().poll(&mut context).is_pending());
        tasks.begin_draining();
        assert!(matches!(
            receiver.recv().await,
            Some(LynnUserSignal::SendResponse(_))
        ));
        assert!(shutdown.as_mut().poll(&mut context).is_pending());
        assert!(receiver.try_recv().is_err());
        assert!(
            sender
                .try_send(LynnUserSignal::SendResponse(ResponseFrame::unaccounted(
                    bytes::Bytes::from_static(b"accepted"),
                )))
                .is_ok()
        );
        request.complete();
        assert!(shutdown.as_mut().poll(&mut context).is_pending());
        assert!(matches!(
            receiver.recv().await,
            Some(LynnUserSignal::SendResponse(response)) if response.bytes == b"accepted"[..]
        ));
        timeout(Duration::from_secs(1), shutdown).await.unwrap();
        assert!(matches!(
            receiver.recv().await,
            Some(LynnUserSignal::Shutdown)
        ));
        assert!(!tasks.has_failed());
    }

    #[tokio::test]
    async fn closing_the_queue_while_waiting_for_accepted_requests_records_failure() {
        let (_owner, tasks) = ServerTasks::new();
        let request = tasks.request();
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        tasks.begin_draining();
        let mut shutdown = std::pin::pin!(queue_shutdown(sender, &tasks));
        let mut context = Context::from_waker(Waker::noop());
        assert!(shutdown.as_mut().poll(&mut context).is_pending());
        drop(receiver);
        request.complete();
        timeout(Duration::from_secs(1), shutdown).await.unwrap();
        assert!(tasks.has_failed());
    }

    struct BrokenWriter;

    impl AsyncWrite for BrokenWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn write_error_cleans_up_reader_online_entry_and_quota() {
        assert_writer_cleanup(TransportWriteHalf::boxed(BrokenWriter), 0).await;
    }

    #[tokio::test]
    async fn write_timeout_cleans_up_reader_online_entry_and_quota() {
        let (writer, _blocked_peer) = tokio::io::duplex(1);
        assert_writer_cleanup(TransportWriteHalf::boxed(writer), 1).await;
    }

    async fn assert_writer_cleanup(write_half: TransportWriteHalf, write_timeout_secs: u64) {
        let (_owner, tasks) = ServerTasks::new();
        let addr: SocketAddr = "127.0.0.1:9177".parse().unwrap();
        let clients = Arc::new(DashMap::new());
        let limiter = Arc::new(ConnectionLimiter::new(0, 1));
        let permit = limiter.acquire(addr.ip()).await;
        let global = Arc::new(AtomicUsize::new(1));
        let (user, writer) = LynnUser::new(
            write_half,
            write_timeout_secs,
            64,
            tasks.clone(),
            &crate::application::server::backpressure::test_backpressure(),
        );
        let send = user.send_response(&bytes::Bytes::from_static(b"response"));
        let self_target = user.response_target();
        let conn = user.connection_quota();
        clients.insert(addr, user);
        let session = ConnectionSession {
            handle: crate::domain::model::session::SessionHandle::closed_for_test(),
            writer,
            clients: clients.clone(),
            addr,
            conn,
            permit: ConnectionPermits {
                per_ip: permit,
                global: Some(global.clone()),
                observation: None,
            },
            tasks,
        };
        let (read, mut peer) = tokio::io::duplex(64);
        let ctx = Arc::new(
            crate::application::server::server_common::ServerConnectionContext {
                clients: clients.clone(),
                lynn_router: Arc::new(LynnRouter::new()),
                states: Arc::new(StateRegistry::new()),
                task_slots: Arc::new(Semaphore::new(1)),
                tasks: session.tasks.clone(),
                backpressure: crate::application::server::backpressure::test_backpressure(),
                process_limit: 1,
                read_timeout_secs: 0,
                max_receive_bytes_size: 16384,
                message_header_mark: 9177,
                message_tail_mark: 7719,
            },
        );
        tokio::spawn(read_connection(
            TransportReadHalf::boxed(read),
            self_target,
            Arc::new(Semaphore::new(1)),
            ctx,
            session,
        ));
        send.await;
        timeout(Duration::from_secs(2), async {
            while !clients.is_empty() {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert!(limiter.acquire(addr.ip()).await.is_some());
        assert_eq!(global.load(Ordering::Acquire), 0);
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn stale_cleanup_does_not_remove_replacement_connection() {
        let (_owner, tasks) = ServerTasks::new();
        let addr: SocketAddr = "127.0.0.1:9177".parse().unwrap();
        let clients = Arc::new(DashMap::new());
        let limiter = Arc::new(ConnectionLimiter::new(0, 2));
        let (old_user, writer) = LynnUser::new(
            TransportWriteHalf::boxed(tokio::io::sink()),
            0,
            64,
            tasks.clone(),
            &crate::application::server::backpressure::test_backpressure(),
        );
        let old_conn = old_user.connection_quota();
        clients.insert(addr, old_user);
        let session = ConnectionSession {
            handle: crate::domain::model::session::SessionHandle::closed_for_test(),
            writer,
            clients: clients.clone(),
            addr,
            conn: old_conn,
            permit: ConnectionPermits {
                per_ip: limiter.acquire(addr.ip()).await,
                global: None,
                observation: None,
            },
            tasks: tasks.clone(),
        };
        let new_permit = limiter.acquire(addr.ip()).await;
        let (new_user, new_writer) = LynnUser::new(
            TransportWriteHalf::boxed(tokio::io::sink()),
            0,
            64,
            tasks,
            &crate::application::server::backpressure::test_backpressure(),
        );
        clients.insert(addr, new_user);
        drop(session);
        assert!(clients.contains_key(&addr));
        let third = limiter.acquire(addr.ip()).await;
        assert!(third.is_some());
        assert!(limiter.acquire(addr.ip()).await.is_none());
        drop(third);
        drop(new_permit);
        new_writer.abort();
    }

    #[tokio::test]
    async fn backpressured_response_does_not_hold_clients_map_lock() {
        let (_owner, tasks) = ServerTasks::new();
        let addr: SocketAddr = "127.0.0.1:9177".parse().unwrap();
        let clients = Arc::new(DashMap::new());
        let (transport, _peer) = tokio::io::duplex(1);
        let (user, writer) = LynnUser::new(
            TransportWriteHalf::boxed(transport),
            0,
            64,
            tasks,
            &crate::application::server::backpressure::test_backpressure(),
        );
        let response = bytes::Bytes::from_static(b"pending");
        user.send_response(&response).await;
        tokio::task::yield_now().await;
        for _ in 0..crate::const_config::DEFAULT_SYSTEM_CHANNEL_SIZE {
            user.send_response(&response).await;
        }
        clients.insert(addr, user);
        let pending = clients.get(&addr).unwrap().send_response(&response);
        assert!(clients.remove(&addr).is_some());
        writer.abort();
        timeout(Duration::from_secs(1), pending).await.unwrap();
    }
}
