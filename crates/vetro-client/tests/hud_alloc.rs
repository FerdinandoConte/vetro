//! ARCHITECTURE section 10: recording a frame for the HUD allocates nothing, while the HUD reads
//! and after the queue is full because it is off (#168). A counting global allocator checks it;
//! this binary holds one test, so no other thread allocates while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use vetro_client::hud::{Hud, Record};
use vetro_protocol::messages::{ClientFrameTimes, HostFrameTimes};

struct Counting;
static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to `System` unchanged; it only counts. `realloc` and
// `alloc_zeroed` keep their default bodies, which call `alloc`.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Relaxed) {
            ALLOCS.fetch_add(1, Relaxed);
        }
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[test]
fn recording_a_frame_allocates_nothing() {
    let hud = Hud::default();
    let second = |s: u64, ids: std::ops::Range<u32>| {
        COUNTING.store(true, Relaxed);
        for frame_id in ids {
            let t = s * 1_000_000 + 1 + u64::from(frame_id);
            hud.record(Record::Host(HostFrameTimes {
                frame_id,
                capture_us: t,
                encode_start_us: t,
                encode_end_us: t,
                send_us: t,
                encoded_bytes: 1,
            }));
            hud.record(Record::Client {
                capture_us: t,
                times: ClientFrameTimes {
                    frame_id,
                    received_us: t,
                    decode_in_us: t,
                    decode_out_us: t,
                    rendered_us: t,
                    fec_recovered: 0,
                },
            });
        }
        COUNTING.store(false, Relaxed);
    };
    for s in 0..10 {
        let first = s as u32 * 120;
        second(s, first..first + 120);
        assert_eq!(hud.read((s + 1) * 1_000_000, None).fps, 120);
    }
    second(20, 0..5_000); // nobody reads: far more than the queue holds
    assert_eq!(ALLOCS.load(Relaxed), 0);
}
