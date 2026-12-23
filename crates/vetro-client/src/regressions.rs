//! Regression properties for fixed bugs (#131) that need the crate's private types. One test per
//! bug in `docs/quality/bug-regressions.md`; each fails on the code before its fix.

use crate::feedback::LinkMeter;
use proptest::prelude::*;
use vetro_protocol::datagram::{FragmentHeader, FrameFlags, FrameInfo};

/// One interval of frames, `(fragments, µs between two fragments)` each, every frame's first
/// fragment arriving `delay_us` after its capture (host clock `offset_us` ahead of the client).
fn interval(
    m: &mut LinkMeter,
    start_us: u64,
    frames: &[(u16, u64)],
    delay_us: u64,
    offset_us: u64,
    id: &mut u32,
) {
    for (k, &(count, spacing_us)) in frames.iter().enumerate() {
        let cap = start_us + k as u64 * 16_000;
        let h = FragmentHeader {
            frame_id: *id,
            frag_index: 0,
            frag_count: count,
            fec_parity: 0,
            flags: FrameFlags::empty(),
            capture_ts_us: offset_us + cap,
        };
        *id += 1;
        for i in 0..u64::from(count) {
            m.fragment(&h, 1_200, cap + delay_us + i * spacing_us);
        }
    }
}

proptest! {
    /// #52 (PR #62): a frame's own transfer time is not queueing. Two report intervals with the
    /// same path delay but frames of any size (a still screen, then motion or a keyframe whose
    /// last fragment lands milliseconds after its first) give a delay gradient of 0, and a real
    /// queue of `queue_us` shows as exactly that. Before the fix the sample was the frame's
    /// completion time, so large frames read as an overuse and cut the bitrate at motion start.
    #[test]
    fn a_frame_s_own_transfer_time_is_never_read_as_queueing(
        before in proptest::collection::vec((1u16..200, 0u64..2_000), 1..6),
        after in proptest::collection::vec((1u16..200, 0u64..2_000), 1..6),
        delay_us in 0u64..50_000,
        offset_us in 0u64..1_000_000_000,
        queue_us in 0u64..20_000,
    ) {
        let mut m = LinkMeter::new(0, 8_333);
        let mut id = 0;
        interval(&mut m, 0, &before, delay_us, offset_us, &mut id);
        m.report(500_000, 0);
        interval(&mut m, 500_000, &after, delay_us + queue_us, offset_us, &mut id);
        prop_assert_eq!(i64::from(m.report(1_000_000, 0).delay_gradient_us), queue_us as i64);
    }
}

/// A telemetry event for [`FrameTimes`], frame ids in a small range so slots are reused.
#[derive(Debug, Clone, Copy)]
enum Ev {
    Queued(u32),
    /// The decoder put the frame out; `false`: the event was dropped (full event queue).
    Decoded(u32, bool),
    Rendered(u32),
}

fn ev() -> impl Strategy<Value = Ev> {
    prop_oneof![
        (0u32..40).prop_map(Ev::Queued),
        ((0u32..40), any::<bool>()).prop_map(|(id, kept)| Ev::Decoded(id, kept)),
        (0u32..40).prop_map(Ev::Rendered),
    ]
}

proptest! {
    /// #93 (PR #112): a platform render time goes to the session clock by its age, never past
    /// now, and one from before the session (the frame id read as nanoseconds, what the platform
    /// reports for a buffer released without a render time) is 0, unknown. The #93 bug was the
    /// release call on the tablet; this guards the conversion it relies on.
    #[test]
    fn a_render_time_is_its_age_before_now_and_unknown_before_the_session(
        now_us in 0u64..1 << 40,
        now_ns in 0i64..1 << 62,
        rendered_ns in any::<i64>(),
    ) {
        let t = crate::decoder::render_time_us(now_us, now_ns, rendered_ns);
        let age_us = (i128::from(now_ns) - i128::from(rendered_ns)) / 1000;
        prop_assert!(t <= now_us);
        if age_us <= 0 {
            prop_assert_eq!(t, now_us);
        } else if age_us <= i128::from(now_us) {
            prop_assert_eq!(i128::from(t), i128::from(now_us) - age_us);
        } else {
            prop_assert_eq!(t, 0);
        }
    }

    /// #91 (PR #92, review): whatever order the decode and render events come in, and whichever
    /// decode events a full queue dropped, a frame's record goes out at most once per `queued`,
    /// for that frame, and never without its decode time. Before the fix a record whose decode
    /// event was dropped went out with `decode_out_us` 0 and spoiled the stage times.
    #[test]
    fn a_frame_record_is_reported_once_and_only_with_its_decode_time(
        events in proptest::collection::vec(ev(), 1..200),
        render_pending: bool,
    ) {
        let mut t = crate::telemetry::FrameTimes::default();
        let mut queued = std::collections::HashMap::<u32, u32>::new();
        for (k, e) in events.into_iter().enumerate() {
            let at_us = 1 + k as u64;
            let out = match e {
                Ev::Queued(id) => {
                    let info = FrameInfo {
                        frame_id: id,
                        flags: FrameFlags::empty(),
                        capture_ts_us: 0,
                    };
                    t.queued(&info, at_us, at_us, 0);
                    *queued.entry(id).or_default() += 1;
                    None
                }
                Ev::Decoded(id, true) => t.decoded(id, at_us, render_pending),
                Ev::Decoded(..) => None,
                Ev::Rendered(id) => t.rendered(id, at_us),
            };
            if let Some((_, r)) = out {
                prop_assert!(r.decode_out_us != 0, "{:?}", r);
                let n = queued.get_mut(&r.frame_id).filter(|n| **n > 0);
                prop_assert!(n.is_some(), "{:?} reported more often than queued", r);
                *n.unwrap() -= 1;
            }
        }
    }

    /// #91 (PR #92): a stall is a session loop silent for over `STALL_US`, or frames going into
    /// the decoder with none coming out for over `STALL_US` since the first of them, however
    /// many keep coming. A still picture (nothing going in) is no stall. Before the fix a
    /// stream frozen at its first decoded frame, with frames still arriving, read as streaming.
    #[test]
    fn a_stall_is_a_silent_loop_or_a_decoder_that_puts_nothing_out(
        steps in proptest::collection::vec((0u64..1_500_000, 0u8..3), 1..60),
    ) {
        const T: u64 = crate::telemetry::StatsSnapshot::STALL_US;
        let s = crate::telemetry::Stats::default();
        let mut now = 1;
        s.set_streaming(now);
        let (mut alive, mut waiting) = (now, None::<u64>);
        for (dt, what) in steps {
            now += dt;
            match what {
                0 => {
                    s.alive(now);
                    alive = now;
                }
                1 => {
                    s.frame_complete(0, now);
                    waiting.get_or_insert(now);
                }
                _ => {
                    s.frame_decoded();
                    waiting = None;
                }
            }
            for probe in [now, now + T, now + T + 1] {
                let want = probe - alive > T || waiting.is_some_and(|w| probe - w > T);
                prop_assert_eq!(s.snapshot().stalled(probe), want, "at {} µs", probe);
            }
        }
    }
}
