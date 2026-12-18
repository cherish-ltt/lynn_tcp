use std::net::SocketAddr;

use bytes::{Bytes, BytesMut};

use crate::Result;
use crate::const_config::{DEFAULT_MESSAGE_HEADER_MARK, DEFAULT_MESSAGE_TAIL_MARK};
use crate::domain::model::message_validation::validate_message_length;

/// A struct representing the result of a handler.
///
/// This struct contains a boolean indicating whether data should be sent, optional result data, and optional addresses.
#[cfg(any(feature = "server", feature = "client"))]
#[derive(Clone)]
pub struct HandlerResult {
    /// A boolean indicating whether data should be sent.
    is_send: bool,
    /// A boolean indicating whether the message is a heartbeat message.
    is_heart: bool,
    // Optional result data, containing a u64 number and a byte vector.
    result_data: Option<(u16, Bytes)>,
    // Optional vector of socket addresses.
    addrs: Option<Vec<SocketAddr>>,
    /// Optional message header mark, used to identify the start of a message.
    /// The default value is `DEFAULT_MESSAGE_HEADER_MARK`(9177).
    message_header_mark: Option<u16>,
    /// Optional message tail mark, used to identify the end of a message.
    /// The default value is `DEFAULT_MESSAGE_TAIL_MARK`(7719).
    message_tail_mark: Option<u16>,
}

/// A read-only business response before encoding or enqueueing.
#[cfg(feature = "server")]
pub struct ResponseView<'a> {
    method_id: u16,
    payload: &'a [u8],
    target_addrs: &'a [SocketAddr],
}

#[cfg(feature = "server")]
impl ResponseView<'_> {
    pub fn method_id(&self) -> u16 {
        self.method_id
    }

    pub fn payload(&self) -> &[u8] {
        self.payload
    }

    pub fn target_addrs(&self) -> &[SocketAddr] {
        self.target_addrs
    }
}

