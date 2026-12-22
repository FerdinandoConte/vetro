//! The client's `LinkFeedback` for delay-based rate control (ARCHITECTURE section 7), one report
//! every [`LINK_FEEDBACK_INTERVAL_US`].
//!
//! - **Delay gradient:** each fragment gives a one-way delay sample, its arrival time (client
//!   clock) minus its frame's `capture_ts_us` (host clock). The unknown clock offset cancels in
//!   the difference. The interval's sample is the *minimum* over its fragments: a frame's first
//!   fragment, so the time a large frame (a keyframe, or every frame once the screen starts
//!   moving) takes to arrive in full is not read as queueing, and the positive noise of encode
//!   time drops out too; queueing raises every sample, the minimum too. The first fragment still
//!   includes the frame's encode time, so a systematic rise of encode time at motion start can
//!   still read as overuse (measured on #25; the fix would be a host send timestamp in the
//!   fragment header, a protocol change). The gradient is this
//!   interval's minimum minus the previous one's, which is used for at most
//!   [`MAX_REFERENCE_AGE_US`]: after a longer still screen the gradient is 0 and the new minimum
//!   becomes the reference, because clock drift between the two devices (up to hundreds of ppm
//!   when Android slews its clock) would otherwise add up to a false overuse.
//! - **Received rate:** fragment payload bytes received in the interval, scaled by each frame's
//!   data share (`data ÷ frag_count`), so it is in the encoder's units (no parity, no headers)
//!   and directly comparable with its bitrate. Fragments count whether or not their frame
//!   completes: under loss the link still delivered them, and counting only complete frames
//!   would read a congested link as far slower than it is.
//! - **Loss before FEC:** fragments received ÷ `frag_count` (data + parity) per frame. A frame
//!   is counted once [`SLOTS`] newer frames have started, so its late parity is in, and it
//!   counts in the interval where that happens. Frames of which no fragment arrived are not
//!   seen here; they are in `frames_lost`.
//!
//! Fixed size, allocation-free: it runs on the datagram path (section 10).

use vetro_protocol::datagram::FragmentHeader;
use vetro_protocol::messages::{LINK_FEEDBACK_INTERVAL_US, LinkFeedback};

/// Frames whose fragments are still being counted: the reassembler keeps 4 in flight too, and
/// more slots only delay the loss signal (8 cost one more cut in the end-to-end test).
const SLOTS: usize = 4;
/// A fragment more than this many frames older than its slot's frame, when the slot got nothing
/// for this many frame intervals, means the numbering broke (ADR-0019, the reassembler's
/// watchdog): it takes the slot over. Otherwise an older fragment is late and ignored.
const STALE_FRAMES: u32 = 64;

/// The oldest previous minimum a gradient is taken against: 10 intervals. Drift over 1 s stays
/// well under a millisecond even at 500 ppm, below the host's 2 ms overuse threshold.
const MAX_REFERENCE_AGE_US: u64 = 10 * LINK_FEEDBACK_INTERVAL_US as u64;

/// The report interval as a timer period.
pub(crate) const INTERVAL: std::time::Duration =
    std::time::Duration::from_micros(LINK_FEEDBACK_INTERVAL_US as u64);

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    id: u32,
    count: u16,
    got: u16,
    live: bool,
    /// When this frame's latest fragment arrived (client clock).
    last_us: u64,
}

#[derive(Debug)]
pub(crate) struct LinkMeter {
    since_us: u64,
    bytes: u64,
    min_delay: Option<i64>,
    /// The last interval's minimum that had a frame, and when that interval closed.
    prev_min_delay: Option<(i64, u64)>,
    lost_before: u64,
    expected: u64,
    received: u64,
    /// [`STALE_FRAMES`] frame intervals.
    stale_us: u64,
    slots: [Slot; SLOTS],
}

