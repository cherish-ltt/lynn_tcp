use std::{net::SocketAddr, sync::LazyLock};

pub(crate) const DEFAULT_ADDR: LazyLock<SocketAddr> =
    LazyLock::new(|| DEFAULT_IPV4.parse::<SocketAddr>().unwrap());
/// The default server address.
pub(crate) const DEFAULT_IPV4: &str = "0.0.0.0:9177";
/// The maximum number of connections allowed by the server.
pub(crate) const DEFAULT_MAX_CONNECTIONS: usize = 1000;
/// The maximum number of threads allowed by the server.
pub(crate) const DEFAULT_MAX_REACTOR_TASKPOOL_SIZE: usize = 512;
/// The default maximum receive data size for a single client in bytes.
pub(crate) const DEFAULT_MAX_RECEIVE_BYTES_SIZE: usize = 16384;
/// The default system channel size, used to store the maximum number of messages that can be buffered in the system channel.
pub(crate) const DEFAULT_SYSTEM_CHANNEL_SIZE: usize = 64;
/// Default backpressure timeout in seconds; zero disables the timeout.
pub(crate) const DEFAULT_BACKPRESSURE_TIMEOUT_SECS: u64 = 30;
/// Default per-connection response byte baseline.
pub(crate) const DEFAULT_SINGLE_RESPONSE_BASE_BYTES: usize = 1024 * 1024;
/// Default per-connection response byte hard limit when borrowing global capacity.
pub(crate) const DEFAULT_SINGLE_RESPONSE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Default global response byte budget per server instance.
pub(crate) const DEFAULT_GLOBAL_RESPONSE_BYTES: usize = 256 * 1024 * 1024;
/// The default maximum processing permit size for a single client.
/// Assuming the single processing delay is controlled within 100ms, the server allows processing at least 14 requests from a single client within 100ms.
pub(crate) const DEFAULT_PROCESS_PERMIT_SIZE: usize = 14;
/// The interval for heartbeat detection in seconds.
pub(crate) const DEFAULT_CHECK_HEART_INTERVAL: u64 = 5;
/// The timeout time for heartbeat detection in seconds.
pub(crate) const DEFAULT_CHECK_HEART_TIMEOUT_TIME: u64 = 30;
/// The default message header mark, used to identify the start of a message.
pub(crate) const DEFAULT_MESSAGE_HEADER_MARK: u16 = 9177;
/// The default message tail mark, used to identify the end of a message.
pub(crate) const DEFAULT_MESSAGE_TAIL_MARK: u16 = 7719;
/// The default maximum number of connections allowed per IP address.
pub(crate) const DEFAULT_MAX_CONNECTIONS_PER_IP: usize = 10;
/// The default connection rate limit (connections per second). 0 means no limit.
pub(crate) const DEFAULT_CONNECTION_RATE_LIMIT: u64 = 100;
/// The default TCP_NODELAY setting.
pub(crate) const DEFAULT_TCP_NODELAY: bool = true;
/// The default TCP keep-alive enabled setting.
pub(crate) const DEFAULT_TCP_KEEPALIVE_ENABLED: bool = false;
/// The default TCP keep-alive time in seconds.
pub(crate) const DEFAULT_TCP_KEEPALIVE_TIME_SECS: u64 = 60;
/// The default read timeout in seconds. 0 means no timeout.
pub(crate) const DEFAULT_READ_TIMEOUT_SECS: u64 = 0;
/// The default write timeout in seconds. 0 means no timeout.
pub(crate) const DEFAULT_WRITE_TIMEOUT_SECS: u64 = 0;
/// The default receive buffer size in bytes (0 lets the OS kernel autotune SO_RCVBUF).
pub(crate) const DEFAULT_RECV_BUFFER_SIZE: usize = 0;
/// The default send buffer size in bytes (0 lets the OS kernel autotune SO_SNDBUF).
pub(crate) const DEFAULT_SEND_BUFFER_SIZE: usize = 0;
/// The default maximum number of connection attempts per connection session
/// (initial connect and each automatic reconnect), used by the client.
pub(crate) const DEFAULT_RECONNECT_MAX_ATTEMPTS: usize = 3;
/// The default delay in seconds between two client connection attempts.
pub(crate) const DEFAULT_RECONNECT_INTERVAL_SECS: u64 = 1;
/// The default connect (and TLS handshake) timeout for the client in seconds.
pub(crate) const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 3;