impl HandlerResult {
    /// Returns a borrowed targeted business response, or `None` when absent.
    #[cfg(feature = "server")]
    pub fn response_view(&self) -> Option<ResponseView<'_>> {
        let (method_id, payload) = self.result_data.as_ref()?;
        Some(ResponseView {
            method_id: *method_id,
            payload,
            target_addrs: self.addrs.as_deref()?,
        })
    }

    /// Creates a new HandlerResult instance with send flag set to true, containing result data and addresses.
    ///
    /// # Parameters
    ///
    /// * `result_data`: The result data as a tuple of a u64 number and a byte vector.
    /// * `addrs`: The vector of socket addresses.
    ///
    /// # Returns
    ///
    /// A new HandlerResult instance.
    ///
    /// # Errors
    ///
    /// Returns a protocol error if the payload plus 5 bytes of metadata/trailer exceeds 10 MiB.
    #[cfg(feature = "server")]
    pub fn new_with_send(
        method_id: u16,
        response_data: Bytes,
        target_addrs: Vec<SocketAddr>,
    ) -> Result<Self> {
        validate_message_length(response_data.len() as u64 + 5)?;
        Ok(Self {
            is_send: true,
            is_heart: false,
            result_data: Some((method_id, response_data)),
            addrs: Some(target_addrs),
            message_header_mark: None,
            message_tail_mark: None,
        })
    }

    /// Creates a client request, rejecting payloads larger than 10 MiB minus 5 bytes.
    ///
    /// # Errors
    ///
    /// Returns a protocol error before the message can be queued or encoded.
    #[cfg(feature = "client")]
    pub fn new_with_send_to_server(method_id: u16, response_data: Bytes) -> Result<Self> {
        validate_message_length(response_data.len() as u64 + 5)?;
        Ok(Self {
            is_send: true,
            is_heart: false,
            result_data: Some((method_id, response_data)),
            addrs: None,
            message_header_mark: None,
            message_tail_mark: None,
        })
    }

    #[cfg(feature = "client")]
    pub(crate) fn new_with_send_heart_to_server() -> Self {
        Self {
            is_send: true,
            is_heart: true,
            result_data: Some((0_u16, Bytes::new())),
            addrs: None,
            message_header_mark: None,
            message_tail_mark: None,
        }
    }

    /// Creates a new HandlerResult instance with send flag set to false, without result data and addresses.
    ///
    /// # Returns
    ///
    /// A new HandlerResult instance.
    #[cfg(any(feature = "server", feature = "client"))]
    pub fn new_without_send() -> Self {
        Self {
            is_send: false,
            is_heart: false,
            result_data: None,
            addrs: None,
            message_header_mark: None,
            message_tail_mark: None,
        }
    }

    /// Gets the value of the send flag.
    ///
    /// # Returns
    ///
    /// The value of the send flag.
    pub(crate) fn get_is_send(&self) -> bool {
        self.is_send
    }

    pub(crate) fn get_addrs(&self) -> Option<Vec<SocketAddr>> {
        self.addrs.clone()
    }

    pub(crate) fn addrs_slice(&self) -> Option<&[SocketAddr]> {
        self.addrs.as_deref()
    }

    pub(crate) fn is_with_mark(&self) -> bool {
        self.message_header_mark.is_some() && self.message_tail_mark.is_some()
    }

    pub(crate) fn set_marks(&mut self, message_header_mark: u16, message_tail_mark: u16) {
        self.message_header_mark = Some(message_header_mark);
        self.message_tail_mark = Some(message_tail_mark);
    }

    /// Encodes the response frame directly into `dst`, returning `true` if a payload existed.
    pub(crate) fn encode_into(&self, dst: &mut BytesMut) -> bool {
        let Some((method_id, bytes)) = &self.result_data else {
            return false;
        };
        let frame_len = bytes.len() + 15;
        dst.reserve(frame_len);

        let header_mark = self
            .message_header_mark
            .unwrap_or(DEFAULT_MESSAGE_HEADER_MARK);
        dst.extend_from_slice(&header_mark.to_le_bytes());

        let constructor_id: u8 = if self.is_heart { 2 } else { 1 };
        let method_id_bytes = method_id.to_le_bytes();
        let msg_len = (1 + method_id_bytes.len() + bytes.len() + 2) as u64;
        dst.extend_from_slice(&msg_len.to_le_bytes());
        dst.extend_from_slice(&[constructor_id]);
        dst.extend_from_slice(&method_id_bytes);
        dst.extend_from_slice(bytes);

        let tail_mark = self.message_tail_mark.unwrap_or(DEFAULT_MESSAGE_TAIL_MARK);
        dst.extend_from_slice(&tail_mark.to_le_bytes());
        true
    }

    /// Gets the encoded response frame as an immutable, O(1)-clonable `Bytes`.
    pub(crate) fn get_response_bytes(&self) -> Option<Bytes> {
        let (_, bytes) = self.result_data.as_ref()?;
        let mut bytes_mut = BytesMut::with_capacity(bytes.len() + 15);
        self.encode_into(&mut bytes_mut);
        Some(bytes_mut.freeze())
    }

    /// Gets the response data, converting the u64 number to a big-endian byte slice and inserting it at the beginning of the byte vector.
    ///
    /// # Returns
    ///
    /// The response data as an optional byte vector.
    pub(crate) fn get_response_data(&self) -> Option<BytesMut> {
        let (_, bytes) = self.result_data.as_ref()?;
        let mut bytes_mut = BytesMut::with_capacity(bytes.len() + 15);
        self.encode_into(&mut bytes_mut);
        Some(bytes_mut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn le(v: u16) -> Vec<u8> {
        v.to_le_bytes().to_vec()
    }

    #[test]
    fn constructors_enforce_the_receive_limit_before_encoding() {
        use crate::domain::model::message_validation::MAX_MESSAGE_SIZE;
        use crate::infrastructure::protocol::big_buf_reader::BigBufReader;

        for len in [0, MAX_MESSAGE_SIZE - 5, MAX_MESSAGE_SIZE - 4] {
            let payload = Bytes::from(vec![0; len]);
            let results = [
                #[cfg(feature = "client")]
                HandlerResult::new_with_send_to_server(1, payload.clone()),
                #[cfg(feature = "server")]
                HandlerResult::new_with_send(1, payload.clone(), vec![]),
            ];
            for result in results {
                if len > MAX_MESSAGE_SIZE - 5 {
                    assert!(matches!(result, Err(crate::LynnError::Protocol(_))));
                    continue;
                }
                let frame = result.unwrap().get_response_data().unwrap();
                let mut reader = BigBufReader::new(9177, 7719);
                reader.extend_from_slice(&frame).unwrap();
                assert_eq!(reader.next_frame().unwrap().unwrap().len(), len + 3);
            }
        }
    }

    #[test]
    fn without_send_has_no_payload() {
        let r = HandlerResult::new_without_send();
        assert!(!r.get_is_send());
        assert!(r.get_response_data().is_none());
        assert!(r.get_addrs().is_none());
        assert!(!r.is_with_mark());
    }

    #[cfg(feature = "server")]
    #[test]
    fn frame_layout_uses_explicit_marks() {
        let mut r = HandlerResult::new_with_send(
            7,
            Bytes::from_static(b"abc"),
            vec!["127.0.0.1:9177".parse().unwrap()],
        )
        .expect("payload fits the protocol limit");
        assert!(r.get_is_send());
        assert_eq!(r.get_addrs(), Some(vec!["127.0.0.1:9177".parse().unwrap()]));
        assert!(!r.is_with_mark());

        r.set_marks(0x1111, 0x2222);
        assert!(r.is_with_mark());
        let view = r.response_view().unwrap();
        assert_eq!(view.method_id(), 7);
        assert_eq!(view.payload(), b"abc");
        assert_eq!(view.target_addrs(), &["127.0.0.1:9177".parse().unwrap()]);

        let frame = r.get_response_data().unwrap();
        assert_eq!(frame[0..2].to_vec(), le(0x1111));
        let msg_len = u64::from_le_bytes(frame[2..10].try_into().unwrap());
        assert_eq!(msg_len, 1 + 2 + 3 + 2);
        assert_eq!(frame[10], 1); // constructor id: normal message
        assert_eq!(frame[11..13].to_vec(), le(7));
        assert_eq!(&frame[13..16], b"abc");
        assert_eq!(frame[16..18].to_vec(), le(0x2222));
    }

    #[cfg(feature = "server")]
    #[test]
    fn frame_falls_back_to_default_marks() {
        let r = HandlerResult::new_with_send(1, Bytes::from_static(b""), vec![])
            .expect("payload fits the protocol limit");
        let frame = r.get_response_data().unwrap();
        assert_eq!(
            frame[0..2].to_vec(),
            le(DEFAULT_MESSAGE_HEADER_MARK),
            "unset marks must fall back to the protocol defaults"
        );
        assert_eq!(
            frame[frame.len() - 2..].to_vec(),
            le(DEFAULT_MESSAGE_TAIL_MARK)
        );
    }

    #[cfg(feature = "server")]
    #[test]
    fn empty_payload_yields_none() {
        // A result without payload data must not produce a frame.
        let r = HandlerResult::new_without_send();
        assert!(r.get_response_data().is_none());
    }

    #[cfg(feature = "client")]
    #[test]
    fn send_to_server_has_no_target_addrs() {
        let r = HandlerResult::new_with_send_to_server(3, Bytes::from_static(b"xy"))
            .expect("payload fits the protocol limit");
        assert!(r.get_is_send());
        assert!(r.get_addrs().is_none());
        let frame = r.get_response_data().unwrap();
        assert_eq!(frame[11..13].to_vec(), le(3));
    }

    #[cfg(feature = "client")]
    #[test]
    fn heart_frame_uses_constructor_id_2() {
        let mut r = HandlerResult::new_with_send_heart_to_server();
        r.set_marks(0xAAAA, 0xBBBB);
        let frame = r.get_response_data().unwrap();
        assert_eq!(frame[10], 2, "heartbeat frames use constructor id 2");
        assert_eq!(frame[11..13].to_vec(), le(0));
        assert!(frame[13..frame.len() - 2].is_empty());
    }
}
