use super::*;
use crate::{
    application::server::{
        connection_session::ConnectionSession, lynn_user::LynnUser, server_common::read_connection,
        session_port::new_session_handle,
    },
    domain::model::session::SessionObserver,
    infrastructure::connection::connection_limiter::ConnectionPermits,
    infrastructure::tcp::session_io::SessionIo,
};
use std::{
    io,
    pin::Pin,
    sync::atomic::AtomicUsize,
    task::{Context, Poll},
};
use tokio::{
    io::AsyncWrite,
    sync::{Notify, Semaphore},
    time::timeout,
};

#[derive(Clone, Copy)]
enum Block {
    Write,
    Flush,
    Shutdown,
    Error,
}

struct ControlledWriter {
    block: Block,
    written: Arc<AtomicUsize>,
    blocked: Arc<Notify>,
    _state: Arc<()>,
}

impl AsyncWrite for ControlledWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let count = if matches!(self.block, Block::Write) {
            if self.written.load(Ordering::SeqCst) != 0 {
                self.blocked.notify_one();
                return Poll::Pending;
            }
            bytes.len().min(3)
        } else {
            bytes.len()
        };
        self.written.fetch_add(count, Ordering::SeqCst);
        Poll::Ready(Ok(count))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        if matches!(self.block, Block::Flush) {
            self.blocked.notify_one();
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.block {
            Block::Shutdown => Poll::Pending,
            Block::Error => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            _ => Poll::Ready(Ok(())),
        }
    }
}

#[tokio::test]
async fn one_deadline_cancels_blocked_write_flush_shutdown_and_full_queue() {
    for block in [Block::Write, Block::Flush, Block::Shutdown, Block::Error] {
        let state = Arc::new(());
        let weak = Arc::downgrade(&state);
        let server = LynnServer::new_with_config(
            crate::application::server::server_config::LynnServerConfigBuilder::new()
                .with_addr("127.0.0.1:0")
                .unwrap()
                .with_server_max_taskpool_size(&2)
                .build(),
        )
        .await
        .with_state(state.clone());
        let tasks = server.tasks.clone();
        let written = Arc::new(AtomicUsize::new(0));
        let blocked = Arc::new(Notify::new());
        let address: SocketAddr = "127.0.0.1:60000".parse().unwrap();
        let (completion, observer) = SessionObserver::new();
        let (user, writer) = LynnUser::new(
            Box::new(SessionIo::new(
                ControlledWriter {
                    block,
                    written: written.clone(),
                    blocked: blocked.clone(),
                    _state: state,
                },
                completion.clone(),
                tasks.connection(),
            ))
            .into(),
            0,
            64,
            tasks.clone(),
            &crate::application::server::backpressure::test_backpressure(),
        );
        let handle = new_session_handle(&user, observer.clone(), tasks.clone(), (9177, 7719));
        user.send_response(&bytes::Bytes::from_static(b"response"))
            .await;
        if matches!(block, Block::Write | Block::Flush) {
            timeout(Duration::from_secs(2), blocked.notified())
                .await
                .unwrap();
            for _ in 0..crate::const_config::DEFAULT_SYSTEM_CHANNEL_SIZE {
                user.send_response(&bytes::Bytes::from_static(b"never-retried"))
                    .await;
            }
        }
        let global = Arc::new(AtomicUsize::new(1));
        let limiter = Arc::new(ConnectionLimiter::new(0, 1));
        let permit = ConnectionPermits {
            global: Some(global.clone()),
            per_ip: limiter.acquire(address.ip()).await,
            observation: None,
        };
        let self_target = user.response_target();
        let conn = user.connection_quota();
        server.clients.0.insert(address, user);
        let session = ConnectionSession {
            handle,
            writer,
            clients: server.clients.0.clone(),
            addr: address,
            conn,
            permit,
            tasks: tasks.clone(),
        };
        let (read, _peer) = tokio::io::duplex(64);
        let ctx = Arc::new(
            crate::application::server::server_common::ServerConnectionContext {
                clients: server.clients.0.clone(),
                lynn_router: server.lynn_router.clone(),
                states: server.state_registry.clone(),
                task_slots: Arc::new(Semaphore::new(1)),
                tasks: tasks.clone(),
                backpressure: crate::application::server::backpressure::test_backpressure(),
                process_limit: 1,
                read_timeout_secs: 0,
                max_receive_bytes_size: 16384,
                message_header_mark: 9177,
                message_tail_mark: 7719,
            },
        );
        tasks.spawn(read_connection(
            Box::new(SessionIo::new(read, completion, tasks.connection())).into(),
            self_target,
            Arc::new(Semaphore::new(1)),
            ctx,
            session,
        ));
        let outcome = timeout(
            Duration::from_secs(2),
            server.start_with_shutdown(async {}, Duration::from_millis(40)),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            outcome,
            if matches!(block, Block::Error) {
                ShutdownOutcome::Incomplete
            } else {
                ShutdownOutcome::TimedOut
            }
        );
        assert!(observer.is_closed());
        assert!(weak.upgrade().is_none());
        assert_eq!(global.load(Ordering::Acquire), 0);
        assert!(limiter.acquire(address.ip()).await.is_some());
        assert_eq!(
            written.load(Ordering::SeqCst),
            if matches!(block, Block::Write) { 3 } else { 8 }
        );
        timeout(Duration::from_secs(1), tasks.finished())
            .await
            .unwrap();
    }
}
