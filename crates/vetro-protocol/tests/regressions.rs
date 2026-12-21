//! Regression properties for fixed bugs (#131). One test per bug in
//! `docs/quality/bug-regressions.md`; each fails on the code before its fix.
//!
//! Only the public API that existed before the fixes is used, so the file also builds on the
//! parent of each fix commit, which is how the "fails before" column was checked.

use proptest::prelude::*;
use vetro_protocol::datagram::{Datagram, FrameFlags, FrameInfo, decode_datagram};
use vetro_protocol::{Fragmenter, PushOutcome, Reassembler, ReassemblerConfig};

/// 120 Hz: an 8 333 µs frame timeout.
fn cfg() -> ReassemblerConfig {
    ReassemblerConfig::for_refresh(120_000)
}

fn fragments(frame: &[u8], fec: u8) -> Vec<Vec<u8>> {
    let info = FrameInfo {
        frame_id: 1,
        flags: FrameFlags::empty(),
        capture_ts_us: 0,
    };
    Fragmenter::new()
        .fragment(info, frame, 1200, fec)
        .unwrap()
        .map(<[u8]>::to_vec)
        .collect()
}

/// Pushes one datagram; the frame's bytes when it completed it.
fn push(r: &mut Reassembler, now_us: u64, d: &[u8]) -> Option<Vec<u8>> {
    let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
        panic!("bad datagram");
    };
    match r.push(now_us, &header, payload) {
        Ok(PushOutcome::Complete(f)) => Some(f.data.to_vec()),
        _ => None,
    }
}

fn shuffle<T>(v: &mut [T], mut seed: u64) {
    for i in (1..v.len()).rev() {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        v.swap(i, (seed >> 33) as usize % (i + 1));
    }
}

proptest! {
    /// #77 (PR #124), item 1: the client thread stalls (GC, scheduler, a slow decode call) after
    /// part of a frame arrived; the rest waits in the socket and is read after the stall, maybe
    /// after one expire tick. The frame must complete, exact, with nothing lost. Before the fix
    /// the deadline ran on the wall clock from the first fragment, so any stall longer than one
    /// frame interval dropped a complete frame and cost a keyframe.
    #[test]
    fn a_client_stall_never_loses_a_frame_whose_fragments_waited_in_the_socket(
        frame in proptest::collection::vec(any::<u8>(), 2_000..40_000),
        fec in 0u8..=25,
        seed: u64,
        split in any::<prop::sample::Index>(),
        stall_us in 0u64..2_000_000,
        tick_first: bool,
    ) {
        let mut d = fragments(&frame, fec);
        shuffle(&mut d, seed);
        let k = 1 + split.index(d.len() - 1);
        let mut r = Reassembler::new(cfg());
        let mut got: Vec<Vec<u8>> = d[..k].iter().filter_map(|x| push(&mut r, 0, x)).collect();
        let mut now = stall_us;
        if tick_first {
            // The expire timer can fire before the waiting datagrams are read.
            r.expire(now);
        }
        for x in &d[k..] {
            now += 10; // the waiting datagrams are read back to back
            got.extend(push(&mut r, now, x));
        }
        prop_assert_eq!(got.len(), 1);
        prop_assert_eq!(&got[0], &frame);
        prop_assert_eq!(r.lost_frames(), 0);
    }

    /// #77 (PR #124), item 2: a large frame (a keyframe on a slow link) whose fragments keep
    /// coming, each within one frame interval of the previous, with the expire timer ticking
    /// every half interval, completes however long the whole frame takes. Before the fix the
    /// deadline was "one frame interval after the first fragment", size-blind, so every frame
    /// longer than that on the wire was cut off.
    #[test]
    fn a_frame_whose_fragments_keep_coming_is_never_cut_off(
        frame in proptest::collection::vec(any::<u8>(), 10_000..120_000),
        fec in 0u8..=25,
        gaps in proptest::collection::vec(0u64..8_333, 1..32),
    ) {
        let d = fragments(&frame, fec);
        let timeout = cfg().frame_timeout_us;
        let period = timeout / 2;
        let mut r = Reassembler::new(cfg());
        let (mut now, mut next_tick) = (0, period);
        let mut got = Vec::new();
        for (i, x) in d.iter().enumerate() {
            now += gaps[i % gaps.len()];
            while next_tick <= now {
                prop_assert_eq!(r.expire(next_tick), 0, "dropped at {} µs", next_tick);
                next_tick += period;
            }
            got.extend(push(&mut r, now, x));
        }
        prop_assert_eq!(got.len(), 1);
        prop_assert_eq!(&got[0], &frame);
        prop_assert_eq!(r.lost_frames(), 0);
    }
}
