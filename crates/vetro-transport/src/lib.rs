//! Vetro transport: QUIC (quinn) with pinned mutual TLS, pairing, channel priorities, the video
//! datagram path and a low-latency congestion controller (ARCHITECTURE sections 7–9,
//! ADR-0006, ADR-0008).
//!
//! - [`Host`] binds the engine's endpoint, issues pairing tokens and accepts sessions.
//! - [`Client`] connects to a host whose certificate fingerprint it knows from the QR code.
//! - A session exists only after the TLS handshake (both certificates pinned) and the `Hello`
//!   exchange (version negotiated, pairing token redeemed on the first connection). Until then
//!   nothing but `Hello` is sent or read (section 7.1).
//!
//! Crypto: rustls with the `ring` provider, TLS 1.3 only, no session resumption and no 0-RTT,
//! so every connection runs the full handshake through the pinning verifiers.
//!
//! Nothing here logs. Secrets (private key, pairing token) never appear in `Debug` output.
#![forbid(unsafe_code)]
#![deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

mod cc;
mod channel;
mod endpoint;
mod identity;
#[cfg(test)]
mod invariants;
mod pairing;
mod verify;

pub use channel::{MsgReceiver, MsgSender};
pub use endpoint::{
    Client, ClientLink, ClientSession, Connecting, Host, HostSession, PeerStream, StreamAcceptor,
};
pub use identity::{Fingerprint, Identity};
pub use pairing::PAIR_TOKEN_TTL;

use std::time::Duration;
use vetro_protocol::version::VersionMismatch;
use vetro_protocol::{DecodeError, EncodeError, FragmentError};

/// Stream priorities (higher is sent first). Input must never wait behind anything else.
pub const PRIORITY_INPUT: i32 = 2;
pub const PRIORITY_CONTROL: i32 = 1;
pub const PRIORITY_TELEMETRY: i32 = 0;

/// Limit for the TLS handshake plus the `Hello` exchange; a peer that stalls is dropped.
pub const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
/// A silent peer is gone after this long; keep-alives every [`KEEP_ALIVE`] keep a live one up.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
pub const KEEP_ALIVE: Duration = Duration::from_secs(1);

/// QUIC application close and stream stop codes (ARCHITECTURE section 7.1).
pub mod close_code {
    pub const NORMAL: u32 = 0;
    pub const PROTOCOL_ERROR: u32 = 1;
    /// The client is not paired and brought no valid pairing token.
    pub const NOT_PAIRED: u32 = 2;
    pub const VERSION_MISMATCH: u32 = 3;
    /// The host cannot go on streaming (e.g. its encoder kept failing after a GPU reset);
    /// reconnecting may succeed.
    /// The host sends this and [`HOST_SETUP`] only to a paired client, on a first connection
    /// after it redeemed the token: the client keeps the pairing on them.
    pub const HOST_ERROR: u32 = 4;
    /// The host is not set up to stream to this client (its virtual display driver is missing,
    /// or does not offer the client's mode): retrying cannot help until someone fixes the PC.
    /// A client that predates it sees an unknown code, a generic connection end.
    pub const HOST_SETUP: u32 = 5;
}

