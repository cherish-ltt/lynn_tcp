mod config;
#[cfg(feature = "server")]
pub(crate) mod listener;
pub(crate) mod stream;
#[cfg(feature = "spate-tls")]
pub(crate) mod tls_mux;

pub use config::SpateConfig;

/// Wire mode of a Spate session. Plaintext, single-stream TLS, and multi-stream
/// TLS peers never interoperate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Plain,
    #[cfg(feature = "spate-tls")]
    Tls,
    #[cfg(feature = "spate-tls")]
    TlsMux,
}

impl Mode {
    pub(crate) fn hello(self) -> &'static [u8] {
        match self {
            Self::Plain => b"\0lynn-spate/1",
            #[cfg(feature = "spate-tls")]
            Self::Tls => b"\0lynn-spate/2",
            #[cfg(feature = "spate-tls")]
            Self::TlsMux => b"\0lynn-spate/3",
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
