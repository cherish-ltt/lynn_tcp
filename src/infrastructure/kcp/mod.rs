mod config;
#[cfg(any(feature = "client", feature = "server"))]
mod driver;
#[cfg(feature = "server")]
pub(crate) mod listener;
#[cfg(any(feature = "client", feature = "server"))]
pub(crate) mod stream;

pub use config::KcpConfig;

pub(crate) const KCP_HEADER_OVERHEAD: usize = 24;

#[cfg(any(feature = "client", feature = "server"))]
pub(crate) fn validate_datagram(
    mut data: &[u8],
    mtu: usize,
    max_fragments: Option<usize>,
) -> Option<(kcp_ovo::helper::KcpPacketHeader, &[u8], bool)> {
    if data.len() > mtu {
        return None;
    }
    let (first, rest) = kcp_ovo::helper::KcpPacketHeader::from_bytes(&mut data).ok()?;
    let first_len = first.len as usize;
    if rest.len() < first_len || max_fragments.is_some_and(|limit| usize::from(first.frg) >= limit)
    {
        return None;
    }
    let first_payload = &rest[..first_len];
    let mut tail = &rest[first_len..];
    let single_segment = tail.is_empty();
    while !tail.is_empty() {
        let (header, seg_rest) = kcp_ovo::helper::KcpPacketHeader::from_bytes(&mut tail).ok()?;
        let declared = header.len as usize;
        if header.conv != first.conv
            || seg_rest.len() < declared
            || max_fragments.is_some_and(|limit| usize::from(header.frg) >= limit)
        {
            return None;
        }
        tail = &seg_rest[declared..];
    }
    Some((first, first_payload, single_segment))
}

#[cfg(all(test, any(feature = "client", feature = "server")))]
const HELLO: &[u8] = b"\0lynn-kcp/1";

#[cfg(all(test, any(feature = "client", feature = "server")))]
mod tests;

#[cfg(any(feature = "client", feature = "server"))]
#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Plain,
    #[cfg(feature = "kcp-tls")]
    Tls,
}

#[cfg(any(feature = "client", feature = "server"))]
impl Mode {
    fn hello(self) -> &'static [u8] {
        match self {
            Self::Plain => b"\0lynn-kcp/1",
            #[cfg(feature = "kcp-tls")]
            Self::Tls => b"\0lynn-kcp/2",
        }
    }
}

#[cfg(all(test, feature = "kcp-tls", any(feature = "client", feature = "server")))]
mod tls_tests;

#[cfg(all(feature = "kcp-tls", any(feature = "client", feature = "server")))]
pub(crate) const TLS_READY: &[u8] = b"\0lynn-kcp-tls/ready";
