#[cfg(any(feature = "server", feature = "client"))]
use std::{future::Future, pin::Pin, task::Poll};

#[cfg(any(feature = "server", feature = "client"))]
use bytes::BufMut;
use bytes::{Buf, Bytes, BytesMut};
#[cfg(any(feature = "server", feature = "client"))]
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};

use crate::const_config::DEFAULT_MAX_RECEIVE_BYTES_SIZE;
use crate::domain::model::message_validation::{MAX_MESSAGE_SIZE, validate_message_length};
use crate::{LynnError, Result};

const INITIAL_READ_WINDOW: usize = 4096;
#[cfg(any(feature = "server", feature = "client"))]
const STACK_PROBE_SIZE: usize = 2048;
const INSTANT_SHRINK_MIN_CAPACITY: usize = 64 * 1024;

/// A bounded receive buffer shared by the client and server.
pub(crate) struct BigBufReader {
    data: BytesMut,
    /// When `true`, `data` holds an already-validated exact single frame payload
    /// extracted directly from the stack probe (no header/trailer bytes stored).
    /// This avoids an extra `Option<Bytes>` field (~32 B) in every resident
    /// `read_connection` / `read_pump` Future while still skipping the 4 KiB
    /// `BytesMut` staging allocation on ping-pong turns.
    inline_payload: bool,
    message_header_mark: u16,
    message_tail_mark: u16,
    read_chunk_size: usize,
    read_window: usize,
    max_buffer_size: usize,
    failed: bool,
}

impl BigBufReader {
    pub(crate) fn new(message_header_mark: u16, message_tail_mark: u16) -> Self {
        Self::with_max_receive_bytes_size(
            message_header_mark,
            message_tail_mark,
            DEFAULT_MAX_RECEIVE_BYTES_SIZE,
        )
    }

    pub(crate) fn with_max_receive_bytes_size(
        message_header_mark: u16,
        message_tail_mark: u16,
        read_chunk_size: usize,
    ) -> Self {
        // One maximum frame plus the next socket read, which may also contain another frame.
        let max_buffer_size = MAX_MESSAGE_SIZE
            .saturating_add(10)
            .saturating_add(read_chunk_size);
        Self {
            data: BytesMut::new(),
            inline_payload: false,
            message_header_mark,
            message_tail_mark,
            read_chunk_size,
            read_window: read_chunk_size.min(INITIAL_READ_WINDOW),
            max_buffer_size,
            failed: false,
        }
    }

    fn reject(&mut self, error: LynnError) -> LynnError {
        self.failed = true;
        self.data = BytesMut::new();
        self.inline_payload = false;
        self.read_window = self.read_chunk_size.min(INITIAL_READ_WINDOW);
        error
    }

    /// Validates whether `slice` contains exactly one complete frame and returns
    /// its payload byte range `[10..frame_len - 2]` on success.
    ///
    /// Any partial frame, coalesced multi-frame chunk, or invalid frame returns `None`
    /// so the caller falls through to the standard `self.data` buffer + `next_frame()`.
    #[cfg(any(feature = "server", feature = "client"))]
    #[inline]
    fn exact_single_frame_payload_range(&self, slice: &[u8]) -> Option<std::ops::Range<usize>> {
        if slice.len() < 15 {
            return None;
        }
        if u16::from_le_bytes([slice[0], slice[1]]) != self.message_header_mark {
            return None;
        }
        let length = u64::from_le_bytes(slice[2..10].try_into().unwrap());
        let length = validate_message_length(length).ok()?;
        if length < 5 {
            return None;
        }
        let frame_len = 10 + length;
        if frame_len != slice.len() {
            return None;
        }
        if u16::from_le_bytes([slice[frame_len - 2], slice[frame_len - 1]])
            != self.message_tail_mark
        {
            return None;
        }
        Some(10..frame_len - 2)
    }

    /// Reads socket bytes directly into the internal buffer (up to `max_buffer_size`).
    #[cfg(any(feature = "server", feature = "client"))]
    pub(crate) async fn read_from<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> std::io::Result<usize> {
        self.read_from_with_on_idle(reader, || {}).await
    }

