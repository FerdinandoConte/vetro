//! The FEC attempts of issue #131, side by side on the same frames (docs/performance/attempts.md).
//!
//! Encode and recovery at the shapes of `fec_bench` plus the largest supported one, for:
//! - `library`: `reed-solomon-simd` as the reassembler and the fragmenter use it;
//! - the same code with less work (same bytes on the wire): `vetro_protocol::fec`, and prototypes of
//!   its transform and of a matrix product with GFNI;
//! - `gf8`: a GF(2^8) Cauchy code with nibble tables (AVX2) or GFNI. **Another wire format.** Frames
//!   of more than 256 shards are cut into interleaved blocks.
//!
//! ```text
//! cargo run --release -p vetro-protocol --example fec_attempts [-- cold]
//! ```
//! Each cell is the median over the repetitions, then the lowest and highest repetition (each one
//! a median over its frames). The candidates take turns inside a repetition, so a busy machine
//! hits all of them. `cold` walks 32 MiB before every frame, which is closer to one frame every
//! 8 ms. Every result is compared with the original frame. The prototypes use `unsafe` SIMD, so
//! they live here and not in the library, which forbids it.
#![allow(clippy::disallowed_types)] // the benchmark needs a clock; the library never does.
#![allow(clippy::incompatible_msrv)] // GFNI intrinsics need Rust 1.89: this example only.

#[cfg(not(target_arch = "x86_64"))]
fn main() {
    println!("the prototypes are written for x86-64");
}

#[cfg(target_arch = "x86_64")]
fn main() {
    bench::main();
}

#[cfg(target_arch = "x86_64")]
mod gf8 {
    //! GF(2^8) generalised Cauchy code. Row 0 is all ones, so one parity shard is the plain XOR.
    use std::arch::x86_64::*;

    pub struct Field {
        exp: [u8; 512],
        log: [u8; 256],
        /// Per factor: products of the low and of the high nibble.
        nibble: Vec<[[u8; 16]; 2]>,
        /// Per factor: its bit matrix for `vgf2p8affineqb`.
        affine: Vec<u64>,
    }

    impl Field {
        pub fn new() -> Self {
            let (mut exp, mut log) = ([0u8; 512], [0u8; 256]);
            let mut x = 1u32;
            for i in 0..255 {
                exp[i] = x as u8;
                exp[i + 255] = x as u8;
                log[x as usize] = i as u8;
                x <<= 1;
                if x > 255 {
                    x ^= 0x11D;
                }
            }
            let mut f = Self {
                exp,
                log,
                nibble: Vec::new(),
                affine: Vec::new(),
            };
            for c in 0..=255u8 {
                let row = |shift: u8| std::array::from_fn(|i| f.mul(c, (i as u8) << shift));
                f.nibble.push([row(0), row(4)]);
                f.affine.push(affine(|bit| f.mul(c, 1 << bit)));
            }
            f
        }

        pub fn mul(&self, a: u8, b: u8) -> u8 {
            if a == 0 || b == 0 {
                return 0;
            }
            self.exp[usize::from(self.log[usize::from(a)]) + usize::from(self.log[usize::from(b)])]
        }

        fn lg(&self, a: usize) -> i32 {
            i32::from(self.log[a])
        }

        fn ex(&self, l: i32) -> u8 {
            self.exp[l.rem_euclid(255) as usize]
        }

        /// Factor of data shard `i` in parity shard `j`, of `p` parity shards.
        pub fn factor(&self, p: usize, j: usize, i: usize) -> u8 {
            self.ex(self.lg(p + i) - self.lg(j ^ (p + i)))
        }

        /// Factors that rebuild data shard `y` from parity rows `rows` and the present data:
        /// `(rows, data)`. `lost` has as many entries as `rows`.
        pub fn rebuild(&self, p: usize, d: usize, rows: &[usize], lost: &[usize]) -> Vec<Vec<u8>> {
            // q is zero at every lost shard but y; its partial fractions over the rows give the
            // factors (Lagrange).
            let col = |i: usize| -> i32 {
                let zeros: i32 = lost
                    .iter()
                    .filter(|&&l| l != i)
                    .map(|l| self.lg((p + l) ^ (p + i)))
                    .sum();
                let poles: i32 = rows.iter().map(|r| self.lg(r ^ (p + i))).sum();
                self.lg(p + i) + zeros - poles
            };
            let row = |r: usize| -> i32 {
                let zeros: i32 = lost.iter().map(|l| self.lg((p + l) ^ r)).sum();
                let poles: i32 = rows
                    .iter()
                    .filter(|&&o| o != r)
                    .map(|o| self.lg(o ^ r))
                    .sum();
                zeros - poles
            };
            let cols: Vec<i32> = (0..d).map(col).collect();
            let rows_l: Vec<i32> = rows.iter().map(|&r| row(r)).collect();
            lost.iter()
                .map(|&y| {
                    let part = rows
                        .iter()
                        .zip(&rows_l)
                        .map(|(&r, l)| l - self.lg((p + y) ^ r) - cols[y]);
                    let data = (0..d).map(|i| {
                        if i == y {
                            0
                        } else {
                            cols[i] - self.lg((p + i) ^ (p + y)) - cols[y]
                        }
                    });
                    part.chain(data).map(|l| self.ex(l)).collect()
                })
                .collect()
        }
    }

