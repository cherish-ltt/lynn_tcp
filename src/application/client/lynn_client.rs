use std::net::ToSocketAddrs;

use tokio::{sync::mpsc, sync::watch, task::JoinHandle};
use tracing::{Level, error, info, warn};
use tracing_subscriber::fmt;

use crate::application::client::client_config::{LynnClientConfig, LynnClientConfigBuilder};
use crate::application::client::client_connection::{ConnectionParams, connection_supervisor};
use crate::application::client::connection_state::ConnectionState;
use crate::domain::model::handler_result::HandlerResult;
use crate::domain::model::input_buf_vo::InputBufVO;
use crate::{LynnError, Result as LynnResult};

/// A client for communicating with a server over TCP.
///
/// The `LynnClient` struct represents a client that can connect to a server,
/// send data, and receive data. It uses a configuration object to specify the
/// server's IP address and other settings.
///
/// The connection is supervised: whenever it drops, the client automatically
/// attempts to reconnect (default: 3 attempts, 1s apart — configurable via
/// `LynnClientConfigBuilder::with_reconnect_max_attempts` /
/// `with_reconnect_interval_secs`). The user-facing channels survive
/// reconnections; [`LynnClient::is_connected`] reports the live state.
/// Dropping the client cancels its connection and heartbeat tasks, even if
/// cloned senders remain. Queued messages are not guaranteed to be delivered.
/// # Example
/// Use default config (If you want to use custom configuration, please use `LynnClientConfigBuilder`)
/// ```rust,no_run
/// use lynn_tcp::{
///     lynn_client::LynnClient,
///     lynn_tcp_dependents::*,
/// };
///
/// #[tokio::main]
/// async fn main() -> Result<(), Box<dyn std::error::Error>> {
///     // Initialize tracing or use app.logserver()
///     tracing_subscriber::fmt::init();
///     let mut client = LynnClient::new_with_addr("127.0.0.1:9177")
///             .await
///             .start()
///             .await;
///     if !client.is_connected() {
///         eprintln!("server unreachable");
///     }
///     let _ = client.send_data(HandlerResult::new_with_send_to_server(1, "hello".into()).expect("payload fits the protocol limit")).await;
///     let input_buf_vo = client.get_receive_data().await.unwrap();
///     Ok(())
/// }
/// ```
#[cfg(feature = "client")]
pub struct LynnClient<'a> {
    /// The configuration for the client.
    lynn_client_config: LynnClientConfig<'a>,
    /// The handle for the connection supervisor task (reconnects on disconnect).
    supervisor_join_handle: Option<JoinHandle<()>>,
    /// The sender for the write channel, valid across reconnections.
    tx_write: Option<mpsc::Sender<HandlerResult>>,
    /// The receiver for the read channel, valid across reconnections.
    rx_read: Option<mpsc::Receiver<InputBufVO>>,
    /// Live connection state, driven by the connection supervisor.
    connection_state: Option<watch::Receiver<ConnectionState>>,
}

impl<'a> LynnClient<'a> {
    /// Creates a new `LynnClient` with the given configuration.
    pub async fn new_with_config(lynn_client_config: LynnClientConfig<'a>) -> Self {
        Self {
            lynn_client_config,
            supervisor_join_handle: None,
            tx_write: None,
            rx_read: None,
            connection_state: None,
        }
    }

    #[deprecated(since = "1.1.7", note = "use `new_with_addr` instead")]
    pub async fn new_with_ipv4(server_ipv4: &'a str) -> Self {
        Self::new_with_addr(server_ipv4).await
    }

    /// Creates a new `LynnClient` targeting `server_addr`. Panics on invalid address.
    pub async fn new_with_addr<T: ToSocketAddrs>(server_addr: T) -> Self {
        let config = LynnClientConfigBuilder::new()
            .with_server_addr(server_addr)
            .expect("Invalid server address")
            .build();
        Self::new_with_config(config).await
    }

    /// Starts the client and returns it once initial connect attempts resolve.
    pub async fn start(mut self) -> Self {
        match self.run().await {
            Ok(_) => self,
            Err(e) => {
                error!("{e}");
                self
            },
        }
    }

    /// Starts the client, returning the original [`LynnError`] if configuration
    /// validation or initial connection fails.
    pub async fn try_start(mut self) -> LynnResult<Self> {
        self.run().await?;
        Ok(self)
    }

    /// Returns whether the client currently holds a live connection.
    pub fn is_connected(&self) -> bool {
        self.connection_state.as_ref().is_some_and(|state| {
            state.has_changed().is_ok()
                && matches!(*state.borrow(), ConnectionState::Connected { .. })
        })
    }

    /// Subscribes to supervisor connection state transitions.
    pub fn subscribe_connection_state(&self) -> Option<watch::Receiver<ConnectionState>> {
        self.connection_state.clone()
    }