    /// Reads socket bytes directly into the internal buffer, invoking `on_idle` when the
    /// connection transitions to `Poll::Pending` with no buffered frame data.
    #[cfg(any(feature = "server", feature = "client"))]
    pub(crate) fn read_from_with_on_idle<'a, R: AsyncRead + Unpin, F: FnMut() + 'a>(
        &'a mut self,
        reader: &'a mut R,
        mut on_idle: F,
    ) -> impl Future<Output = std::io::Result<usize>> + 'a {
        std::future::poll_fn(move |cx| {
            if self.failed {
                return Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "receive parser is closed",
                )));
            }
            let remaining = self.max_buffer_size.saturating_sub(self.data.len());
            if remaining == 0 {
                let _ = self.reject(LynnError::protocol("receive buffer limit exceeded"));
                return Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "receive buffer limit exceeded",
                )));
            }
            let read_cap = remaining.min(self.read_chunk_size);
            if read_cap == 0 {
                return Poll::Ready(Ok(0));
            }

            let target_window = read_cap.min(self.read_window);
            // Keep idle / freshly shrunk / low-tail empty connections at 0 heap bytes by
            // probing with a stack buffer local to this synchronous poll closure (never held
            // across `.await`, and never passing a 0-length `ReadBuf`).
            if self.data.is_empty() && self.data.capacity() < STACK_PROBE_SIZE.min(target_window) {
                let mut stack = [0u8; STACK_PROBE_SIZE];
                let stack_cap = read_cap.min(stack.len());
                let mut read_buf = ReadBuf::new(&mut stack[..stack_cap]);
                return match Pin::new(&mut *reader).poll_read(cx, &mut read_buf) {
                    Poll::Pending => {
                        if self.data.capacity() > 0 {
                            self.data = BytesMut::new();
                            self.read_window = self.read_chunk_size.min(INITIAL_READ_WINDOW);
                        }
                        on_idle();
                        Poll::Pending
                    },
                    Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
                    Poll::Ready(Ok(())) => {
                        let n = read_buf.filled().len();
                        if n == 0 {
                            return Poll::Ready(Ok(0));
                        }
                        if n == stack_cap && stack_cap < read_cap {
                            self.read_window = self.read_chunk_size;
                        }
                        if let Some(range) = self.exact_single_frame_payload_range(&stack[..n]) {
                            let mut payload = BytesMut::with_capacity(range.len());
                            payload.extend_from_slice(&stack[range]);
                            self.data = payload;
                            self.inline_payload = true;
                            return Poll::Ready(Ok(n));
                        }
                        let alloc_cap = self.read_window.min(read_cap).max(n);
                        let mut buf = BytesMut::with_capacity(alloc_cap);
                        buf.extend_from_slice(&stack[..n]);
                        self.data = buf;
                        Poll::Ready(Ok(n))
                    },
                };
            }
            if !self.data.is_empty()
                && self.data.capacity() - self.data.len() < STACK_PROBE_SIZE.min(target_window)
            {
                self.data.reserve(target_window);
            }

            let mut limited = (&mut self.data).limit(read_cap);
            let mut fut = std::pin::pin!(reader.read_buf(&mut limited));
            match fut.as_mut().poll(cx) {
                Poll::Pending => {
                    if self.data.is_empty() {
                        if self.data.capacity() > 0 {
                            self.data = BytesMut::new();
                            self.read_window = self.read_chunk_size.min(INITIAL_READ_WINDOW);
                        }
                        on_idle();
                    }
                    Poll::Pending
                },
                Poll::Ready(Ok(n)) => {
                    if n >= target_window && self.read_window < self.read_chunk_size {
                        self.read_window = self.read_chunk_size;
                    }
                    Poll::Ready(Ok(n))
                },
                Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn extend_from_slice(&mut self, buf: &[u8]) -> Result<()> {
        if self.failed {
            return Err(LynnError::protocol("receive parser is closed"));
        }
        if buf.len() > self.max_buffer_size - self.data.len() {
            return Err(self.reject(LynnError::protocol("receive buffer limit exceeded")));
        }
        self.data.extend_from_slice(buf);
        Ok(())
    }

    /// Returns a zero-copy payload `Bytes`, an incomplete frame, or a terminal protocol error.
    pub(crate) fn next_frame(&mut self) -> Result<Option<Bytes>> {
        if self.failed {
            return Err(LynnError::protocol("receive parser is closed"));
        }
        if self.inline_payload {
            self.inline_payload = false;
            return Ok(Some(std::mem::take(&mut self.data).freeze()));
        }
        if self.data.len() < 2 {
            if !self.data.is_empty() {
                self.read_window = self.read_chunk_size;
            }
            return Ok(None);
        }
        if u16::from_le_bytes([self.data[0], self.data[1]]) != self.message_header_mark {
            return Err(self.reject(LynnError::protocol("invalid frame header")));
        }
        if self.data.len() < 10 {
            self.read_window = self.read_chunk_size;
            return Ok(None);
        }
        let length = u64::from_le_bytes(self.data[2..10].try_into().unwrap());
        let length = validate_message_length(length).map_err(|error| self.reject(error))?;
        if length < 5 {
            return Err(self.reject(LynnError::protocol(
                "frame must include metadata and trailer",
            )));
        }
        let frame_len = 10 + length;
        if self.data.len() < frame_len {
            self.read_window = self.read_chunk_size;
            return Ok(None);
        }
        if u16::from_le_bytes([self.data[frame_len - 2], self.data[frame_len - 1]])
            != self.message_tail_mark
        {
            return Err(self.reject(LynnError::protocol("invalid frame trailer")));
        }
        let payload_len = frame_len - 12;
        let instant_shrink_limit = self
            .read_chunk_size
            .saturating_mul(2)
            .max(INSTANT_SHRINK_MIN_CAPACITY);
        let payload = if self.data.capacity() > INSTANT_SHRINK_MIN_CAPACITY && payload_len < 4096 {
            let small = Bytes::copy_from_slice(&self.data[10..frame_len - 2]);
            self.data.advance(frame_len);
            small
        } else {
            self.data.advance(10);
            let payload = self.data.split_to(payload_len).freeze();
            self.data.advance(2);
            payload
        };
        if self.data.is_empty()
            && (self.data.capacity() == 0
                || self.data.capacity() > instant_shrink_limit
                || frame_len > instant_shrink_limit)
        {
            self.data = BytesMut::new();
            self.read_window = self.read_chunk_size.min(INITIAL_READ_WINDOW);
        }
        Ok(Some(payload))
    }

    /// Returns `true` when there are additional buffered bytes ready to parse
    /// after the current frame, indicating a coalesced / pipelined batch.
    #[cfg(feature = "server")]
    #[inline(always)]
    pub(crate) fn has_buffered_data(&self) -> bool {
        !self.data.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: u16 = 0x1122;
    const TAIL: u16 = 0x3344;
    const MAX_BUFFER_SIZE: usize = MAX_MESSAGE_SIZE + 10 + DEFAULT_MAX_RECEIVE_BYTES_SIZE;

    fn frame(constructor: u8, method: u16, body: &[u8]) -> BytesMut {
        let mut frame = BytesMut::new();
        frame.extend_from_slice(&HEADER.to_le_bytes());
        frame.extend_from_slice(&((body.len() + 5) as u64).to_le_bytes());
        frame.extend_from_slice(&[constructor]);
        frame.extend_from_slice(&method.to_le_bytes());
        frame.extend_from_slice(body);
        frame.extend_from_slice(&TAIL.to_le_bytes());
        frame
    }

    #[test]
    fn parses_single_and_coalesced_frames_at_every_split() {
        let first = frame(1, 9, b"hello");
        let second = frame(2, 0, b"");
        let input = [first.as_ref(), second.as_ref()].concat();
        for split in 0..=input.len() {
            let mut reader = BigBufReader::new(HEADER, TAIL);
            let mut received = Vec::new();
            for chunk in [&input[..split], &input[split..]] {
                reader.extend_from_slice(chunk).unwrap();
                while let Some(payload) = reader.next_frame().unwrap() {
                    received.push(payload);
                }
            }
            assert_eq!(
                received,
                [
                    Bytes::from_static(b"\x01\x09\x00hello"),
                    Bytes::from_static(b"\x02\x00\x00")
                ]
            );
            assert!(reader.data.is_empty());
        }
    }

    #[test]
    fn parses_byte_by_byte() {
        let input = frame(1, 5, b"payload");
        let mut reader = BigBufReader::new(HEADER, TAIL);
        for (index, byte) in input.iter().enumerate() {
            reader.extend_from_slice(&[*byte]).unwrap();
            let payload = reader.next_frame().unwrap();
            if index + 1 == input.len() {
                assert_eq!(payload.unwrap().as_ref(), b"\x01\x05\x00payload");
            } else {
                assert!(payload.is_none());
            }
        }
    }

    #[test]
    fn invalid_tail_does_not_retain_unbounded_input() {
        let mut invalid = frame(1, 1, b"");
        let end = invalid.len();
        invalid[end - 2..].fill(0);
        for split in 0..invalid.len() {
            let mut reader = BigBufReader::new(HEADER, TAIL);
            reader.extend_from_slice(&invalid[..split]).unwrap();
            assert!(reader.next_frame().unwrap().is_none());
            reader.extend_from_slice(&invalid[split..]).unwrap();
            assert!(reader.next_frame().is_err());
            for _ in 0..10241 {
                assert!(reader.extend_from_slice(&[0; 1024]).is_err());
            }
            assert_eq!(reader.data.len(), 0);
            assert_eq!(reader.data.capacity(), 0);
            assert!(reader.next_frame().is_err());
        }
    }

    #[test]
    fn extracted_small_frame_does_not_pin_large_receive_allocation() {
        let mut reader = BigBufReader::new(HEADER, TAIL);
        let mut input = frame(1, 1, &vec![7; MAX_MESSAGE_SIZE - 5]);
        input.extend_from_slice(&frame(2, 0, b""));
        reader.extend_from_slice(&input).unwrap();
        drop(reader.next_frame().unwrap().unwrap());
        let small = reader.next_frame().unwrap().unwrap();
        assert_eq!(small.len(), 3);
        assert!(reader.data.capacity() <= DEFAULT_MAX_RECEIVE_BYTES_SIZE);
    }

    #[test]
    fn invalid_second_frame_is_not_hidden_by_first_frame() {
        let mut input = frame(1, 1, b"ok");
        let mut invalid = frame(1, 2, b"bad");
        let end = invalid.len();
        invalid[end - 1] ^= 1;
        input.extend_from_slice(&invalid);
        let mut reader = BigBufReader::new(HEADER, TAIL);
        reader.extend_from_slice(&input).unwrap();
        assert_eq!(
            reader.next_frame().unwrap().unwrap().as_ref(),
            b"\x01\x01\x00ok"
        );
        assert!(reader.next_frame().is_err());
        assert!(reader.data.is_empty());
    }

    #[test]
    fn invalid_header_and_lengths_are_terminal() {
        for length in [0, 2, 3, 4, MAX_MESSAGE_SIZE as u64 + 1, u64::MAX] {
            let mut reader = BigBufReader::new(HEADER, TAIL);
            let mut input = HEADER.to_le_bytes().to_vec();
            input.extend_from_slice(&length.to_le_bytes());
            reader.extend_from_slice(&input).unwrap();
            assert!(reader.next_frame().is_err(), "length {length}");
            assert!(reader.data.is_empty());
        }
        let mut reader = BigBufReader::new(HEADER, TAIL);
        reader.extend_from_slice(&[0, 0]).unwrap();
        assert!(reader.next_frame().is_err());
        assert!(reader.extend_from_slice(&frame(1, 1, b"ok")).is_err());
    }

    #[test]
    fn maximum_frame_and_coalesced_next_read_are_accepted() {
        let mut input = frame(1, 1, &vec![7; MAX_MESSAGE_SIZE - 5]);
        input.extend_from_slice(&frame(2, 0, b""));
        let mut reader = BigBufReader::new(HEADER, TAIL);
        let mut lengths = Vec::new();
        for chunk in input.chunks(DEFAULT_MAX_RECEIVE_BYTES_SIZE) {
            reader.extend_from_slice(chunk).unwrap();
            assert!(reader.data.len() <= MAX_BUFFER_SIZE);
            while let Some(payload) = reader.next_frame().unwrap() {
                lengths.push(payload.len());
            }
        }
        assert_eq!(lengths, [MAX_MESSAGE_SIZE - 2, 3]);
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[tokio::test]
    async fn custom_receive_chunk_size_bounds_each_read() {
        let input = frame(1, 1, &vec![7; 4096]);
        let mut reader = BigBufReader::with_max_receive_bytes_size(HEADER, TAIL, 256);
        let mut source = input.as_ref();
        let mut total = 0;
        let mut parsed = Vec::new();
        while total < input.len() {
            let read = reader.read_from(&mut source).await.unwrap();
            assert!(read <= 256);
            total += read;
            while let Some(payload) = reader.next_frame().unwrap() {
                parsed.push(payload);
            }
        }
        assert_eq!(total, input.len());
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].len(), 4099);
        assert_eq!(parsed[0].as_ref()[..3], [1, 1, 0]);
    }

    #[test]
    fn buffer_limit_is_checked_before_allocation_even_without_parsing() {
        let mut reader = BigBufReader::new(HEADER, TAIL);
        reader.extend_from_slice(&vec![0; MAX_BUFFER_SIZE]).unwrap();
        assert!(reader.extend_from_slice(&[0]).is_err());
        assert_eq!(reader.data.capacity(), 0);
        assert!(
            reader
                .extend_from_slice(&vec![0; MAX_BUFFER_SIZE + 1])
                .is_err()
        );
        let mut fresh = BigBufReader::new(HEADER, TAIL);
        assert!(
            fresh
                .extend_from_slice(&vec![0; MAX_BUFFER_SIZE + 1])
                .is_err()
        );
        assert_eq!(fresh.data.capacity(), 0);
    }

    #[cfg(any(feature = "server", feature = "client"))]
    struct ScriptedReader {
        steps: std::collections::VecDeque<Poll<std::io::Result<Vec<u8>>>>,
        min_read_buf_len: usize,
    }

    #[cfg(any(feature = "server", feature = "client"))]
    impl ScriptedReader {
        fn new(steps: Vec<Poll<std::io::Result<Vec<u8>>>>) -> Self {
            Self {
                steps: steps.into(),
                min_read_buf_len: usize::MAX,
            }
        }
    }

    #[cfg(any(feature = "server", feature = "client"))]
    impl AsyncRead for ScriptedReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            self.min_read_buf_len = self.min_read_buf_len.min(buf.remaining());
            assert!(
                buf.remaining() > 0,
                "poll_read must never receive a 0-length ReadBuf"
            );
            match self.steps.pop_front() {
                Some(Poll::Pending) => Poll::Pending,
                Some(Poll::Ready(Ok(chunk))) => {
                    let take = chunk.len().min(buf.remaining());
                    buf.put_slice(&chunk[..take]);
                    if take < chunk.len() {
                        self.steps
                            .push_front(Poll::Ready(Ok(chunk[take..].to_vec())));
                    }
                    Poll::Ready(Ok(()))
                },
                Some(Poll::Ready(Err(err))) => Poll::Ready(Err(err)),
                None => Poll::Ready(Ok(())),
            }
        }
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[test]
    fn idle_reader_waits_with_zero_heap_and_non_empty_probe_buf() {
        let heartbeat = frame(2, 0, b"").to_vec();
        let mut reader = BigBufReader::new(HEADER, TAIL);
        assert_eq!(reader.data.capacity(), 0);

        let mut source =
            ScriptedReader::new(vec![Poll::Pending, Poll::Ready(Ok(heartbeat.clone()))]);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        {
            let mut read_fut = std::pin::pin!(reader.read_from(&mut source));
            assert!(read_fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(reader.data.capacity(), 0);
        assert!(source.min_read_buf_len > 0);

        {
            let mut read_fut = std::pin::pin!(reader.read_from(&mut source));
            let n = match read_fut.as_mut().poll(&mut cx) {
                Poll::Ready(Ok(n)) => n,
                other => panic!("expected Ready(Ok), got {other:?}"),
            };
            assert_eq!(n, heartbeat.len());
        }
        // Single complete small frame allocates only the exact payload bytes (no 4 KiB staging).
        assert_eq!(reader.data.len(), 3);
        assert!(reader.data.capacity() < INITIAL_READ_WINDOW);
        let parsed = reader.next_frame().unwrap().unwrap();
        assert_eq!(parsed.as_ref(), b"\x02\x00\x00");
        assert!(reader.data.is_empty());
        assert_eq!(reader.data.capacity(), 0);
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[tokio::test]
    async fn large_256k_frame_releases_backing_buffer_immediately_on_drain() {
        let large = frame(1, 7, &vec![b'L'; 256 * 1024]);
        let mut reader = BigBufReader::new(HEADER, TAIL);
        let mut source = large.as_ref();
        let mut parsed = None;
        while parsed.is_none() {
            let n = reader.read_from(&mut source).await.unwrap();
            assert!(n > 0);
            parsed = reader.next_frame().unwrap();
        }
        assert_eq!(parsed.unwrap().len(), 256 * 1024 + 3);
        assert!(reader.data.is_empty());
        assert_eq!(
            reader.data.capacity(),
            0,
            "256 KiB frame must release its large backing buffer immediately on drain"
        );
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[test]
    fn burst_32k_reuses_when_ready_and_shrinks_on_pending() {
        let small = frame(1, 1, b"ok").to_vec();
        let mut reader = BigBufReader::new(HEADER, TAIL);
        // Simulate a burst that grew the buffer to 32 KiB and then drained empty.
        reader.data = BytesMut::with_capacity(32 * 1024);
        assert_eq!(reader.data.capacity(), 32 * 1024);

        let mut source = ScriptedReader::new(vec![
            Poll::Ready(Ok(small.clone())),
            Poll::Pending,
            Poll::Ready(Ok(small.clone())),
        ]);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());

        // Ready immediately: reuses the existing 32 KiB buffer in-place with 0 reallocs.
        {
            let mut read_fut = std::pin::pin!(reader.read_from(&mut source));
            assert!(
                matches!(read_fut.as_mut().poll(&mut cx), Poll::Ready(Ok(n)) if n == small.len())
            );
        }
        assert_eq!(
            reader.next_frame().unwrap().unwrap().as_ref(),
            b"\x01\x01\x00ok"
        );
        assert!(reader.data.is_empty());
        assert!(reader.data.capacity() > INITIAL_READ_WINDOW);

        // Kernel buffer bottoms out (`Poll::Pending`): resets the empty >4 KiB buffer to 0 B.
        {
            let mut read_fut = std::pin::pin!(reader.read_from(&mut source));
            assert!(read_fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(reader.data.capacity(), 0);

        // Next wake still reads cleanly via the stack probe.
        {
            let mut read_fut = std::pin::pin!(reader.read_from(&mut source));
            assert!(
                matches!(read_fut.as_mut().poll(&mut cx), Poll::Ready(Ok(n)) if n == small.len())
            );
        }
        assert_eq!(
            reader.next_frame().unwrap().unwrap().as_ref(),
            b"\x01\x01\x00ok"
        );
        assert!(reader.data.capacity() <= INITIAL_READ_WINDOW);
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[tokio::test]
    async fn medium_frame_promotes_read_window_to_chunk_size() {
        let mut reader = BigBufReader::new(HEADER, TAIL);
        assert_eq!(reader.read_window, INITIAL_READ_WINDOW);

        // Small frame keeps the initial 4 KiB window.
        let small = frame(1, 1, b"small");
        let mut small_src = small.as_ref();
        reader.read_from(&mut small_src).await.unwrap();
        assert_eq!(reader.read_window, INITIAL_READ_WINDOW);
        assert!(reader.next_frame().unwrap().is_some());

        // Medium 8 KiB frame fills the probe / leaves partial bytes and promotes to read_chunk_size.
        let medium = frame(1, 2, &vec![b'm'; 8 * 1024]);
        let mut med_src = medium.as_ref();
        let mut got = None;
        while got.is_none() {
            reader.read_from(&mut med_src).await.unwrap();
            got = reader.next_frame().unwrap();
        }
        assert_eq!(got.unwrap().len(), 8 * 1024 + 3);
        assert_eq!(reader.read_window, DEFAULT_MAX_RECEIVE_BYTES_SIZE);
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[test]
    fn small_frame_shrinks_to_zero_and_invokes_on_idle_when_pending() {
        let small = frame(1, 1, b"ping").to_vec();
        let mut reader = BigBufReader::new(HEADER, TAIL);
        let mut source = ScriptedReader::new(vec![
            Poll::Ready(Ok(small.clone())),
            Poll::Pending,
            Poll::Ready(Ok(small.clone())),
            Poll::Pending,
        ]);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut idle_calls = 0usize;

        // First small frame uses the zero-staging inline fast path (0 B in `self.data`).
        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(n)) if n == small.len()));
        }
        assert_eq!(idle_calls, 0);
        assert_eq!(
            reader.next_frame().unwrap().unwrap().as_ref(),
            b"\x01\x01\x00ping"
        );
        assert!(reader.data.is_empty());
        assert_eq!(reader.data.capacity(), 0);

        // Entering Poll::Pending with empty data keeps capacity at 0 B and fires on_idle.
        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(idle_calls, 1);
        assert_eq!(reader.data.capacity(), 0);
        assert_eq!(reader.read_window, INITIAL_READ_WINDOW);

        // Next wake reads cleanly via the stack probe without losing frames, then shrinks again on Pending.
        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(n)) if n == small.len()));
        }
        assert_eq!(
            reader.next_frame().unwrap().unwrap().as_ref(),
            b"\x01\x01\x00ping"
        );
        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(idle_calls, 2);
        assert_eq!(reader.data.capacity(), 0);
    }

    #[cfg(any(feature = "server", feature = "client"))]
    #[test]
    fn partial_frame_does_not_shrink_or_invoke_on_idle_on_pending() {
        let full = frame(1, 1, b"hello-world").to_vec();
        let split = 8;
        let mut reader = BigBufReader::new(HEADER, TAIL);
        let mut source = ScriptedReader::new(vec![
            Poll::Ready(Ok(full[..split].to_vec())),
            Poll::Pending,
            Poll::Ready(Ok(full[split..].to_vec())),
        ]);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut idle_calls = 0usize;

        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(n)) if n == split));
        }
        assert!(reader.next_frame().unwrap().is_none());
        assert_eq!(reader.data.len(), split);

        // Pending with partial buffered bytes must keep the partial frame and skip on_idle.
        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(idle_calls, 0);
        assert_eq!(reader.data.len(), split);

        {
            let mut fut = std::pin::pin!(reader.read_from_with_on_idle(&mut source, || {
                idle_calls += 1;
            }));
            assert!(matches!(
                fut.as_mut().poll(&mut cx),
                Poll::Ready(Ok(n)) if n == full.len() - split
            ));
        }
        assert_eq!(
            reader.next_frame().unwrap().unwrap().as_ref(),
            b"\x01\x01\x00hello-world"
        );
    }
}