    /// The matrix of a linear map on bytes given by the images of the 8 bits.
    pub fn affine(image: impl Fn(u8) -> u8) -> u64 {
        let mut m = [0u8; 8];
        for bit in 0..8 {
            let v = image(bit);
            for (out, row) in m.iter_mut().rev().enumerate() {
                *row |= (v >> out & 1) << bit;
            }
        }
        u64::from_le_bytes(m)
    }

    /// `out[j] = Σ factors[j][k] · src[k]`, every shard `len` (>= 32) bytes. Four sources at a time,
    /// so sources and outputs stay in the L1 cache.
    ///
    /// # Safety
    /// The CPU has AVX2, and GFNI with `GFNI`; every pointer is valid for `len` bytes; no output
    /// overlaps a source.
    #[target_feature(enable = "avx2,gfni")]
    pub unsafe fn matmul<const GFNI: bool>(
        f: &Field,
        src: &[*const u8],
        factors: &[Vec<u8>],
        out: &[*mut u8],
        len: usize,
    ) {
        let low = _mm256_set1_epi8(15);
        let whole = len / 32;
        for o in out {
            unsafe { o.write_bytes(0, len) };
        }
        for (first, four) in (0..).step_by(4).zip(src.chunks(4)) {
            for (r, o) in factors.iter().zip(out) {
                let c: [usize; 4] =
                    std::array::from_fn(|k| r.get(first + k).map_or(0, |c| usize::from(*c)));
                let m = c.map(|c| _mm256_set1_epi64x(f.affine[c] as i64));
                let n = c.map(|c| {
                    f.nibble[c].map(|t| unsafe {
                        _mm256_broadcastsi128_si256(_mm_loadu_si128(t.as_ptr().cast()))
                    })
                });
                let sum = |at: usize| {
                    let mut acc = _mm256_setzero_si256();
                    for (k, s) in four.iter().enumerate() {
                        let v = unsafe { _mm256_loadu_si256(s.add(at).cast()) };
                        let prod = if GFNI {
                            _mm256_gf2p8affine_epi64_epi8::<0>(v, m[k])
                        } else {
                            let l = _mm256_and_si256(v, low);
                            let h = _mm256_and_si256(_mm256_srli_epi64::<4>(v), low);
                            _mm256_xor_si256(
                                _mm256_shuffle_epi8(n[k][0], l),
                                _mm256_shuffle_epi8(n[k][1], h),
                            )
                        };
                        acc = _mm256_xor_si256(acc, prod);
                    }
                    acc
                };
                for v in 0..whole {
                    unsafe {
                        let p = o.add(v * 32).cast::<__m256i>();
                        _mm256_storeu_si256(
                            p,
                            _mm256_xor_si256(_mm256_loadu_si256(p), sum(v * 32)),
                        );
                    }
                }
                if !len.is_multiple_of(32) {
                    // The last vector overlaps the one before it; only its new bytes are added.
                    let mut last = [0u8; 32];
                    unsafe { _mm256_storeu_si256(last.as_mut_ptr().cast(), sum(len - 32)) };
                    for i in whole * 32..len {
                        unsafe { *o.add(i) ^= last[i + 32 - len] };
                    }
                }
            }
        }
    }

    /// The field, and the factors of the latest shape `(data, parity)` of a block.
    pub struct Code<const GFNI: bool>(pub Field, pub Vec<(usize, usize, Vec<Vec<u8>>)>);

    impl<const GFNI: bool> Code<GFNI> {
        /// Interleaved blocks of at most 256 shards.
        fn blocks(d: usize, p: usize) -> usize {
            (1..)
                .find(|b| d.div_ceil(*b) + p.div_ceil(*b) <= 256)
                .unwrap()
        }

