use std::net::SocketAddr;

use bytes::{Bytes, BytesMut};

use crate::domain::model::message_validation::MAX_MESSAGE_SIZE;

/// Zero-copy input buffer value object carrying decoded payload bytes and optional peer address.
#[derive(Clone)]
#[cfg(any(feature = "server", feature = "client"))]
pub struct InputBufVO {
    data: Bytes,
    index: usize,
    input_addr: Option<SocketAddr>,
}

/// Reader interface for `InputBufVO` fields.
#[cfg(any(feature = "server", feature = "client"))]
pub trait InputBufVOTrait {
    fn get_constructor_id(&mut self) -> Option<u8>;
    fn get_method_id(&mut self) -> Option<u16>;
    fn next_u64(&mut self) -> Option<u64>;
    fn next_u8(&mut self) -> Option<u8>;
    fn next_str_with_len(&mut self, len: u64) -> Option<String>;
    fn get_all_bytes(&self) -> BytesMut;
    fn get_remaining_data_len(&self) -> usize;
}

impl InputBufVO {
    #[cfg(feature = "server")]
    pub(crate) fn payload(&self) -> &[u8] {
        self.payload_slice()
    }

    /// Returns the frame payload (bytes after the 3-byte metadata prefix) as a zero-copy `Bytes`.
    pub fn payload_bytes(&self) -> Bytes {
        if self.data.len() > 3 {
            self.data.slice(3..)
        } else {
            Bytes::new()
        }
    }

    /// Returns the frame payload (bytes after the 3-byte metadata prefix) as a borrowed slice.
    pub fn payload_slice(&self) -> &[u8] {
        if self.data.len() > 3 {
            &self.data[3..]
        } else {
            &[]
        }
    }

    /// Builds a single-target response addressed to this request's peer without allocating a `Vec`.
    ///
    /// Returns `Ok(HandlerResult::new_without_send())` when no peer address is attached.
    #[cfg(feature = "server")]
    pub fn reply(
        &self,
        method_id: u16,
        payload: Bytes,
    ) -> crate::Result<super::handler_result::HandlerResult> {
        match self.input_addr {
            Some(addr) => {
                super::handler_result::HandlerResult::new_with_send_to_one(method_id, payload, addr)
            },
            None => Ok(super::handler_result::HandlerResult::new_without_send()),
        }
    }

    pub(crate) fn new(buf: Bytes, input_addr: SocketAddr) -> Self {
        Self {
            data: buf,
            index: 3,
            input_addr: Some(input_addr),
        }
    }

    pub(crate) fn new_none() -> Self {
        Self {
            data: Bytes::new(),
            index: 3,
            input_addr: None,
        }
    }

    pub(crate) fn new_without_socket_addr(buf: Bytes) -> Self {
        Self {
            data: buf,
            index: 3,
            input_addr: None,
        }
    }

    /// Returns the source socket address when present.
    pub fn get_input_addr(&self) -> Option<SocketAddr> {
        self.input_addr
    }
}

impl InputBufVOTrait for InputBufVO {
    fn get_constructor_id(&mut self) -> Option<u8> {
        self.data.first().copied()
    }