    /// Runs the client: creates the user-facing channels once, then spawns
    /// the connection supervisor which owns connect/reconnect attempts.
    ///
    /// # Returns
    ///
    /// A `Result` indicating whether the initial connection was successful.
    async fn run(&mut self) -> LynnResult<()> {
        self.stop_tasks();
        self.tx_write = None;
        self.rx_read = None;
        self.connection_state = None;
        // A bad configuration (e.g. zero channel/heartbeat size or TLS cert files) fails
        // fast, before any channel allocation or connect attempt.
        let params = ConnectionParams::from_config(&self.lynn_client_config)?;
        let channel_size = self.lynn_client_config.client_single_channel_size;
        let (tx_read, rx_read) = mpsc::channel::<InputBufVO>(channel_size);
        let (tx_write, rx_write) = mpsc::channel::<HandlerResult>(channel_size);
        let (state_tx, state_rx) = watch::channel(ConnectionState::Reconnecting { generation: 0 });
        let (init_tx, init_rx) = tokio::sync::oneshot::channel();
        self.supervisor_join_handle = Some(tokio::spawn(connection_supervisor(
            params,
            tx_read,
            rx_write,
            state_tx,
            Some(init_tx),
        )));

        match init_rx.await {
            Ok(Ok(())) => {
                self.tx_write = Some(tx_write);
                self.rx_read = Some(rx_read);
                self.connection_state = Some(state_rx);
                Ok(())
            },
            Ok(Err(err)) => {
                self.stop_tasks();
                Err(err)
            },
            Err(_) => {
                self.stop_tasks();
                Err(LynnError::connection(
                    "connection supervisor exited before reporting",
                ))
            },
        }
    }

    /// Manually initializes tracing subscriber at INFO level.
    #[cfg(feature = "client")]
    pub fn log_server(&self) {
        let subscriber = fmt::Subscriber::builder()
            .with_max_level(Level::INFO)
            .finish();
        match tracing::subscriber::set_global_default(subscriber) {
            Ok(_) => info!("Client - [log server] start success!!!"),
            Err(e) => warn!("set_global_default failed - e: {:?}", e.to_string()),
        }
    }

    /// Receives the next frame from the server (survives temporary reconnects).
    pub async fn get_receive_data(&mut self) -> Option<InputBufVO> {
        match self.rx_read.as_mut() {
            Some(rx) => rx.recv().await,
            None => {
                error!("Client is not connected. Call start() first.");
                None
            },
        }
    }

    /// Returns a clone of the write channel sender without requiring `&mut self` or `.await`.
    pub fn sender(&self) -> Option<mpsc::Sender<HandlerResult>> {
        self.tx_write.clone()
    }

    /// Returns a clone of the write channel sender.
    ///
    /// Prefer [`LynnClient::sender`] when a synchronous `&self` borrow is more convenient.
    pub async fn get_sender(&mut self) -> Option<mpsc::Sender<HandlerResult>> {
        self.sender()
    }

    /// Queues a frame to be sent to the server.
    pub async fn send_data(
        &mut self,
        handler_result: HandlerResult,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match &self.tx_write {
            Some(sender) => sender.send(handler_result).await.map_err(|e| {
                error!("send to server failed - e: {e:?}");
                e.into()
            }),
            None => Err("tx_write is None , No linked server".into()),
        }
    }

    fn stop_tasks(&mut self) {
        if let Some(handle) = self.supervisor_join_handle.take() {
            handle.abort();
        }
    }
}

impl Drop for LynnClient<'_> {
    fn drop(&mut self) {
        self.stop_tasks();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closed_supervisor_does_not_report_connected() {
        let mut client = LynnClient::new_with_addr("127.0.0.1:9197").await;
        let (sender, receiver) = watch::channel(ConnectionState::Connected { generation: 1 });
        client.connection_state = Some(receiver);
        assert!(client.is_connected());
        sender.send_replace(ConnectionState::Reconnecting { generation: 1 });
        assert!(!client.is_connected());
        sender.send_replace(ConnectionState::Stopped { generation: 1 });
        assert!(!client.is_connected());
        sender.send_replace(ConnectionState::Connected { generation: 2 });
        assert!(client.is_connected());
        drop(sender);
        assert!(!client.is_connected());
    }

    #[tokio::test]
    async fn new_with_addr_resolves_the_address() {
        let client = LynnClient::new_with_addr("127.0.0.1:9197").await;
        assert_eq!(
            client.lynn_client_config.server_addr.to_string(),
            "127.0.0.1:9197"
        );
        assert!(!client.is_connected(), "unstarted client is not connected");
    }

    #[tokio::test]
    #[allow(deprecated)]
    async fn new_with_ipv4_still_resolves() {
        let client = LynnClient::new_with_ipv4("127.0.0.1:9196").await;
        assert_eq!(
            client.lynn_client_config.server_addr.to_string(),
            "127.0.0.1:9196"
        );
    }

    #[test]
    fn log_client_does_not_panic_on_repeated_init() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let client = rt.block_on(LynnClient::new_with_addr("127.0.0.1:9195"));
        client.log_server(); // first call may succeed...
        client.log_server(); // ...second call must hit the warn branch, not panic
    }
}