        pub fn encode(&mut self, all: &mut [u8], d: usize, p: usize, s: usize) {
            assert!(all.len() == (d + p) * s && s >= 32);
            let b = Self::blocks(d, p);
            let base = all.as_mut_ptr();
            for k in 0..b {
                // SAFETY: shard indexes are below d + p; data and parity shards are disjoint.
                let src: Vec<*const u8> = (k..d)
                    .step_by(b)
                    .map(|i| unsafe { base.add(i * s) }.cast_const())
                    .collect();
                let out: Vec<*mut u8> = (k..p)
                    .step_by(b)
                    .map(|j| unsafe { base.add((d + j) * s) })
                    .collect();
                let shape = (src.len(), out.len());
                if !self.1.iter().any(|c| (c.0, c.1) == shape) {
                    let row = |j| (0..shape.0).map(|i| self.0.factor(shape.1, j, i)).collect();
                    self.1
                        .push((shape.0, shape.1, (0..shape.1).map(row).collect()));
                }
                let factors = &self.1.iter().find(|c| (c.0, c.1) == shape).unwrap().2;
                // SAFETY: as above; `main` checked the CPU features.
                unsafe { matmul::<GFNI>(&self.0, &src, factors, &out, s) };
            }
        }

        /// `false` if a block lost more shards than its own parity covers.
        pub fn recover(&self, all: &mut [u8], have: &[bool], d: usize, s: usize) -> bool {
            assert!(all.len() == have.len() * s && s >= 32);
            let p = have.len() - d;
            let b = Self::blocks(d, p);
            let base = all.as_mut_ptr();
            for k in 0..b {
                let lost: Vec<usize> = (k..d)
                    .step_by(b)
                    .enumerate()
                    .filter(|(_, i)| !have[*i])
                    .map(|(l, _)| l)
                    .collect();
                if lost.is_empty() {
                    continue;
                }
                let (bd, bp) = ((k..d).step_by(b).len(), (k..p).step_by(b).len());
                let rows: Vec<usize> = (0..bp)
                    .filter(|j| have[d + k + j * b])
                    .take(lost.len())
                    .collect();
                if rows.len() < lost.len() {
                    return false;
                }
                let mut factors = self.0.rebuild(bp, bd, &rows, &lost);
                // SAFETY: shard indexes are below d + p; lost shards are not among the sources.
                let mut src: Vec<*const u8> = rows
                    .iter()
                    .map(|j| unsafe { base.add((d + k + j * b) * s) }.cast_const())
                    .collect();
                let present: Vec<usize> = (0..bd).filter(|i| have[k + i * b]).collect();
                src.extend(
                    present
                        .iter()
                        .map(|i| unsafe { base.add((k + i * b) * s) }.cast_const()),
                );
                for r in &mut factors {
                    let kept: Vec<u8> = present.iter().map(|i| r[rows.len() + i]).collect();
                    r.truncate(rows.len());
                    r.extend(kept);
                }
                let out: Vec<*mut u8> = lost
                    .iter()
                    .map(|i| unsafe { base.add((k + i * b) * s) })
                    .collect();
                // SAFETY: as above; `main` checked the CPU features.
                unsafe { matmul::<GFNI>(&self.0, &src, &factors, &out, s) };
            }
            true
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod gf16 {
    //! The library's own code with other kernels: same parity bytes.
    use super::gf8::affine;
    use reed_solomon_simd::engine::tables::{self, Skew};
    use reed_solomon_simd::engine::{
        DefaultEngine, Engine, GF_MODULUS, GF_ORDER, GfElement, ShardsRefMut, utils,
    };
    use std::arch::x86_64::*;

    /// Low to low, high to low, low to high, high to high byte.
    pub type Matrix = [u64; 4];

    fn matrix(log_m: u16) -> Matrix {
        let t = tables::get_exp_log();
        let image = |bit: u8, from_high: bool| {
            tables::mul(1 << (bit + 8 * u8::from(from_high)), log_m, &t.exp, &t.log)
        };
        [
            affine(|b| image(b, false) as u8),
            affine(|b| image(b, true) as u8),
            affine(|b| (image(b, false) >> 8) as u8),
            affine(|b| (image(b, true) >> 8) as u8),
        ]
    }

    #[target_feature(enable = "avx2,gfni")]
    fn mul(lo: __m256i, hi: __m256i, m: &Matrix) -> (__m256i, __m256i) {
        let m = m.map(|q| _mm256_set1_epi64x(q as i64));
        (
            _mm256_xor_si256(
                _mm256_gf2p8affine_epi64_epi8::<0>(lo, m[0]),
                _mm256_gf2p8affine_epi64_epi8::<0>(hi, m[1]),
            ),
            _mm256_xor_si256(
                _mm256_gf2p8affine_epi64_epi8::<0>(lo, m[2]),
                _mm256_gf2p8affine_epi64_epi8::<0>(hi, m[3]),
            ),
        )
    }

    #[target_feature(enable = "avx2")]
    fn load(x: &[u8; 64]) -> (__m256i, __m256i) {
        let p = x.as_ptr().cast::<__m256i>();
        // SAFETY: `x` is 64 bytes.
        unsafe { (_mm256_loadu_si256(p), _mm256_loadu_si256(p.add(1))) }
    }

    #[target_feature(enable = "avx2")]
    fn store(x: &mut [u8; 64], (lo, hi): (__m256i, __m256i)) {
        let p = x.as_mut_ptr().cast::<__m256i>();
        // SAFETY: `x` is 64 bytes.
        unsafe {
            _mm256_storeu_si256(p, lo);
            _mm256_storeu_si256(p.add(1), hi);
        }
    }

    type V = (__m256i, __m256i);

    #[target_feature(enable = "avx2")]
    fn xor(a: V, b: V) -> V {
        (_mm256_xor_si256(a.0, b.0), _mm256_xor_si256(a.1, b.1))
    }

    /// The library's transforms with GFNI multiplications.
    pub struct GfniEngine {
        skew: &'static Skew,
        matrices: Vec<Matrix>,
    }

    impl GfniEngine {
        pub fn new() -> Self {
            Self {
                skew: tables::get_skew(),
                matrices: (0..=GF_MODULUS).map(matrix).collect(),
            }
        }

        #[target_feature(enable = "avx2,gfni")]
        fn layers<const INVERSE: bool>(
            &self,
            d: &mut ShardsRefMut,
            pos: usize,
            dist: usize,
            logs: [u16; 3],
        ) {
            let [l01, l23, l02] = logs;
            let step = |x: V, y: V, l: u16, m: &Matrix| {
                let add = |x: V, y: V| {
                    if l == GF_MODULUS {
                        x
                    } else {
                        xor(x, mul(y.0, y.1, m))
                    }
                };
                if INVERSE {
                    let y = xor(y, x);
                    (add(x, y), y)
                } else {
                    let x = add(x, y);
                    (x, xor(y, x))
                }
            };
            let m = |l: u16| &self.matrices[usize::from(l)];
            let (m01, m23, m02) = (m(l01), m(l23), m(l02));
            let (s0, s1, s2, s3) = d.dist4_mut(pos, dist);
            for (((a, b), c), e) in s0.iter_mut().zip(s1).zip(s2).zip(s3) {
                let (mut va, mut vb, mut vc, mut ve) = (load(a), load(b), load(c), load(e));
                if INVERSE {
                    (va, vb) = step(va, vb, l01, m01);
                    (vc, ve) = step(vc, ve, l23, m23);
                    (va, vc) = step(va, vc, l02, m02);
                    (vb, ve) = step(vb, ve, l02, m02);
                } else {
                    (va, vc) = step(va, vc, l02, m02);
                    (vb, ve) = step(vb, ve, l02, m02);
                    (va, vb) = step(va, vb, l01, m01);
                    (vc, ve) = step(vc, ve, l23, m23);
                }
                store(a, va);
                store(b, vb);
                store(c, vc);
                store(e, ve);
            }
        }

        #[target_feature(enable = "avx2,gfni")]
        fn layer<const INVERSE: bool>(
            &self,
            d: &mut ShardsRefMut,
            pos: usize,
            dist: usize,
            l: u16,
        ) {
            let m = &self.matrices[usize::from(l)];
            let (x, y) = d.dist2_mut(pos, dist);
            for (x, y) in x.iter_mut().zip(y) {
                let (mut vx, mut vy) = (load(x), load(y));
                if INVERSE {
                    vy = xor(vy, vx);
                }
                if l != GF_MODULUS {
                    vx = xor(vx, mul(vy.0, vy.1, m));
                }
                if !INVERSE {
                    vy = xor(vy, vx);
                }
                store(x, vx);
                store(y, vy);
            }
        }
    }

    impl Engine for GfniEngine {
        fn fft(
            &self,
            d: &mut ShardsRefMut,
            pos: usize,
            size: usize,
            truncated: usize,
            skew: usize,
        ) {
            let (mut dist4, mut dist) = (size, size >> 2);
            while dist != 0 {
                for r in (0..truncated).step_by(dist4) {
                    let b = r + dist + skew - 1;
                    let logs = [self.skew[b], self.skew[b + dist * 2], self.skew[b + dist]];
                    for i in r..r + dist {
                        // SAFETY: `main` checked the CPU features.
                        unsafe { self.layers::<false>(d, pos + i, dist, logs) };
                    }
                }
                dist4 = dist;
                dist >>= 2;
            }
            if dist4 == 2 {
                for r in (0..truncated).step_by(2) {
                    // SAFETY: as above.
                    unsafe { self.layer::<false>(d, pos + r, 1, self.skew[r + skew]) };
                }
            }
        }

        fn ifft(
            &self,
            d: &mut ShardsRefMut,
            pos: usize,
            size: usize,
            truncated: usize,
            skew: usize,
        ) {
            let (mut dist, mut dist4) = (1, 4);
            while dist4 <= size {
                for r in (0..truncated).step_by(dist4) {
                    let b = r + dist + skew - 1;
                    let logs = [self.skew[b], self.skew[b + dist * 2], self.skew[b + dist]];
                    for i in r..r + dist {
                        // SAFETY: `main` checked the CPU features.
                        unsafe { self.layers::<true>(d, pos + i, dist, logs) };
                    }
                }
                dist = dist4;
                dist4 <<= 2;
            }
            if dist < size {
                for i in 0..dist {
                    // SAFETY: as above.
                    unsafe { self.layer::<true>(d, pos + i, dist, self.skew[dist + skew - 1]) };
                }
            }
        }

        fn mul(&self, x: &mut [[u8; 64]], log_m: GfElement) {
            #[target_feature(enable = "avx2,gfni")]
            fn go(x: &mut [[u8; 64]], m: &Matrix) {
                for c in x {
                    let v = load(c);
                    store(c, mul(v.0, v.1, m));
                }
            }
            // SAFETY: `main` checked the CPU features.
            unsafe { go(x, &self.matrices[usize::from(log_m)]) };
        }

        fn eval_poly(erasures: &mut [GfElement; GF_ORDER], truncated: usize) {
            DefaultEngine::eval_poly(erasures, truncated);
        }
    }

    /// The library's shard layout: a last block under 64 bytes is split in the middle.
    fn load_shard(dst: &mut [[u8; 64]], shard: &[u8]) {
        let whole = shard.len() / 64;
        let (body, tail) = shard.split_at(whole * 64);
        dst[..whole].as_flattened_mut().copy_from_slice(body);
        if let Some(last) = dst.get_mut(whole) {
            let half = tail.len() / 2;
            last[..half].copy_from_slice(&tail[..half]);
            last[32..32 + half].copy_from_slice(&tail[half..]);
        }
    }

    fn store_shard(src: &[[u8; 64]], shard: &mut [u8]) {
        let whole = shard.len() / 64;
        let (body, tail) = shard.split_at_mut(whole * 64);
        body.copy_from_slice(src[..whole].as_flattened());
        if let Some(last) = src.get(whole) {
            let half = tail.len() / 2;
            tail[..half].copy_from_slice(&last[..half]);
            tail[half..].copy_from_slice(&last[32..32 + half]);
        }
    }

    /// The library's high-rate encoder, one chunk of data at a time instead of the whole frame in
    /// its work space: about `2 m` shards of memory for `m` parity shards.
    pub struct Streamed<E: Engine> {
        pub engine: E,
        pub work: Vec<[u8; 64]>,
    }

    impl<E: Engine> Streamed<E> {
        pub fn encode(&mut self, all: &mut [u8], d: usize, p: usize, s: usize) {
            let m = p.next_power_of_two();
            assert!(d.next_power_of_two() > m, "high rate only");
            let blocks = s.div_ceil(64);
            self.work.resize(2 * m * blocks, [0; 64]);
            let (acc, tmp) = self.work.split_at_mut(m * blocks);
            let (data, parity) = all.split_at_mut(d * s);
            for (c, chunk) in data.chunks(m * s).enumerate() {
                // The first chunk goes straight to the accumulator.
                let into = if c == 0 { &mut *acc } else { &mut *tmp };
                let n = chunk.len() / s;
                for (t, shard) in into.chunks_exact_mut(blocks).zip(chunk.chunks_exact(s)) {
                    if let Some(last) = t.last_mut() {
                        *last = [0; 64];
                    }
                    load_shard(t, shard);
                }
                into[n * blocks..].fill([0; 64]);
                self.engine.ifft(
                    &mut ShardsRefMut::new(m, blocks, into),
                    0,
                    m,
                    n,
                    (c + 1) * m,
                );
                if c > 0 {
                    utils::xor(acc, tmp);
                }
            }
            self.engine
                .fft(&mut ShardsRefMut::new(m, blocks, acc), 0, m, p, 0);
            for (a, out) in acc.chunks_exact(blocks).zip(parity.chunks_exact_mut(s)) {
                store_shard(a, out);
            }
        }
    }

    /// Parity as a matrix product: `m`'s factors are made once and kept.
    pub struct MatrixEncoder {
        m: usize,
        /// `factors[j][i]`.
        factors: Vec<Vec<Matrix>>,
        tails: Vec<[u8; 64]>,
    }

    impl MatrixEncoder {
        pub const MAX_DATA: usize = 1024;
        pub fn new() -> Self {
            Self {
                m: 0,
                factors: Vec::new(),
                tails: Vec::new(),
            }
        }

        /// log of data shard `i`'s factor in parity shard `j`: `Π (y - r) / (y - j)` over the
        /// parity positions `r`, divided by the same product at `j`.
        fn prepare(&mut self, m: usize) {
            let log = &tables::get_exp_log().log;
            let sum =
                |it: &mut dyn Iterator<Item = usize>| it.map(|x| u64::from(log[x])).sum::<u64>();
            let at_parity = sum(&mut (1..m));
            self.factors = (0..m)
                .map(|j| {
                    (0..Self::MAX_DATA)
                        .map(|i| {
                            let y = m + i;
                            let top = sum(&mut (0..m).filter(|&r| r != j).map(|r| y ^ r));
                            matrix(((top + (1 << 20) * 65_535 - at_parity) % 65_535) as u16)
                        })
                        .collect()
                })
                .collect();
            self.m = m;
        }

        pub fn encode(&mut self, all: &mut [u8], d: usize, p: usize, s: usize) {
            let m = p.next_power_of_two();
            assert!(d.next_power_of_two() > m && d <= Self::MAX_DATA && !s.is_multiple_of(64));
            if self.m != m {
                self.prepare(m);
            }
            let (data, parity) = all.split_at_mut(d * s);
            self.tails.clear();
            for shard in data.chunks_exact(s) {
                let mut t = [[0; 64]];
                load_shard(&mut t, &shard[s / 64 * 64..]);
                self.tails.push(t[0]);
            }
            // SAFETY: `main` checked the CPU features.
            unsafe { product(&self.factors[..p], data, &self.tails, parity, s) };
        }
    }

    #[target_feature(enable = "avx2,gfni")]
    fn product(
        factors: &[Vec<Matrix>],
        data: &[u8],
        tails: &[[u8; 64]],
        parity: &mut [u8],
        s: usize,
    ) {
        let whole = s / 64;
        for (rows, outs) in factors.chunks(3).zip(parity.chunks_mut(3 * s)) {
            for block in 0..=whole {
                let mut acc = [(_mm256_setzero_si256(), _mm256_setzero_si256()); 3];
                for (i, (shard, tail)) in data.chunks_exact(s).zip(tails).enumerate() {
                    let v = if block < whole {
                        load(shard[block * 64..].first_chunk().unwrap())
                    } else {
                        load(tail)
                    };
                    for (a, r) in acc.iter_mut().zip(rows) {
                        *a = xor(*a, mul(v.0, v.1, &r[i]));
                    }
                }
                for (a, out) in acc.iter().zip(outs.chunks_exact_mut(s)) {
                    let mut b = [0; 64];
                    store(&mut b, *a);
                    if block < whole {
                        out[block * 64..][..64].copy_from_slice(&b);
                    } else {
                        store_shard(&[b], &mut out[whole * 64..]);
                    }
                }
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
mod bench {
    use super::{gf8, gf16};
    use reed_solomon_simd::{ReedSolomonDecoder, ReedSolomonEncoder};
    use std::hint::black_box;
    use std::time::Instant;
    use vetro_protocol::fec::{FecDecoder, FecEncoder, Method};

    const REPS: usize = 7;
    const SHARD: usize = 1178; // MTU 1200 less the header, as in fec_bench

    type Encode<'a> = Box<dyn FnMut(&mut [u8], usize, usize) + 'a>;
    /// `false`: this code cannot recover the loss.
    type Recover<'a> = Box<dyn FnMut(&mut [u8], &[bool], usize) -> bool + 'a>;

    fn library_encode(enc: &mut Option<ReedSolomonEncoder>, all: &mut [u8], d: usize, p: usize) {
        let e = match enc {
            Some(e) => {
                e.reset(d, p, SHARD).unwrap();
                e
            }
            None => enc.insert(ReedSolomonEncoder::new(d, p, SHARD).unwrap()),
        };
        let (data, parity) = all.split_at_mut(d * SHARD);
        for s in data.as_chunks::<SHARD>().0 {
            e.add_original_shard(s).unwrap();
        }
        for (r, out) in e
            .encode()
            .unwrap()
            .recovery_iter()
            .zip(parity.as_chunks_mut::<SHARD>().0)
        {
            out.copy_from_slice(r);
        }
    }

    fn library_recover(
        dec: &mut Option<ReedSolomonDecoder>,
        all: &mut [u8],
        have: &[bool],
        d: usize,
    ) -> bool {
        let p = have.len() - d;
        let e = match dec {
            Some(e) => {
                e.reset(d, p, SHARD).unwrap();
                e
            }
            None => dec.insert(ReedSolomonDecoder::new(d, p, SHARD).unwrap()),
        };
        for (i, s) in all
            .as_chunks::<SHARD>()
            .0
            .iter()
            .enumerate()
            .filter(|(i, _)| have[*i])
        {
            if i < d {
                e.add_original_shard(i, s).unwrap();
            } else {
                e.add_recovery_shard(i - d, s).unwrap();
            }
        }
        for (i, s) in e.decode().unwrap().restored_original_iter() {
            all[i * SHARD..][..SHARD].copy_from_slice(s);
        }
        true
    }

    struct Cold(Option<Vec<u64>>);

    impl Cold {
        fn evict(&mut self) {
            if let Some(v) = &mut self.0 {
                v.iter_mut().step_by(8).for_each(|x| *x += 1);
                black_box(&v[0]);
            }
        }
    }

    fn median(v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    }

    fn print(rows: Vec<(&str, Vec<f64>)>) {
        for (name, mut reps) in rows {
            let m = median(&mut reps);
            println!(
                "  {name:<28} {m:>8.1} us  ({:.1}-{:.1})",
                reps[0],
                reps[REPS - 1]
            );
        }
    }

    pub fn main() {
        let gfni = is_x86_feature_detected!("gfni") && is_x86_feature_detected!("avx2");
        assert!(gfni, "the prototypes need AVX2 and GFNI");
        let mut cold = Cold(
            std::env::args()
                .any(|a| a == "cold")
                .then(|| vec![0; 4 << 20]),
        );
        println!(
            "{REPS} repetitions, shard {SHARD} B, {}",
            if cold.0.is_some() {
                "cold caches"
            } else {
                "hot caches"
            }
        );

        let (mut nibble, mut affine) = (
            gf8::Code::<false>(gf8::Field::new(), Vec::new()),
            gf8::Code::<true>(gf8::Field::new(), Vec::new()),
        );
        let mut lib_enc = None;
        let mut ours = FecEncoder::new();
        let mut streamed_gfni = gf16::Streamed {
            engine: gf16::GfniEngine::new(),
            work: Vec::new(),
        };
        let mut matrix = gf16::MatrixEncoder::new();

        // (name, data, parity): 100 KB and 1 MB frames at 10 and 25 %, then the largest frame.
        let shapes = [
            ("30 KB 5%", 26, 2),
            ("100 KB 5%", 85, 5),
            ("100 KB 10%", 85, 9),
            ("100 KB 25%", 85, 22),
            ("1 MB 10%", 849, 85),
            ("1 MB 25%", 849, 213),
            ("largest", 7121 - 255, 255),
        ];
        for (name, d, p) in shapes {
            let mut all: Vec<u8> = (0..(d + p) * SHARD)
                .map(|i| (i * 31 + i / 253) as u8)
                .collect();
            let frames = match d {
                _ if cold.0.is_some() => 9,
                0..100 => 200,
                100..1000 => 40,
                _ => 5,
            };
            println!("encode {name}: {d} data + {p} parity");
            library_encode(&mut lib_enc, &mut all, d, p);
            let want = all[d * SHARD..].to_vec();
            {
                let mut c: Vec<(&str, bool, Encode)> = vec![
                    (
                        "library",
                        true,
                        Box::new(|a, d, p| library_encode(&mut lib_enc, a, d, p)),
                    ),
                    (
                        "streamed (FecEncoder)",
                        true,
                        Box::new(|a, d, _| {
                            let (data, parity) = a.split_at_mut(d * SHARD);
                            ours.encode(
                                data.as_chunks::<SHARD>().0.iter().map(|s| &s[..]),
                                parity
                                    .as_chunks_mut::<SHARD>()
                                    .0
                                    .iter_mut()
                                    .map(|s| &mut s[..]),
                                SHARD,
                            )
                            .unwrap();
                        }),
                    ),
                    (
                        "streamed gfni",
                        true,
                        Box::new(|a, d, p| streamed_gfni.encode(a, d, p, SHARD)),
                    ),
                    (
                        "gf8 nibble (wire)",
                        false,
                        Box::new(|a, d, p| nibble.encode(a, d, p, SHARD)),
                    ),
                    (
                        "gf8 gfni (wire)",
                        false,
                        Box::new(|a, d, p| affine.encode(a, d, p, SHARD)),
                    ),
                ];
                if d < 100 {
                    c.push((
                        "matrix gfni",
                        true,
                        Box::new(|a, d, p| matrix.encode(a, d, p, SHARD)),
                    ));
                }
                let mut rows: Vec<(&str, Vec<f64>)> = c.iter().map(|x| (x.0, Vec::new())).collect();
                for _ in 0..REPS {
                    for ((name, same, f), row) in c.iter_mut().zip(&mut rows) {
                        let mut t: Vec<f64> = (0..frames)
                            .map(|_| {
                                cold.evict();
                                let t = Instant::now();
                                f(black_box(&mut all), d, p);
                                t.elapsed().as_nanos() as f64 / 1000.0
                            })
                            .collect();
                        assert!(
                            !*same || all[d * SHARD..] == want[..],
                            "{name}: other parity"
                        );
                        row.1.push(median(&mut t));
                    }
                }
                print(rows);
            }

            // Missing data shards, spread over the frame; all parity arrived.
            all[d * SHARD..].copy_from_slice(&want);
            let same_code = all.clone();
            affine.encode(&mut all, d, p, SHARD);
            let other_code = all.clone();
            let some = [1, 2, 3, 4, 5, 8, 16, 32, 42, 64, 85, 128, 213, 255];
            for missing in some.into_iter().filter(|m| *m <= p) {
                let mut have = vec![true; d + p];
                (0..missing).for_each(|k| have[k * d / missing] = false);
                println!("recover {name}: {missing} of {d} data missing");
                let mut lib_dec = None;
                let ours = |method: Method| -> Recover {
                    let mut dec = FecDecoder::new();
                    Box::new(move |a, h, d| dec.recover_with(method, a, h, d, SHARD).is_ok())
                };
                let mut chosen = FecDecoder::new();
                let mut c: Vec<(&str, bool, Recover)> = vec![
                    (
                        "library",
                        true,
                        Box::new(|a, h, d| library_recover(&mut lib_dec, a, h, d)),
                    ),
                    ("transform, short locator", true, ours(Method::Transform)),
                    ("syndrome", true, ours(Method::Syndrome)),
                    (
                        "chosen by FecDecoder",
                        true,
                        Box::new(|a, h, d| chosen.recover(a, h, d, SHARD).is_ok()),
                    ),
                    (
                        "gf8 nibble (wire)",
                        false,
                        Box::new(|a, h, d| nibble.recover(a, h, d, SHARD)),
                    ),
                    (
                        "gf8 gfni (wire)",
                        false,
                        Box::new(|a, h, d| affine.recover(a, h, d, SHARD)),
                    ),
                ];
                if missing <= 8 {
                    c.insert(2, ("direct", true, ours(Method::Direct)));
                }
                let mut rows: Vec<(&str, Vec<f64>)> = c.iter().map(|x| (x.0, Vec::new())).collect();
                for _ in 0..REPS {
                    for ((name, same, f), row) in c.iter_mut().zip(&mut rows) {
                        let good = if *same { &same_code } else { &other_code };
                        let mut t: Vec<f64> = (0..frames)
                            .map(|_| {
                                all.copy_from_slice(good);
                                for (s, _) in all
                                    .as_chunks_mut::<SHARD>()
                                    .0
                                    .iter_mut()
                                    .zip(&have)
                                    .filter(|(_, h)| !**h)
                                {
                                    s.fill(0xEE);
                                }
                                cold.evict();
                                let t = Instant::now();
                                let done = f(black_box(&mut all), &have, d);
                                let us = t.elapsed().as_nanos() as f64 / 1000.0;
                                if !done {
                                    return f64::NAN; // more losses in one block than its parity
                                }
                                assert!(
                                    all[..d * SHARD] == good[..d * SHARD],
                                    "{name}: wrong data"
                                );
                                us
                            })
                            .collect();
                        row.1.push(median(&mut t));
                    }
                }
                print(rows);
            }
        }
    }
}