impl LinkMeter {
    /// Starts the first interval at `now_us`, for a stream of one frame per `frame_interval_us`.
    pub(crate) fn new(now_us: u64, frame_interval_us: u64) -> Self {
        Self {
            since_us: now_us,
            bytes: 0,
            min_delay: None,
            prev_min_delay: None,
            lost_before: 0,
            expected: 0,
            received: 0,
            stale_us: u64::from(STALE_FRAMES).saturating_mul(frame_interval_us),
            slots: [Slot::default(); SLOTS],
        }
    }

    /// A fragment the reassembler accepted (also one it ignored as no longer needed), with
    /// `payload` bytes, received at `received_us` (client clock).
    pub(crate) fn fragment(&mut self, h: &FragmentHeader, payload: usize, received_us: u64) {
        // Two clocks: only differences of this value mean anything. Saturating, so a host bug
        // (a timestamp past i64::MAX wraps negative) cannot overflow.
        let delay = (received_us as i64).saturating_sub(h.capture_ts_us as i64);
        self.min_delay = Some(self.min_delay.map_or(delay, |m| m.min(delay)));
        let count = u64::from(h.frag_count.max(1));
        self.bytes += payload as u64 * u64::from(h.data_count()) / count;
        let s = &mut self.slots[h.frame_id as usize % SLOTS];
        if s.live && s.id == h.frame_id {
            s.got = s.got.saturating_add(1).min(s.count);
            s.last_us = received_us;
            return;
        }
        // Reinterpreting the wrapped difference as signed gives the direction.
        let ahead = h.frame_id.wrapping_sub(s.id) as i32;
        let mut got = 1;
        if s.live && ahead <= 0 {
            let broken = ahead.unsigned_abs() > STALE_FRAMES
                && received_us.saturating_sub(s.last_us) > self.stale_us;
            if !broken {
                // A late fragment: numbering never restarts within a stream (ADR-0019).
                return;
            }
            // The slot's frame is from before the break: dropped uncounted. The new one may be a
            // stray whose other fragments are long gone, so it never counts as loss either.
            got = h.frag_count.max(1);
        } else if s.live {
            self.expected += u64::from(s.count);
            self.received += u64::from(s.got);
        }
        *s = Slot {
            id: h.frame_id,
            count: h.frag_count.max(1),
            got,
            live: true,
            last_us: received_us,
        };
    }

