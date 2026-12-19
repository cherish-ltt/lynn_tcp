mod config;
#[cfg(feature = "server")]
pub(crate) mod listener;
pub(crate) mod stream;

pub use config::SpateConfig;

const STREAM_ID: u64 = 1;
#[cfg(feature = "server")]
const SPATE_HANDSHAKE_TIMEOUT_SECS: u64 = 10;

/// Wire mode of a Spate session. Plaintext and TLS peers never interoperate.
#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Plain,
    #[cfg(feature = "spate-tls")]
    Tls,
}

impl Mode {
    fn hello(self) -> &'static [u8] {
        match self {
            Self::Plain => b"\0lynn-spate/1",
            #[cfg(feature = "spate-tls")]
            Self::Tls => b"\0lynn-spate/2",
        }
    }
}

#[cfg(test)]
const HELLO: &[u8] = b"\0lynn-spate/1";

#[cfg(feature = "spate-tls")]
pub(crate) const TLS_READY: &[u8] = b"\0lynn-spate-tls/ready";

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "spate-tls"))]
mod tls_tests;