    fn get_method_id(&mut self) -> Option<u16> {
        self.data
            .get(1..3)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn next_u64(&mut self) -> Option<u64> {
        let end = self.index.checked_add(8)?;
        let bytes = self.data.get(self.index..end)?;
        self.index = end;
        Some(u64::from_le_bytes(bytes.try_into().ok()?))
    }

    fn next_u8(&mut self) -> Option<u8> {
        let v = *self.data.get(self.index)?;
        self.index += 1;
        Some(v)
    }

    fn next_str_with_len(&mut self, len: u64) -> Option<String> {
        let len = usize::try_from(len).ok()?;
        if len > MAX_MESSAGE_SIZE {
            tracing::warn!("Invalid string length in next_str_with_len: {len}");
            return None;
        }
        let end = self.index.checked_add(len)?;
        let bytes = self.data.get(self.index..end)?;
        self.index = end;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    fn get_all_bytes(&self) -> BytesMut {
        if self.data.len() > 3 {
            BytesMut::from(&self.data[3..])
        } else {
            BytesMut::new()
        }
    }

    fn get_remaining_data_len(&self) -> usize {
        self.data.len().saturating_sub(self.index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::model::input_buf_vo::InputBufVOTrait;

    fn sample_body() -> Bytes {
        // constructor_id=1, method_id=42, payload "hey"
        let mut b = BytesMut::new();
        b.extend_from_slice(&[1u8]);
        b.extend_from_slice(&42u16.to_le_bytes());
        b.extend_from_slice(b"hey");
        b.freeze()
    }

    #[test]
    fn parses_fields_sequentially() {
        let addr: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        let mut vo = InputBufVO::new(sample_body(), addr);
        assert_eq!(vo.get_input_addr(), Some(addr));
        assert_eq!(vo.get_constructor_id(), Some(1));
        assert_eq!(vo.get_method_id(), Some(42));
        assert_eq!(vo.next_str_with_len(3).as_deref(), Some("hey"));
        assert_eq!(vo.get_remaining_data_len(), 0);
    }

    #[test]
    fn reads_numbers_from_payload() {
        let mut body = BytesMut::new();
        body.extend_from_slice(&[1u8]);
        body.extend_from_slice(&1u16.to_le_bytes());
        body.extend_from_slice(&7u64.to_le_bytes());
        body.extend_from_slice(&[9u8]);

        let mut vo = InputBufVO::new(body.freeze(), "127.0.0.1:1".parse().unwrap());
        assert_eq!(vo.next_u64(), Some(7));
        assert_eq!(vo.next_u8(), Some(9));
        // Buffer exhausted: further reads return None instead of panicking.
        assert_eq!(vo.next_u64(), None);
        assert_eq!(vo.next_u8(), None);
    }

    #[test]
    fn short_buffers_return_none() {
        let mut vo = InputBufVO::new_without_socket_addr(Bytes::from_static(&[1u8, 2]));
        assert_eq!(vo.get_constructor_id(), Some(1));
        assert_eq!(vo.get_method_id(), None, "method id needs 3 bytes");
        assert_eq!(vo.next_u64(), None);
        assert_eq!(vo.next_str_with_len(1), None);
    }

    #[test]
    fn oversized_string_len_is_rejected() {
        let mut vo = InputBufVO::new(sample_body(), "127.0.0.1:1".parse().unwrap());
        assert_eq!(vo.next_str_with_len(u64::MAX), None);
    }

    #[test]
    fn short_string_fields_advance_only_their_own_bytes() {
        for len in 0..=3 {
            let mut vo = InputBufVO::new_without_socket_addr(sample_body());
            assert_eq!(
                vo.next_str_with_len(len).as_deref(),
                Some(&"hey"[..len as usize])
            );
            assert_eq!(vo.get_remaining_data_len(), 3 - len as usize);
        }
        let mut vo = InputBufVO::new_without_socket_addr(sample_body());
        assert_eq!(vo.next_str_with_len(0).as_deref(), Some(""));
        assert_eq!(vo.next_str_with_len(1).as_deref(), Some("h"));
        assert_eq!(vo.next_str_with_len(1).as_deref(), Some("e"));
        assert_eq!(vo.next_u8(), Some(b'y'));
        assert_eq!(vo.next_str_with_len(0).as_deref(), Some(""));
    }

    #[test]
    fn rejected_string_lengths_preserve_the_cursor() {
        let mut vo = InputBufVO::new_without_socket_addr(sample_body());
        for len in [
            4,
            crate::domain::model::message_validation::MAX_MESSAGE_SIZE as u64 + 1,
            u64::MAX,
        ] {
            assert_eq!(vo.next_str_with_len(len), None);
            assert_eq!(vo.get_remaining_data_len(), 3);
        }
        assert_eq!(vo.next_str_with_len(3).as_deref(), Some("hey"));
    }

    #[test]
    fn get_all_bytes_strips_the_frame_prefix() {
        let vo = InputBufVO::new(sample_body(), "127.0.0.1:1".parse().unwrap());
        assert_eq!(&vo.get_all_bytes()[..], b"hey");
        // Non-destructive: repeated reads return the same payload.
        assert_eq!(&vo.get_all_bytes()[..], b"hey");
    }

    #[test]
    fn empty_vo_behaves_gracefully() {
        let mut vo = InputBufVO::new_none();
        assert_eq!(vo.get_input_addr(), None);
        assert_eq!(vo.get_constructor_id(), None);
        assert_eq!(vo.get_method_id(), None);
        assert!(vo.get_all_bytes().is_empty());
        assert_eq!(vo.get_remaining_data_len(), 0);
    }

    #[test]
    fn without_socket_addr_has_no_addr() {
        let vo = InputBufVO::new_without_socket_addr(sample_body());
        assert_eq!(vo.get_input_addr(), None);
        assert_eq!(vo.get_remaining_data_len(), 3);
    }

    #[test]
    fn payload_bytes_and_slice_are_zero_copy() {
        let raw = sample_body();
        let expected_ptr = raw[3..].as_ptr();
        let vo = InputBufVO::new(raw, "127.0.0.1:1".parse().unwrap());

        assert_eq!(vo.payload_slice(), b"hey");
        assert_eq!(vo.payload_slice().as_ptr(), expected_ptr);

        let zero_copy = vo.payload_bytes();
        assert_eq!(zero_copy.as_ref(), b"hey");
        assert_eq!(
            zero_copy.as_ptr(),
            expected_ptr,
            "payload_bytes must share the underlying Bytes allocation without copying"
        );

        let empty = InputBufVO::new_none();
        assert!(empty.payload_slice().is_empty());
        assert!(empty.payload_bytes().is_empty());

        let short = InputBufVO::new_without_socket_addr(Bytes::from_static(&[1, 2, 3]));
        assert!(short.payload_slice().is_empty());
        assert!(short.payload_bytes().is_empty());
    }

    #[cfg(feature = "server")]
    #[test]
    fn reply_targets_peer_or_returns_without_send_when_addr_missing() {
        let addr: SocketAddr = "127.0.0.1:4321".parse().unwrap();
        let vo = InputBufVO::new(sample_body(), addr);
        let reply = vo.reply(42, vo.payload_bytes()).unwrap();
        assert!(reply.get_is_send());
        let view = reply.response_view().unwrap();
        assert_eq!(view.method_id(), 42);
        assert_eq!(view.payload(), b"hey");
        assert_eq!(view.target_addrs(), &[addr]);

        let no_addr = InputBufVO::new_without_socket_addr(sample_body());
        let noop = no_addr.reply(42, no_addr.payload_bytes()).unwrap();
        assert!(!noop.get_is_send());
        assert!(noop.response_view().is_none());

        let oversized = Bytes::from(vec![0u8; MAX_MESSAGE_SIZE - 4]);
        assert!(matches!(
            vo.reply(42, oversized),
            Err(crate::LynnError::Protocol(_))
        ));
    }
}
