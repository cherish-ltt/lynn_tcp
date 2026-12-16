mod config;
#[cfg(feature = "server")]
pub(crate) mod listener;
pub(crate) mod stream;

pub use config::SpateConfig;

const HELLO: &[u8] = b"\0lynn-spate/1";
const STREAM_ID: u64 = 1;
#[cfg(feature = "server")]
const SPATE_HANDSHAKE_TIMEOUT_SECS: u64 = 10;

#[cfg(test)]
mod tests;
