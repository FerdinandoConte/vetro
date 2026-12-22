//! ARCHITECTURE section 10: after the first frames, fragmenting and reassembly allocate nothing,
//! with and without parity and with Reed–Solomon recovery (#131). A counting global allocator
//! checks it; this binary holds one test, so no other thread allocates while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use vetro_protocol::datagram::{Datagram, FrameFlags, FrameInfo, decode_datagram};
use vetro_protocol::fec::{FecDecoder, FecEncoder};
use vetro_protocol::{Fragmenter, PushOutcome, Reassembler, ReassemblerConfig, warm_up_fec};

struct Counting;
static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to `System` unchanged; it only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Sends `frames` frames of `frame` through a fragmenter and a reassembler, dropping every
/// `lose_every`-th datagram (0: none); every frame must complete.
fn run(
    f: &mut Fragmenter,
    r: &mut Reassembler,
    id: &mut u32,
    frames: u32,
    frame: &[u8],
    (fec, lose_every): (u8, usize),
) {
    for _ in 0..frames {
        let info = FrameInfo {
            frame_id: *id,
            flags: FrameFlags::empty(),
            capture_ts_us: 0,
        };
        let now = u64::from(*id) * 8_333;
        *id += 1;
        let mut done = false;
        for (k, d) in f.fragment(info, frame, 1200, fec).unwrap().enumerate() {
            if lose_every > 0 && k % lose_every == 0 {
                continue;
            }
            let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
                panic!("datagram {k} does not decode");
            };
            if let Ok(PushOutcome::Complete(c)) = r.push(now, &header, payload) {
                assert_eq!(c.data, frame);
                done = true;
                break;
            }
        }
        assert!(done, "frame {} not completed", *id - 1);
    }
}

#[test]
fn steady_state_fragmenting_and_reassembly_allocate_nothing() {
    warm_up_fec().unwrap();
    let mut f = Fragmenter::new();
    let mut r = Reassembler::new(ReassemblerConfig::for_refresh(120_000));
    let mut id = 0;
    // (bytes, fec %, lose every n-th datagram): plain, parity unused, parity used.
    let cases = [
        (100_000, 0, 0),
        (100_000, 10, 0),
        (100_000, 10, 20),
        (1_000_000, 25, 6),
    ];
    let frames: Vec<Vec<u8>> = cases
        .iter()
        .map(|&(bytes, ..)| (0..bytes).map(|i| (i * 31) as u8).collect())
        .collect();
    for (frame, &(_, fec, lose)) in frames.iter().zip(&cases) {
        run(&mut f, &mut r, &mut id, 8, frame, (fec, lose)); // reach the high-water mark
    }
    for (frame, &(bytes, fec, lose)) in frames.iter().zip(&cases) {
        ALLOCS.store(0, Ordering::Relaxed);
        COUNTING.store(true, Ordering::Relaxed);
        run(&mut f, &mut r, &mut id, 20, frame, (fec, lose));
        COUNTING.store(false, Ordering::Relaxed);
        let n = ALLOCS.load(Ordering::Relaxed);
        assert_eq!(
            n, 0,
            "{bytes} B, fec {fec} %, lose 1/{lose}: {n} allocations in 20 frames"
        );
    }

    // The decoder on its own, over each of its methods: 1 and 2 missing shards, 5, then 30.
    let (data, parity, shard) = (85, 32, 1178);
    let mut frame: Vec<u8> = (0..(data + parity) * shard)
        .map(|i| (i * 31) as u8)
        .collect();
    let (d, p) = frame.split_at_mut(data * shard);
    let (d, p) = (d.chunks_exact(shard), p.chunks_exact_mut(shard));
    FecEncoder::new().encode(d, p, shard).unwrap();
    let mut decoder = FecDecoder::new();
    let mut received = frame.clone();
    let mut have = vec![true; data + parity];
    for counted in [false, true] {
        for missing in [1, 2, 5, 30] {
            received.copy_from_slice(&frame);
            have.fill(true);
            for i in (0..missing).map(|k| k * data / missing) {
                have[i] = false;
                received[i * shard..][..shard].fill(0);
            }
            ALLOCS.store(0, Ordering::Relaxed);
            COUNTING.store(counted, Ordering::Relaxed);
            let done = decoder.recover(&mut received, &have, data, shard);
            COUNTING.store(false, Ordering::Relaxed);
            done.unwrap();
            assert!(received[..data * shard] == frame[..data * shard]);
            let n = ALLOCS.load(Ordering::Relaxed);
            assert_eq!(n, 0, "{missing} missing shards: {n} allocations");
        }
    }
}
