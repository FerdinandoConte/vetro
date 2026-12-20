//! The seam between the platform-neutral session and a video decoder.
//!
//! Android implements it with NDK `AMediaCodec` in async mode ([`crate::android`]); x86 tests use
//! a mock. The session calls [`Decoder::decode`] once per complete access unit, in frame order;
//! the decoder reports output and render times from any thread through [`DecoderEvents`].

use crate::clock::Clock;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use vetro_protocol::datagram::FrameInfo;
use vetro_protocol::messages::{Configure, Profile};

pub trait Decoder: Send {
    /// Profiles this device can decode, best first; sent to the host in `Capabilities`.
    fn profiles(&self) -> Vec<Profile>;

    /// Starts decoding the host's stream, replacing any earlier configuration. Called on every
    /// `Configure`, before the first frame of that stream.
    fn configure(&mut self, cfg: &Configure, events: DecoderEvents) -> Result<(), DecoderError>;

    /// Queues one complete access unit and returns at once. `Ok(false)`: no input buffer was free
    /// (or the unit did not fit), so it was dropped; the session requests a keyframe.
    fn decode(&mut self, info: &FrameInfo, data: &[u8]) -> Result<bool, DecoderError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecoderError {
    pub what: &'static str,
    /// Platform status code, 0 when there is none.
    pub code: i32,
}

impl core::fmt::Display for DecoderError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "decoder: {} ({})", self.what, self.code)
    }
}

impl std::error::Error for DecoderError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderEvent {
    /// The decoder produced `frame_id` at `at_us`; it is released for display at once.
    /// `render_pending`: a [`DecoderEvent::Rendered`] for it will follow.
    Decoded {
        frame_id: u32,
        at_us: u64,
        render_pending: bool,
    },
    /// `frame_id` reached the display at `at_us`.
    Rendered { frame_id: u32, at_us: u64 },
    /// The codec failed; the session ends.
    Error(DecoderError),
}

/// Where a decoder reports what happened, from any thread. Never blocks: when the session lags
/// behind by [`EVENT_QUEUE`] events, new ones are dropped (they only feed telemetry) and counted
/// in the session's telemetry drop count (ADR-0018).
#[derive(Debug, Clone)]
pub struct DecoderEvents {
    tx: mpsc::Sender<DecoderEvent>,
    clock: Clock,
    dropped: Arc<AtomicU64>,
}

pub(crate) const EVENT_QUEUE: usize = 64;

impl DecoderEvents {
    pub(crate) fn new(
        clock: Clock,
        dropped: Arc<AtomicU64>,
    ) -> (Self, mpsc::Receiver<DecoderEvent>) {
        let (tx, rx) = mpsc::channel(EVENT_QUEUE);
        (Self { tx, clock, dropped }, rx)
    }

    /// The session clock (microseconds), the one event times are in.
    pub fn now_us(&self) -> u64 {
        self.clock.now_us()
    }

    /// Lock-free and allocation-free; a closed queue (a replaced codec) is not a drop.
    pub fn send(&self, event: DecoderEvent) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(event) {
            self.dropped.fetch_add(1, Relaxed);
        }
    }
}

/// A platform render time (`rendered_ns`, `CLOCK_MONOTONIC`) on the session clock, from the two
/// clocks read together now. Converted by age, because render events may come in batches.
/// 0 (unknown) when it lies before the session started.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn render_time_us(now_us: u64, now_ns: i64, rendered_ns: i64) -> u64 {
    let age_us = u64::try_from(now_ns.saturating_sub(rendered_ns) / 1000).unwrap_or(0);
    now_us.saturating_sub(age_us)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_a_full_queue_refuses_are_counted_and_a_closed_queue_is_not() {
        let dropped = Arc::new(AtomicU64::new(0));
        let (events, rx) = DecoderEvents::new(Clock::new(), Arc::clone(&dropped));
        let ev = DecoderEvent::Rendered {
            frame_id: 1,
            at_us: 2,
        };
        for _ in 0..EVENT_QUEUE + 3 {
            events.send(ev);
        }
        assert_eq!(dropped.load(Relaxed), 3);
        drop(rx);
        events.send(ev);
        assert_eq!(
            dropped.load(Relaxed),
            3,
            "a replaced codec's events are not drops"
        );
    }

    const NOW_US: u64 = 5_000_000;
    const NOW_NS: i64 = 165_093_000_000_000;

    #[test]
    fn a_render_time_goes_to_the_session_clock_by_its_age() {
        assert_eq!(
            render_time_us(NOW_US, NOW_NS, NOW_NS - 2_000_000),
            NOW_US - 2_000
        );
        assert_eq!(render_time_us(NOW_US, NOW_NS, NOW_NS), NOW_US);
    }

    #[test]
    fn a_render_time_in_the_future_is_now() {
        assert_eq!(render_time_us(NOW_US, NOW_NS, NOW_NS + 1_000), NOW_US);
    }

    #[test]
    fn a_render_time_before_the_session_is_unknown() {
        // #93: without an explicit release time the platform reports the frame's presentation
        // time (the frame id, in µs) as nanoseconds, days before the session started.
        assert_eq!(render_time_us(NOW_US, NOW_NS, 12_000), 0);
        assert_eq!(render_time_us(NOW_US, NOW_NS, i64::MIN), 0);
    }
}
