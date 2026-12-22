//! Attempt 3a of issue #131 (docs/performance/attempts.md): the two copies `send_frame` makes of a
//! frame (into the fragmenter's buffer, then into the pooled `BytesMut`) against one copy straight
//! into the `BytesMut`, which has to zero its bytes first.
//!
//! `cargo run --release -p vetro-transport --example copy_bench`

use bytes::BytesMut;
use std::hint::black_box;
use std::time::Instant;

const HEADER: usize = 19;
const SHARD: usize = 1178;
const REPS: usize = 7;

/// Header and payload of every datagram, as `Fragmenter` writes them.
fn write(out: &mut [u8], frame: &[u8]) {
    let datagrams = out.as_chunks_mut::<{ HEADER + SHARD }>().0;
    for (i, (d, s)) in datagrams
        .iter_mut()
        .zip(frame.as_chunks::<SHARD>().0)
        .enumerate()
    {
        d[..HEADER].fill(i as u8);
        d[HEADER..].copy_from_slice(s);
    }
}

fn main() {
    for shards in [85usize, 849] {
        let frame: Vec<u8> = (0..shards * SHARD).map(|i| i as u8).collect();
        let n = shards * (HEADER + SHARD);
        let (mut first, mut pool) = (vec![0u8; n], BytesMut::new());
        let mut two = |frame: &[u8]| {
            write(&mut first, frame);
            pool.reserve(n);
            for d in first.as_chunks::<{ HEADER + SHARD }>().0 {
                pool.extend_from_slice(d);
            }
            black_box(pool.split().freeze());
        };
        let mut pool = BytesMut::new();
        let mut one = |frame: &[u8]| {
            pool.reserve(n);
            pool.resize(n, 0);
            write(&mut pool, frame);
            black_box(pool.split().freeze());
        };
        let median = |f: &mut dyn FnMut(&[u8])| {
            let mut t: Vec<f64> = (0..500)
                .map(|_| {
                    let t = Instant::now();
                    f(black_box(&frame));
                    t.elapsed().as_nanos() as f64 / 1000.0
                })
                .collect();
            t.sort_by(f64::total_cmp);
            t[t.len() / 2]
        };
        let (mut a, mut b): (Vec<f64>, Vec<f64>) = (0..REPS)
            .map(|_| (median(&mut two), median(&mut one)))
            .unzip();
        a.sort_by(f64::total_cmp);
        b.sort_by(f64::total_cmp);
        for (name, v) in [("two copies", a), ("zero, one copy", b)] {
            println!(
                "{:>7} B  {name:<15} {:>6.1} us ({:.1}-{:.1})",
                frame.len(),
                v[REPS / 2],
                v[0],
                v[REPS - 1]
            );
        }
    }
}