    /// Closes the interval at `now_us`; `lost_frames` is the reassembler's running count.
    pub(crate) fn report(&mut self, now_us: u64, lost_frames: u64) -> LinkFeedback {
        let interval_us = now_us.saturating_sub(self.since_us).max(1);
        let delay_gradient_us = match (self.min_delay, self.prev_min_delay) {
            (Some(now), Some((before, at)))
                if now_us.saturating_sub(at) <= MAX_REFERENCE_AGE_US =>
            {
                now.saturating_sub(before)
                    .clamp(i32::MIN.into(), i32::MAX.into())
            }
            _ => 0,
        };
        let loss_permille = (self.expected - self.received)
            .saturating_mul(1000)
            .checked_div(self.expected)
            .unwrap_or(0);
        let fb = LinkFeedback {
            interval_us: u32::try_from(interval_us).unwrap_or(u32::MAX),
            // Clamped to the i32 range above.
            delay_gradient_us: delay_gradient_us as i32,
            // received <= expected, so at most 1000.
            loss_permille: loss_permille as u16,
            received_kbps: u32::try_from(self.bytes.saturating_mul(8_000) / interval_us)
                .unwrap_or(u32::MAX),
            frames_lost: u32::try_from(lost_frames.saturating_sub(self.lost_before))
                .unwrap_or(u32::MAX),
        };
        if let Some(m) = self.min_delay.take() {
            self.prev_min_delay = Some((m, now_us));
        }
        self.since_us = now_us;
        self.bytes = 0;
        self.lost_before = lost_frames;
        (self.expected, self.received) = (0, 0);
        fb
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vetro_protocol::datagram::FrameFlags;
    use vetro_protocol::messages::{StreamMessage, TelemetryMessage};

    fn header(frame_id: u32, frag_count: u16) -> FragmentHeader {
        FragmentHeader {
            frame_id,
            frag_index: 0,
            frag_count,
            fec_parity: 0,
            flags: FrameFlags::empty(),
            capture_ts_us: 0,
        }
    }

    /// Frame `id` with `got` of `count` fragments.
    fn frags(m: &mut LinkMeter, id: u32, count: u16, got: u16) {
        for _ in 0..got {
            m.fragment(&header(id, count), 0, 0);
        }
    }

    /// A one-fragment frame captured at `capture_ts_us` (host clock), received at `received_us`.
    fn sample(m: &mut LinkMeter, received_us: u64, capture_ts_us: u64) {
        let h = FragmentHeader {
            capture_ts_us,
            ..header(0, 1)
        };
        m.fragment(&h, 0, received_us);
    }

    #[test]
    fn rate_is_data_bytes_received_over_the_interval() {
        let mut m = LinkMeter::new(1_000, 8_333);
        // 10 frames of 10 fragments of 1 250 bytes, 2 of them parity, one fragment of each
        // lost: 8/10 of 9 × 1 250 bytes per frame is data, 90 000 bytes in all.
        for id in 0..10 {
            let h = FragmentHeader {
                fec_parity: 2,
                ..header(id, 10)
            };
            for _ in 0..9 {
                m.fragment(&h, 1_250, 0);
            }
        }
        // 90 000 bytes in 100 ms = 7.2 Mbit/s.
        let r = m.report(101_000, 0);
        assert_eq!((r.interval_us, r.received_kbps), (100_000, 7_200));
        assert_eq!(m.report(201_000, 0).received_kbps, 0, "a new interval");
    }

    #[test]
    fn gradient_is_the_change_of_the_minimum_delay_whatever_the_clock_offset() {
        // Host clock 5 000 s ahead of ours.
        const AHEAD: u64 = 5_000_000_000;
        let mut m = LinkMeter::new(0, 8_333);
        // Interval 1: 10 ms base delay, one slow frame (encode-time noise).
        for (cap, delay) in [(0, 10_000), (16_000, 25_000), (33_000, 10_000)] {
            sample(&mut m, cap + delay, AHEAD + cap);
        }
        assert_eq!(
            m.report(100_000, 0).delay_gradient_us,
            0,
            "no previous interval"
        );
        // Interval 2: a queue builds 3 ms.
        for (cap, delay) in [(100_000, 13_000), (116_000, 14_000), (133_000, 30_000)] {
            sample(&mut m, cap + delay, AHEAD + cap);
        }
        assert_eq!(m.report(200_000, 0).delay_gradient_us, 3_000);
        // Interval 3: no frame (still screen), then interval 4 drains 2 ms against interval 2.
        assert_eq!(m.report(300_000, 0).delay_gradient_us, 0);
        sample(&mut m, 400_000 + 11_000, AHEAD + 400_000);
        assert_eq!(m.report(500_000, 0).delay_gradient_us, -2_000);
    }

    #[test]
    fn a_large_frame_taking_longer_to_arrive_is_not_queueing() {
        let mut m = LinkMeter::new(0, 8_333);
        // Still screen: one-fragment frames, 10 ms from capture to arrival.
        for cap in [0, 16_000, 33_000] {
            sample(&mut m, cap + 10_000, cap);
        }
        m.report(100_000, 0);
        // The screen starts moving: 40-fragment frames whose first fragment still arrives after
        // 10 ms and the last 4 ms later, the frame's own transfer time on a slower Wi-Fi. No
        // queue built, so no gradient (the completion time would read +4 ms: an overuse).
        for (id, cap) in [(3, 100_000), (4, 116_000), (5, 133_000)] {
            let h = FragmentHeader {
                capture_ts_us: cap,
                ..header(id, 40)
            };
            for i in 0..40 {
                m.fragment(&h, 1_200, cap + 10_000 + i * 100);
            }
        }
        assert_eq!(m.report(200_000, 0).delay_gradient_us, 0);
        // A queue still shows: every fragment 3 ms later.
        let h = FragmentHeader {
            capture_ts_us: 200_000,
            ..header(6, 40)
        };
        for i in 0..40 {
            m.fragment(&h, 1_200, 200_000 + 13_000 + i * 100);
        }
        assert_eq!(m.report(300_000, 0).delay_gradient_us, 3_000);
    }

    #[test]
    fn after_a_long_still_screen_the_old_minimum_is_not_a_reference() {
        let mut m = LinkMeter::new(0, 8_333);
        sample(&mut m, 10_000, 0);
        m.report(100_000, 0);
        // 5 s without a frame, then the delay reads 3 ms higher: clock drift, not a queue.
        let mut now = 100_000;
        for _ in 0..50 {
            now += 100_000;
            assert_eq!(m.report(now, 0).delay_gradient_us, 0);
        }
        sample(&mut m, now + 13_000, now);
        now += 100_000;
        assert_eq!(m.report(now, 0).delay_gradient_us, 0, "stale reference");
        // That frame is the new reference.
        sample(&mut m, now + 15_000, now);
        assert_eq!(m.report(now + 100_000, 0).delay_gradient_us, 2_000);
    }

    #[test]
    fn loss_counts_fragments_before_fec_once_a_frame_is_closed() {
        let mut m = LinkMeter::new(0, 8_333);
        // Frame 0: 8 of 10 fragments; frame 1: 10 of 10. Not closed yet.
        frags(&mut m, 0, 10, 8);
        frags(&mut m, 1, 10, 10);
        assert_eq!(m.report(100_000, 0).loss_permille, 0);
        // Frames 8 and 9 reuse the slots of 0 and 1: they close 20 fragments, 2 missing.
        frags(&mut m, 8, 10, 10);
        frags(&mut m, 9, 10, 10);
        // A late fragment of the closed frame 1 changes nothing; duplicates cap at the count.
        frags(&mut m, 1, 10, 1);
        frags(&mut m, 8, 10, 5);
        assert_eq!(m.report(200_000, 0).loss_permille, 100);
        // Frames 16 and 17 close 8 and 9 (and their duplicates) without loss.
        frags(&mut m, 16, 10, 1);
        frags(&mut m, 17, 10, 1);
        assert_eq!(m.report(300_000, 0).loss_permille, 0);
    }

    #[test]
    fn a_fragment_far_back_is_ignored() {
        let mut m = LinkMeter::new(0, 8_333);
        frags(&mut m, 1_000, 4, 4);
        // 1000 frames back, same slot: a stray fragment, it must not take the slot over.
        frags(&mut m, 0, 4, 1);
        frags(&mut m, 1_004, 4, 4);
        assert_eq!(m.report(100_000, 0).loss_permille, 0);
    }

    #[test]
    fn a_bogus_far_ahead_fragment_reports_no_false_loss() {
        let mut m = LinkMeter::new(0, 8_333);
        frags(&mut m, 1_000, 4, 4);
        // One fragment of a bogus id far ahead (the reassembler's watchdog case): live frames of
        // its slot are skipped until it got nothing for 64 intervals, then one takes it over and
        // the bogus frame is dropped uncounted.
        frags(&mut m, 101_000, 5, 1);
        for id in 1_001..=1_100u32 {
            for _ in 0..4 {
                m.fragment(&header(id, 4), 0, u64::from(id - 1_000) * 8_333);
            }
        }
        assert_eq!(m.slots[0].id, 1_100, "the bogus slot measures again");
        assert_eq!(m.report(1_000_000, 0).loss_permille, 0);
    }

    /// The host restarts its numbering (against ADR-0019): once a slot got nothing for 64
    /// intervals, the new numbering takes it over, so the meter measures loss again (PR #82).
    #[test]
    fn the_meter_measures_again_after_a_backward_break() {
        let mut m = LinkMeter::new(0, 8_333);
        for id in 1_000..1_004 {
            frags(&mut m, id, 4, 4);
        }
        let _ = m.report(100_000, 0);
        for id in 0..200u32 {
            for _ in 0..2 {
                m.fragment(&header(id, 4), 0, u64::from(id + 1) * 8_333);
            }
        }
        assert!(m.report(2_000_000, 0).loss_permille >= 400);
    }

    /// A still screen of 100 intervals, then one fragment (1 of 20) of a stray old frame: it
    /// takes a slot over but must not count its missing fragments as loss (PR #82 review).
    #[test]
    fn a_stray_after_a_still_screen_reports_no_loss() {
        const T: u64 = 8_333;
        let mut m = LinkMeter::new(0, T);
        let at = |m: &mut LinkMeter, id: u32, count: u16, got: u16, k: u64| {
            for _ in 0..got {
                m.fragment(&header(id, count), 0, k * T);
            }
        };
        for id in 1_000..=1_003u32 {
            at(&mut m, id, 4, 4, u64::from(id - 1_000));
        }
        at(&mut m, 900, 20, 1, 103);
        for id in 1_004..=1_043u32 {
            at(&mut m, id, 4, 4, u64::from(id - 1_000) + 100);
        }
        assert_eq!(m.report(1_000_000, 0).loss_permille, 0);
    }

    #[test]
    fn frames_lost_is_per_interval() {
        let mut m = LinkMeter::new(0, 8_333);
        assert_eq!(m.report(100_000, 3).frames_lost, 3);
        assert_eq!(m.report(200_000, 3).frames_lost, 0);
        assert_eq!(m.report(300_000, 5).frames_lost, 2);
    }

    /// Cost on the datagram path: `cargo test --release -p vetro-client --lib bench -- --ignored
    /// --nocapture`.
    #[test]
    #[ignore = "micro-benchmark"]
    #[allow(clippy::print_stderr)] // the result is the printout
    fn bench_meter_cost() {
        let mut m = LinkMeter::new(0, 8_333);
        let n: u32 = 20_000_000;
        let t = std::time::Instant::now();
        for i in 0..n {
            // 40 fragments per frame, a report every 600 frames.
            let id = i / 40;
            m.fragment(std::hint::black_box(&header(id, 40)), 1_200, u64::from(i));
            if i % 24_000 == 0 {
                std::hint::black_box(m.report(u64::from(i), 0));
            }
        }
        let ns = t.elapsed().as_nanos() as f64 / f64::from(n);
        eprintln!("LinkMeter: {ns:.2} ns per fragment, all calls included");
    }

    proptest! {
        /// Whatever arrives, in any order, the report is one the host accepts.
        #[test]
        fn any_input_gives_a_valid_report(
            events in proptest::collection::vec(
                (
                    any::<u32>(),
                    any::<u16>(),
                    any::<u64>(),
                    any::<u64>(),
                    0usize..10_000_000,
                    any::<bool>(),
                    any::<u64>(),
                    any::<u64>(),
                ),
                0..300,
            ),
        ) {
            // Timestamps over the whole u64 range (a buggy host): nothing may overflow.
            let mut m = LinkMeter::new(0, 8_333);
            for (id, count, rx, cap, bytes, report, now, lost) in events {
                let h = FragmentHeader {
                    capture_ts_us: cap,
                    ..header(id, count)
                };
                m.fragment(&h, bytes, rx);
                if report {
                    let fb = m.report(now, lost);
                    prop_assert!(fb.loss_permille <= 1000);
                    prop_assert!(TelemetryMessage::LinkFeedback(fb).validate().is_ok());
                }
            }
        }
    }
}
