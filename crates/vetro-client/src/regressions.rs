//! Regression properties for fixed bugs (#131) that need the crate's private types. One test per
//! bug in `docs/quality/bug-regressions.md`; each fails on the code before its fix.

use crate::feedback::LinkMeter;
use proptest::prelude::*;
use vetro_protocol::datagram::{FragmentHeader, FrameFlags};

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
        let mut m = LinkMeter::new(0);
        let mut id = 0;
        interval(&mut m, 0, &before, delay_us, offset_us, &mut id);
        m.report(500_000, 0);
        interval(&mut m, 500_000, &after, delay_us + queue_us, offset_us, &mut id);
        prop_assert_eq!(i64::from(m.report(1_000_000, 0).delay_gradient_us), queue_us as i64);
    }
}
