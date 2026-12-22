//! Typed, length-prefixed message streams (ARCHITECTURE section 7.1).

use crate::{Error, close_code};
use core::marker::PhantomData;
use vetro_protocol::DecodeError;
use vetro_protocol::messages::{StreamMessage, decode_framed, encode_framed};

/// Sending half of one stream; one message type per stream.
pub struct MsgSender<M> {
    stream: quinn::SendStream,
    buf: Vec<u8>,
    _msg: PhantomData<fn(M)>,
}

impl<M: StreamMessage> MsgSender<M> {
    pub(crate) fn new(stream: quinn::SendStream, priority: i32) -> Self {
        // Fails only on a stream that is already closed; the first send then reports it.
        let _ = stream.set_priority(priority);
        Self {
            stream,
            buf: Vec::new(),
            _msg: PhantomData,
        }
    }

    /// Validates, frames and queues `msg`. The buffer is reused, so steady state allocates
    /// nothing here.
    pub async fn send(&mut self, msg: &M) -> Result<(), Error> {
        self.buf.clear();
        encode_framed(msg, &mut self.buf)?;
        self.stream.write_all(&self.buf).await?;
        Ok(())
    }

    /// Queues bytes as given, unchecked. Tests only: a peer that breaks the framing.
    #[cfg(feature = "test-util")]
    pub async fn send_raw(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.stream.write_all(bytes).await?;
        Ok(())
    }

    /// Ends the stream cleanly after everything queued.
    pub fn finish(&mut self) -> Result<(), Error> {
        self.stream
            .finish()
            .map_err(|_| Error::Stream("stream already closed"))
    }

    /// The scheduling priority of this stream (higher is sent first).
    pub fn priority(&self) -> Option<i32> {
        self.stream.priority().ok()
    }
}

/// Bytes read from a stream. Decoding a message moves a cursor, not the bytes after it: a buffer
/// full of small messages would be copied once for each of them (#176).
#[derive(Default)]
struct Unread {
    buf: Vec<u8>,
    /// Everything before this is decoded.
    start: usize,
}

impl Unread {
    /// The next whole message.
    fn decode<M: StreamMessage>(&mut self) -> Result<Option<M>, DecodeError> {
        let Some((msg, used)) = decode_framed(&self.buf[self.start..])? else {
            return Ok(None);
        };
        // REVERT #176: every message moves the bytes after it.
        self.buf.drain(..used);
        Ok(Some(msg))
    }

    /// Drops what is decoded; how much may be read now. `decode` checked the length prefix, so
    /// the pending message ends within `4 + MAX_BYTES` unread bytes: never read past it.
    fn room<M: StreamMessage>(&mut self) -> usize {
        self.buf.drain(..self.start);
        self.start = 0;
        (4 + M::MAX_BYTES).saturating_sub(self.buf.len()).max(1)
    }
}

/// Receiving half of one stream. Buffers at most one message (`4 + M::MAX_BYTES` bytes).
pub struct MsgReceiver<M> {
    stream: quinn::RecvStream,
    unread: Unread,
    _msg: PhantomData<fn() -> M>,
}

impl<M: StreamMessage> MsgReceiver<M> {
    pub(crate) fn new(stream: quinn::RecvStream) -> Self {
        Self {
            stream,
            unread: Unread::default(),
            _msg: PhantomData,
        }
    }

    /// The next message, or `None` when the peer finished the stream cleanly. A protocol
    /// violation stops the stream and returns `Err`; the caller should close the session.
    /// Cancel-safe: partial frames stay in `unread`, so a dropped call loses nothing.
    pub async fn recv(&mut self) -> Result<Option<M>, Error> {
        loop {
            match self.unread.decode() {
                Ok(Some(msg)) => return Ok(Some(msg)),
                Ok(None) => {}
                Err(e) => {
                    let _ = self.stream.stop(close_code::PROTOCOL_ERROR.into());
                    return Err(Error::Decode(e));
                }
            }
            let room = self.unread.room::<M>();
            match self.stream.read_chunk(room, true).await? {
                Some(chunk) => self.unread.buf.extend_from_slice(&chunk.bytes),
                None if self.unread.buf.is_empty() => return Ok(None),
                None => return Err(Error::Protocol("stream ended inside a message")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vetro_protocol::messages::{TelemetryDrops, TelemetryMessage};

    proptest! {
        /// T-5: however the stream is cut into chunks, the same messages come out in the same
        /// order; never more than one largest message is unread; decoding one copies nothing.
        #[test]
        fn t5_any_chunking_gives_the_same_messages(
            // Up to several times the telemetry limit (1 KiB), with varints of every length.
            dropped in proptest::collection::vec(
                (any::<u64>(), 0u32..64).prop_map(|(v, shift)| v >> shift),
                0..600,
            ),
            chunks in proptest::collection::vec(1usize..2000, 1..40),
        ) {
            let sent: Vec<_> = dropped
                .into_iter()
                .map(|dropped| TelemetryMessage::Drops(TelemetryDrops { dropped }))
                .collect();
            let mut wire = Vec::new();
            for m in &sent {
                encode_framed(m, &mut wire).unwrap();
            }
            let (mut rest, mut chunks) = (&wire[..], chunks.iter().cycle());
            let (mut unread, mut got) = (Unread::default(), Vec::new());
            loop {
                let read = unread.buf.len();
                while let Some(m) = unread.decode::<TelemetryMessage>().unwrap() {
                    got.push(m);
                    prop_assert_eq!(unread.buf.len(), read, "nothing moves for one message");
                }
                let room = unread.room::<TelemetryMessage>();
                if rest.is_empty() {
                    break;
                }
                let n = room.min(*chunks.next().unwrap()).min(rest.len());
                unread.buf.extend_from_slice(&rest[..n]);
                rest = &rest[n..];
                prop_assert!(unread.buf.len() <= 4 + TelemetryMessage::MAX_BYTES);
            }
            prop_assert!(unread.buf.is_empty());
            prop_assert_eq!(got, sent);
        }
    }
}
