mod config;
#[cfg(feature = "server")]
pub(crate) mod listener;
#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod stream;
#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod tls;
#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod tls_mux;

pub use config::SpateConfig;

/// Wire mode of a Spate TLS session. Single-stream TLS (`/2`) and multi-stream
/// TLS (`/3`) peers never interoperate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Tls,
    TlsMux,
}

impl Mode {
    pub(crate) fn hello(self) -> &'static [u8] {
        match self {
            Self::Tls => b"\0lynn-spate/2",
            Self::TlsMux => b"\0lynn-spate/3",
        }
    }
}

#[cfg(any(feature = "client", feature = "server"))]
pub(crate) const TLS_READY: &[u8] = b"\0lynn-spate-tls/ready";

#[cfg(all(test, any(feature = "client", feature = "server")))]
mod tests;

#[cfg(all(test, any(feature = "client", feature = "server")))]
mod tls_tests;