/// Everything that can go wrong in the transport.
#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// Bad local TLS configuration (not expected).
    Tls(rustls::Error),
    /// Identity file or key problem; the string says what.
    Identity(&'static str),
    /// The TLS handshake failed: wrong host fingerprint, client not paired (and no pairing
    /// window open), or a TLS alert from either side.
    Handshake(quinn::ConnectionError),
    /// The host refused a provisional pairing: missing, wrong, expired or reused token.
    NotPaired,
    /// The host closed with [`close_code::HOST_ERROR`]: it cannot go on streaming (its encoder
    /// kept failing). Reconnecting may succeed.
    HostError,
    /// The host closed with [`close_code::HOST_SETUP`]: the PC needs fixing (driver missing,
    /// mode not offered). Reconnecting will not help.
    HostSetup,
    VersionMismatch(VersionMismatch),
    /// The connection ended after setup.
    Connection(quinn::ConnectionError),
    /// A stream was reset or stopped by the peer, or used after it closed.
    Stream(&'static str),
    /// The peer broke the protocol.
    Decode(DecodeError),
    Protocol(&'static str),
    Encode(EncodeError),
    Fragment(FragmentError),
    Datagram(quinn::SendDatagramError),
    /// Setup took longer than [`SETUP_TIMEOUT`].
    Timeout,
    /// The host was full and a newer connection took this setup's slot.
    Evicted,
}

impl Error {
    /// The link went away and the host did not say why (#128): silence until the idle or setup
    /// timeout, a dead socket, a refused setup. Trying again may work. An application close
    /// code, a failed handshake or another version is an answer, not a loss.
    pub fn is_lost(&self) -> bool {
        use quinn::ConnectionError as C;
        match self {
            Self::Io(_) | Self::Timeout => true,
            Self::Connection(e) => !matches!(
                e,
                C::ApplicationClosed(_) | C::LocallyClosed | C::VersionMismatch
            ),
            _ => false,
        }
    }

    /// The two sides speak different protocol versions: found here, or by the peer (close code
    /// 3). Trying again cannot help.
    pub fn is_version_mismatch(&self) -> bool {
        match self {
            Self::VersionMismatch(_) => true,
            Self::Connection(quinn::ConnectionError::ApplicationClosed(c)) => {
                c.error_code == close_code::VERSION_MISMATCH.into()
            }
            _ => false,
        }
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "i/o: {e}"),
            Self::Tls(e) => write!(f, "tls config: {e}"),
            Self::Identity(s) => f.write_str(s),
            Self::Handshake(e) => write!(f, "handshake rejected: {e}"),
            Self::NotPaired => f.write_str("device is not paired"),
            Self::HostError => f.write_str("the host cannot go on streaming"),
            Self::HostSetup => f.write_str("the host is not set up to stream to this device"),
            Self::VersionMismatch(e) => e.fmt(f),
            Self::Connection(e) => write!(f, "connection: {e}"),
            Self::Stream(s) => write!(f, "stream: {s}"),
            Self::Decode(e) => write!(f, "peer sent invalid data: {e}"),
            Self::Protocol(s) => write!(f, "protocol violation: {s}"),
            Self::Encode(e) => write!(f, "encode: {e}"),
            Self::Fragment(e) => write!(f, "fragment: {e}"),
            Self::Datagram(e) => write!(f, "datagram: {e}"),
            Self::Timeout => f.write_str("session setup timed out"),
            Self::Evicted => f.write_str("setup evicted: host busy with newer connections"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rustls::Error> for Error {
    fn from(e: rustls::Error) -> Self {
        Self::Tls(e)
    }
}

impl From<DecodeError> for Error {
    fn from(e: DecodeError) -> Self {
        Self::Decode(e)
    }
}

impl From<EncodeError> for Error {
    fn from(e: EncodeError) -> Self {
        Self::Encode(e)
    }
}

impl From<FragmentError> for Error {
    fn from(e: FragmentError) -> Self {
        Self::Fragment(e)
    }
}

impl From<quinn::SendDatagramError> for Error {
    fn from(e: quinn::SendDatagramError) -> Self {
        match e {
            quinn::SendDatagramError::ConnectionLost(c) => c.into(),
            e => Self::Datagram(e),
        }
    }
}

/// Classifies a connection end: a TLS alert (QUIC crypto error 0x100–0x1ff) from either side is
/// a rejected handshake, our own `NOT_PAIRED` code is a refused pairing, `HOST_ERROR` a host
/// that cannot stream and `HOST_SETUP` a host that needs fixing. Any other code, also one added
/// after this build, is a plain [`Error::Connection`].
impl From<quinn::ConnectionError> for Error {
    fn from(e: quinn::ConnectionError) -> Self {
        use quinn::ConnectionError as C;
        let is_tls = |code: quinn::TransportErrorCode| (0x100..0x200).contains(&u64::from(code));
        match &e {
            C::TransportError(t) if is_tls(t.code) => Self::Handshake(e),
            C::ConnectionClosed(c) if is_tls(c.error_code) => Self::Handshake(e),
            C::ApplicationClosed(c) => match u32::try_from(c.error_code.into_inner()) {
                Ok(close_code::NOT_PAIRED) => Self::NotPaired,
                Ok(close_code::HOST_ERROR) => Self::HostError,
                Ok(close_code::HOST_SETUP) => Self::HostSetup,
                _ => Self::Connection(e),
            },
            _ => Self::Connection(e),
        }
    }
}

impl From<quinn::WriteError> for Error {
    fn from(e: quinn::WriteError) -> Self {
        match e {
            quinn::WriteError::ConnectionLost(c) => c.into(),
            quinn::WriteError::Stopped(_) => Self::Stream("stopped by the peer"),
            _ => Self::Stream("closed"),
        }
    }
}

impl From<quinn::ReadError> for Error {
    fn from(e: quinn::ReadError) -> Self {
        match e {
            quinn::ReadError::ConnectionLost(c) => c.into(),
            quinn::ReadError::Reset(_) => Self::Stream("reset by the peer"),
            _ => Self::Stream("closed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn only_a_connection_that_ends_without_an_answer_is_lost() {
        use quinn::ConnectionError as C;
        // What a connection sees when its endpoint died of a socket error.
        let dead_endpoint = C::TransportError(quinn::TransportErrorCode::INTERNAL_ERROR.into());
        for e in [C::TimedOut, C::Reset, dead_endpoint] {
            assert!(Error::from(e.clone()).is_lost(), "{e:?}");
        }
        assert!(Error::Timeout.is_lost());
        for e in [C::LocallyClosed, C::VersionMismatch] {
            assert!(!Error::from(e.clone()).is_lost(), "{e:?}");
        }
        for code in 0..=6 {
            assert!(!closed_with(code).is_lost(), "close code {code}");
        }
        let alert = C::TransportError(quinn::TransportErrorCode::crypto(42).into());
        assert!(!Error::from(alert).is_lost(), "a refused handshake");
    }

    /// A stream call sees a dead link as the same loss the connection reports, so the client
    /// reconnects (#128); a stream the peer ended is not a loss, and says who ended it.
    #[test]
    fn a_stream_error_keeps_its_cause() {
        use quinn::{ConnectionError::TimedOut, ReadError, VarInt, WriteError};
        assert!(Error::from(WriteError::ConnectionLost(TimedOut)).is_lost());
        assert!(Error::from(ReadError::ConnectionLost(TimedOut)).is_lost());
        for (e, says) in [
            (
                Error::from(WriteError::Stopped(VarInt::from_u32(0))),
                "stopped by the peer",
            ),
            (
                Error::from(ReadError::Reset(VarInt::from_u32(0))),
                "reset by the peer",
            ),
        ] {
            assert!(!e.is_lost());
            assert!(e.to_string().contains(says), "{e}");
        }
    }

    fn closed_with(code: u64) -> Error {
        quinn::ConnectionError::ApplicationClosed(quinn::ApplicationClose {
            error_code: quinn::VarInt::from_u64(code).unwrap(),
            reason: bytes::Bytes::new(),
        })
        .into()
    }

    proptest! {
        /// Every close code a peer can send is classified, and only our own codes get their own
        /// error: an unknown one (a newer peer's) is a plain connection end, never a guess.
        #[test]
        fn every_close_code_is_classified(
            code in prop_oneof![0..16u64, 0..=quinn::VarInt::MAX.into_inner()]
        ) {
            let e = closed_with(code);
            match code {
                2 => prop_assert!(matches!(e, Error::NotPaired)),
                4 => prop_assert!(matches!(e, Error::HostError)),
                5 => prop_assert!(matches!(e, Error::HostSetup)),
                _ => prop_assert!(
                    matches!(e, Error::Connection(quinn::ConnectionError::ApplicationClosed(_))),
                    "{e:?}"
                ),
            }
        }
    }

    #[test]
    fn only_close_code_3_is_a_version_mismatch() {
        for code in (0..=6).chain([(1 << 32) | 3]) {
            assert_eq!(closed_with(code).is_version_mismatch(), code == 3, "{code}");
        }
        assert!(!Error::Timeout.is_version_mismatch());
    }

    #[test]
    fn known_codes_and_their_neighbours() {
        assert!(matches!(
            closed_with(close_code::HOST_SETUP.into()),
            Error::HostSetup
        ));
        // The same low 32 bits as a known code, above u32: not that code.
        assert!(matches!(closed_with((1 << 32) | 5), Error::Connection(_)));
        assert!(matches!(closed_with(6), Error::Connection(_)));
    }
}
