mod config;
#[cfg(feature = "server")]
pub(crate) mod listener;
#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod stream;
#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod tls;
#[cfg(all(feature = "spate-tls", any(feature = "client", feature = "server")))]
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

#[cfg(all(test, any(feature = "client", feature = "server")))]
const HELLO: &[u8] = b"\0lynn-spate/1";

#[cfg(all(feature = "spate-tls", any(feature = "client", feature = "server")))]
pub(crate) const TLS_READY: &[u8] = b"\0lynn-spate-tls/ready";

#[cfg(all(test, any(feature = "client", feature = "server")))]
mod tests;

#[cfg(all(
    test,
    feature = "spate-tls",
    any(feature = "client", feature = "server")
))]
mod tls_tests;
