//! Faster recovery with the Reed–Solomon code of `reed-solomon-simd`: the same code, so the same
//! bytes on the wire (docs/performance/attempts.md has the numbers).
//!
//! The library is built for up to 65 536 shards and pays for that on every decode: it evaluates the
//! error locator over the whole field. A Vetro frame has far fewer shards, so [`FecDecoder`]
//! evaluates it only over the positions the frame uses, and with few shards missing it computes
//! each one directly instead of transforming the whole frame.
//!
//! Positions (the library's *high rate* layout): parity shard `j` sits at field element `j`, data
//! shard `i` at `m + i`, where `m` is the parity count rounded up to a power of two. Any `m` erased
//! positions can be rebuilt from the others.

use reed_solomon_simd::engine::{
    DefaultEngine, Engine, GF_MODULUS, GF_ORDER, GfElement, ShardsRefMut, tables, utils,
};
use reed_solomon_simd::rate::{DefaultRateDecoder, RateDecoder};
use reed_solomon_simd::{Error, ReedSolomonEncoder};

/// Up to this many missing shards are summed straight from the received ones; above it, encoding what
/// arrived and solving for the missing ones is faster (measured, docs/performance/attempts.md).
const DIRECT_MAX_MISSING: usize = 2;

/// Solving costs `missing²` shard operations and the transform a few per position, so the first is
/// used up to this ratio of the two (measured, same page).
const SYNDROME_MAX_PER_POSITION: usize = 3;

/// Positions one frame can use: 256 (parity, rounded up) + `MAX_FRAGMENTS`, to a power of two.
const MAX_POSITIONS: usize = 16_384;

/// `a + b` modulo 65 535 (0 and 65 535 are the same exponent).
fn add(a: GfElement, b: GfElement) -> GfElement {
    let (s, carry) = a.overflowing_add(b);
    s + GfElement::from(carry)
}

/// `a - b` modulo 65 535.
fn sub(a: GfElement, b: GfElement) -> GfElement {
    let (s, borrow) = a.overflowing_sub(b);
    s.wrapping_sub(GfElement::from(borrow))
}

/// In-place Walsh–Hadamard transform modulo 65 535; `v.len()` is a power of two.
fn fwht(v: &mut [GfElement]) {
    let mut half = 1;
    while half < v.len() {
        for block in v.chunks_exact_mut(2 * half) {
            let (lo, hi) = block.split_at_mut(half);
            for (a, b) in lo.iter_mut().zip(hi) {
                (*a, *b) = (add(*a, *b), sub(*a, *b));
            }
        }
        half *= 2;
    }
}

/// `v[x]` becomes `Σ v[y] · log(x ^ y)` over `y ≠ x`: an XOR convolution over the first `v.len()`
/// field elements only, which are closed under XOR (`v.len()` is a power of two). `scratch` has the
/// same length and is overwritten.
fn log_convolution(v: &mut [GfElement], scratch: &mut [GfElement]) {
    scratch.copy_from_slice(&tables::get_exp_log().log[..v.len()]);
    scratch[0] = 0;
    fwht(scratch);
    fwht(v);
    // Two transforms multiply by the length n = 2^k; its inverse modulo 2^16 - 1 is 2^(16 - k).
    let unscale = 16 - v.len().trailing_zeros();
    for (a, b) in v.iter_mut().zip(scratch) {
        let product = (u64::from(*a) * u64::from(*b)) << unscale;
        *a = (product % u64::from(GF_MODULUS)) as GfElement;
    }
    fwht(v);
}

/// The library's default engine, with the error locator evaluated only where a frame has shards.
struct FrameEngine(DefaultEngine);

impl Engine for FrameEngine {
    fn fft(&self, d: &mut ShardsRefMut, pos: usize, size: usize, truncated: usize, skew: usize) {
        self.0.fft(d, pos, size, truncated, skew);
    }

    fn ifft(&self, d: &mut ShardsRefMut, pos: usize, size: usize, truncated: usize, skew: usize) {
        self.0.ifft(d, pos, size, truncated, skew);
    }

    fn mul(&self, x: &mut [[u8; 64]], log_m: GfElement) {
        self.0.mul(x, log_m);
    }

    /// The decoder reads the result only at the frame's positions, which come first. After them
    /// it marks either nothing as erased (high rate) or everything (low rate).
    fn eval_poly(erasures: &mut [GfElement; GF_ORDER], truncated_size: usize) {
        let erased_after = truncated_size == GF_ORDER;
        let used = if erased_after {
            erasures.iter().rposition(|&e| e == 0).map_or(0, |i| i + 1)
        } else {
            truncated_size
        };
        let n = used.next_power_of_two();
        if n > MAX_POSITIONS {
            return DefaultEngine::eval_poly(erasures, truncated_size);
        }
        let v = &mut erasures[..n];
        if erased_after {
            // The logs of all non-zero elements add up to 0, so the sum over the erased positions
            // is minus the sum over the others, which are all below `n`.
            v.iter_mut().for_each(|e| *e = 1 - *e);
        }
        log_convolution(v, &mut [0; MAX_POSITIONS][..n]);
        if erased_after {
            v.iter_mut().for_each(|e| *e = GF_MODULUS - *e);
        }
    }
}

/// Whether `reed-solomon-simd` lays the shards out as the module says, which every shape with at
/// most half as much parity as data does (`use_high_rate` in its `rate_default.rs`). Checked
/// against its encoder by the tests.
fn high_rate(data: usize, parity: usize) -> bool {
    let (d, p) = (data.next_power_of_two(), parity.next_power_of_two());
    d > p || d == p && data <= parity
}

/// The library's high-rate encoder, one chunk of `m` data shards at a time: it works on `2 m`
/// shards of memory instead of the whole frame.
#[derive(Default)]
struct Streamed {
    engine: DefaultEngine,
    /// `m` parity shards, then the chunk being added.
    work: Vec<[u8; 64]>,
}

impl Streamed {
    /// The first `parity` parity shards of `data`, in the library's layout ([`xor_shard`]).
    /// A `None` shard counts as zeros.
    fn encode<'a>(
        &mut self,
        data: impl ExactSizeIterator<Item = Option<&'a [u8]>>,
        m: usize,
        parity: usize,
        shard_bytes: usize,
    ) -> core::slice::ChunksExact<'_, [u8; 64]> {
        let blocks = shard_bytes.div_ceil(64);
        self.work.resize(2 * m * blocks, [0; 64]);
        let (acc, chunk) = self.work.split_at_mut(m * blocks);
        let count = data.len();
        let mut data = data;
        for start in (0..count).step_by(m) {
            // The first chunk is transformed in place.
            let into = if start == 0 { &mut *acc } else { &mut *chunk };
            let n = m.min(count - start);
            let (used, rest) = into.split_at_mut(n * blocks);
            for (dst, shard) in used.chunks_exact_mut(blocks).zip(&mut data) {
                match shard {
                    Some(s) => read_shard(dst, s),
                    None => dst.fill([0; 64]),
                }
            }
            rest.fill([0; 64]);
            let mut shards = ShardsRefMut::new(m, blocks, into);
            self.engine.ifft(&mut shards, 0, m, n, start + m);
            if start > 0 {
                utils::xor(acc, chunk);
            }
        }
        let mut shards = ShardsRefMut::new(m, blocks, acc);
        self.engine.fft(&mut shards, 0, m, parity, 0);
        self.work[..parity * blocks].chunks_exact(blocks)
    }
}

/// Computes the parity of a frame. Keep one per session: its work space grows to the largest frame
/// once and is reused.
#[derive(Default)]
pub struct FecEncoder {
    streamed: Streamed,
    /// For the shapes [`Streamed`] does not cover.
    library: Option<ReedSolomonEncoder>,
}

impl FecEncoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes the parity shards of `data` to `parity`: as many as the latter has. All shards are
    /// `shard_bytes` long (even).
    pub fn encode<'a, 'b>(
        &mut self,
        data: impl ExactSizeIterator<Item = &'a [u8]>,
        parity: impl ExactSizeIterator<Item = &'b mut [u8]>,
        shard_bytes: usize,
    ) -> Result<(), Error> {
        let (d, p) = (data.len(), parity.len());
        if high_rate(d, p) {
            let m = p.next_power_of_two();
            let made = self.streamed.encode(data.map(Some), m, p, shard_bytes);
            made.zip(parity).for_each(|(a, out)| write_shard(a, out));
            return Ok(());
        }
        let enc = match &mut self.library {
            Some(e) => {
                e.reset(d, p, shard_bytes)?;
                e
            }
            None => self
                .library
                .insert(ReedSolomonEncoder::new(d, p, shard_bytes)?),
        };
        for s in data {
            enc.add_original_shard(s)?;
        }
        let made = enc.encode()?;
        made.recovery_iter()
            .zip(parity)
            .for_each(|(a, out)| out.copy_from_slice(a));
        Ok(())
    }
}

/// How [`FecDecoder`] rebuilds a frame; the benchmark and the tests compare them.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Each missing shard as a sum over all the received ones.
    Direct,
    /// Encode the received data, compare with the received parity, solve for the missing shards.
    Syndrome,
    /// The library's decoder with the short error locator.
    Transform,
}

/// Rebuilds lost data shards. Keep one per session: its work space grows to the largest frame once
/// and is reused.
#[derive(Default)]
pub struct FecDecoder {
    transform: Option<DefaultRateDecoder<FrameEngine>>,
    streamed: Streamed,
    /// Error locator per position, and the work space of its transform.
    locator: Vec<GfElement>,
    scratch: Vec<GfElement>,
    /// The shard being rebuilt.
    acc: Vec<[u8; 64]>,
}

impl FecDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds in place the missing data shards of a frame. `shards` holds `have.len()` shards of
    /// `shard_bytes` each (even), the first `data` of them data and the rest parity; `have` says
    /// which arrived. The parity shards are left with undefined content.
    ///
    /// # Panics
    ///
    /// If `shards` is shorter than `have.len() * shard_bytes`, or `have` shorter than `data`.
    pub fn recover(
        &mut self,
        shards: &mut [u8],
        have: &[bool],
        data: usize,
        shard_bytes: usize,
    ) -> Result<(), Error> {
        let missing = have[..data].iter().filter(|h| !**h).count();
        let m = (have.len() - data).next_power_of_two();
        let positions = (m + data).next_power_of_two();
        let method = if missing <= DIRECT_MAX_MISSING {
            Method::Direct
        } else if missing * missing <= SYNDROME_MAX_PER_POSITION * positions {
            Method::Syndrome
        } else {
            Method::Transform
        };
        self.recover_with(method, shards, have, data, shard_bytes)
    }

    /// [`Self::recover`] by a given method, for the benchmark and the tests. Only the transform
    /// covers every shape and reports too few shards, so the others give way to it.
    #[doc(hidden)]
    pub fn recover_with(
        &mut self,
        method: Method,
        shards: &mut [u8],
        have: &[bool],
        data: usize,
        shard_bytes: usize,
    ) -> Result<(), Error> {
        let parity = have.len() - data;
        let missing = have[..data].iter().filter(|h| !**h).count();
        let received_parity = have[data..].iter().filter(|h| **h).count();
        if missing == 0 {
            return Ok(());
        }
        if method == Method::Transform || !high_rate(data, parity) || missing > received_parity {
            return self.transform(shards, have, data, shard_bytes);
        }
        self.solve(method, shards, have, data, shard_bytes, missing);
        Ok(())
    }

    /// Every missing shard `y` is a sum over the received ones, `Σ shard[x] · q(x) / q(y)`, where
    /// `q` is the polynomial that is zero at every erased position but `y`. With the received
    /// data's share taken out of the parity first, only the parity terms are left.
    fn solve(
        &mut self,
        method: Method,
        shards: &mut [u8],
        have: &[bool],
        data: usize,
        shard_bytes: usize,
        missing: usize,
    ) {
        let m = (have.len() - data).next_power_of_two();
        let n = (m + data).next_power_of_two();
        // Exactly `m` positions count as erased: the missing data, and all parity but the first
        // `missing` shards that arrived.
        self.locator.clear();
        self.locator.resize(n, 0);
        self.locator[..m].fill(1);
        let used_parity = || {
            (0..have.len() - data)
                .filter(|&j| have[data + j])
                .take(missing)
        };
        used_parity().for_each(|j| self.locator[j] = 0);
        for (e, h) in self.locator[m..].iter_mut().zip(&have[..data]) {
            *e = GfElement::from(!h);
        }
        self.scratch.resize(n, 0);
        log_convolution(&mut self.locator, &mut self.scratch);

        let mut summed_data = data;
        if method == Method::Syndrome {
            let (d, p) = shards.split_at_mut(data * shard_bytes);
            let received = d.chunks_exact(shard_bytes).zip(have);
            let received = received.map(|(s, h)| h.then_some(s));
            let last = used_parity().last().map_or(0, |j| j + 1);
            let made = self.streamed.encode(received, m, last, shard_bytes);
            for ((a, s), _) in made
                .zip(p.chunks_exact_mut(shard_bytes))
                .zip(&have[data..])
                .filter(|(_, h)| **h)
            {
                self.acc.resize(a.len(), [0; 64]);
                self.acc.copy_from_slice(a);
                xor_shard(&mut self.acc, s);
                write_shard(&self.acc, s);
            }
            summed_data = 0;
        }

        let log = &tables::get_exp_log().log;
        self.acc.resize(shard_bytes.div_ceil(64), [0; 64]);
        for lost in (0..data).filter(|&i| !have[i]) {
            let y = m + lost;
            self.acc.fill([0; 64]);
            // Horner's rule on the factors: one in-place multiplication per shard.
            let mut exponent = 0;
            let terms = used_parity()
                .map(|j| (j, data + j))
                .chain((0..summed_data).filter(|&i| have[i]).map(|i| (m + i, i)));
            for (x, k) in terms {
                let next = sub(self.locator[x], log[x ^ y]);
                self.scale(sub(exponent, next));
                xor_shard(&mut self.acc, &shards[k * shard_bytes..][..shard_bytes]);
                exponent = next;
            }
            self.scale(sub(exponent, self.locator[y]));
            write_shard(&self.acc, &mut shards[lost * shard_bytes..][..shard_bytes]);
        }
    }

    fn scale(&mut self, log_m: GfElement) {
        // A single parity shard is the XOR of the data: every factor is 1.
        if !log_m.is_multiple_of(GF_MODULUS) {
            self.streamed.engine.mul(&mut self.acc, log_m);
        }
    }

    fn transform(
        &mut self,
        shards: &mut [u8],
        have: &[bool],
        data: usize,
        shard_bytes: usize,
    ) -> Result<(), Error> {
        let parity = have.len() - data;
        let dec = match &mut self.transform {
            Some(d) => {
                d.reset(data, parity, shard_bytes)?;
                d
            }
            None => self.transform.insert(DefaultRateDecoder::new(
                data,
                parity,
                shard_bytes,
                FrameEngine(DefaultEngine::new()),
                None,
            )?),
        };
        for (i, _) in have.iter().enumerate().filter(|(_, h)| **h) {
            let s = &shards[i * shard_bytes..][..shard_bytes];
            if i < data {
                dec.add_original_shard(i, s)?;
            } else {
                dec.add_recovery_shard(i - data, s)?;
            }
        }
        for (i, s) in dec.decode()?.restored_original_iter() {
            shards[i * shard_bytes..][..shard_bytes].copy_from_slice(s);
        }
        Ok(())
    }
}

/// Copies `shard` into blocks of the library's layout (see [`xor_shard`]).
fn read_shard(dst: &mut [[u8; 64]], shard: &[u8]) {
    let (whole, tail) = shard.split_at(shard.len() / 64 * 64);
    dst.as_flattened_mut()[..whole.len()].copy_from_slice(whole);
    if let Some(last) = dst.get_mut(whole.len() / 64) {
        let (lo, hi) = tail.split_at(tail.len() / 2);
        *last = [0; 64];
        last[..lo.len()].copy_from_slice(lo);
        last[32..32 + hi.len()].copy_from_slice(hi);
    }
}

/// `acc ^= shard`. Each 64-byte block is the low bytes of 32 symbols, then their high bytes; a
/// shorter last block is split in the middle (the library's layout, its `algorithm.md`).
fn xor_shard(acc: &mut [[u8; 64]], shard: &[u8]) {
    let xor = |a: &mut [u8], b: &[u8]| a.iter_mut().zip(b).for_each(|(a, b)| *a ^= b);
    let (whole, tail) = shard.split_at(shard.len() / 64 * 64);
    xor(&mut acc.as_flattened_mut()[..whole.len()], whole);
    if let Some(last) = acc.get_mut(whole.len() / 64) {
        let (lo, hi) = tail.split_at(tail.len() / 2);
        xor(&mut last[..lo.len()], lo);
        xor(&mut last[32..32 + hi.len()], hi);
    }
}

/// Writes `acc` back in the order [`xor_shard`] reads.
fn write_shard(acc: &[[u8; 64]], shard: &mut [u8]) {
    let whole = shard.len() / 64 * 64;
    let (body, tail) = shard.split_at_mut(whole);
    body.copy_from_slice(&acc.as_flattened()[..whole]);
    if let Some(last) = acc.get(whole / 64) {
        let half = tail.len() / 2;
        tail[..half].copy_from_slice(&last[..half]);
        tail[half..].copy_from_slice(&last[32..32 + half]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// `data` pseudo-random shards of `bytes` followed by their parity, from the library's encoder
    /// (what the wire carries).
    fn codeword(data: usize, parity: usize, bytes: usize, seed: u64) -> Vec<u8> {
        let mut s = seed | 1;
        let mut all: Vec<u8> = (0..data * bytes)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 32) as u8
            })
            .collect();
        for p in reed_solomon_simd::encode(data, parity, all.chunks_exact(bytes)).unwrap() {
            all.extend(p);
        }
        let mut ours = vec![0xEE; parity * bytes];
        let (d, p) = (
            all.chunks_exact(bytes).take(data),
            ours.chunks_exact_mut(bytes),
        );
        FecEncoder::new().encode(d, p, bytes).unwrap();
        assert!(
            ours == all[data * bytes..],
            "{data} + {parity} shards, {bytes} B: parity"
        );
        all
    }

    /// Our encoder gives the library's parity, and every method rebuilds the shards not in `have`.
    fn check(dec: &mut FecDecoder, all: &[u8], have: &[bool], data: usize, bytes: usize) {
        let enough = have.iter().filter(|h| **h).count() >= data;
        // The library takes milliseconds per decode in a debug build: over the 15 000 patterns of 9 and
        // 10 shards that is a minute, so those are compared with the original data only.
        let compare = !(9..=10).contains(&have.len());
        let expected = enough.then(|| {
            if compare {
                library_recovers(all, have, data, bytes)
            } else {
                all[..data * bytes].to_vec()
            }
        });
        for method in [Method::Direct, Method::Syndrome, Method::Transform] {
            let mut got = all.to_vec();
            for (s, _) in got.chunks_exact_mut(bytes).zip(have).filter(|(_, h)| !**h) {
                s.fill(0xEE);
            }
            let r = dec.recover_with(method, &mut got, have, data, bytes);
            let Some(expected) = &expected else {
                assert!(matches!(r, Err(Error::NotEnoughShards { .. })), "{have:?}");
                continue;
            };
            r.unwrap();
            let n = data * bytes;
            assert!(
                got[..n] == expected[..] && got[..n] == all[..n],
                "{method:?}: {data} data, {bytes} B, {have:?}"
            );
        }
    }

    /// What `reed-solomon-simd` rebuilds from the same shards, as the reassembler used it.
    fn library_recovers(all: &[u8], have: &[bool], data: usize, bytes: usize) -> Vec<u8> {
        let received = || {
            all.chunks_exact(bytes)
                .enumerate()
                .filter(|(i, _)| have[*i])
        };
        let restored = reed_solomon_simd::decode(
            data,
            have.len() - data,
            received().filter(|(i, _)| *i < data),
            received().filter_map(|(i, s)| Some((i.checked_sub(data)?, s))),
        )
        .unwrap();
        let mut out = all[..data * bytes].to_vec();
        for (s, _) in out.chunks_exact_mut(bytes).zip(have).filter(|(_, h)| !**h) {
            s.fill(0xEE);
        }
        for (i, s) in restored {
            out[i * bytes..][..bytes].copy_from_slice(&s);
        }
        out
    }

    /// Every loss pattern of every shape up to 10 shards, high and low rate, enough shards or not.
    #[test]
    fn every_loss_pattern_of_small_shapes() {
        let mut dec = FecDecoder::new();
        for data in 1..=9usize {
            for parity in 1..=10 - data {
                let bytes = [2, 62, 64, 66, 130][(data + parity) % 5];
                let all = codeword(data, parity, bytes, (data * 16 + parity) as u64);
                for pattern in 0..1u32 << (data + parity) {
                    let have: Vec<bool> =
                        (0..data + parity).map(|i| pattern >> i & 1 == 1).collect();
                    check(&mut dec, &all, &have, data, bytes);
                }
            }
        }
    }

    /// The largest shape on the wire: 8192 fragments, 255 of them parity, as many lost.
    #[test]
    fn largest_supported_shape() {
        let (data, parity) = (8192 - 255, 255);
        let all = codeword(data, parity, 2, 7);
        let mut have = vec![true; 8192];
        have.iter_mut()
            .step_by(31)
            .take(255)
            .for_each(|h| *h = false);
        check(&mut FecDecoder::new(), &all, &have, data, 2);
    }

    /// The short locator is the library's, at every position a decoder reads.
    #[test]
    fn locator_equals_the_library() {
        let same = |a: u16, b: u16| a % GF_MODULUS == b % GF_MODULUS;
        for (used, from) in [(5, 3), (101, 16), (300, 200), (8447, 256)] {
            for low_rate in [false, true] {
                let mut a: Box<[u16; GF_ORDER]> = Box::new([0; GF_ORDER]);
                a[..used].iter_mut().step_by(3).for_each(|e| *e = 1);
                a[from] = 0;
                a[used - 1] = 0;
                if low_rate {
                    a[used..].fill(1);
                }
                let mut b = a.clone();
                let end = if low_rate { GF_ORDER } else { used };
                FrameEngine::eval_poly(&mut a, end);
                DefaultEngine::eval_poly(&mut b, end);
                assert!((0..used).all(|i| same(a[i], b[i])), "{used} {low_rate}");
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        /// Larger shapes with random losses, up to and past what parity covers.
        #[test]
        fn random_losses_are_recovered(
            data in 1usize..400,
            parity in 1usize..=255,
            half in 1usize..80,
            losses in 0usize..260,
            seed: u64,
        ) {
            let all = codeword(data, parity, 2 * half, seed);
            let mut have = vec![true; data + parity];
            let mut s = seed | 1;
            for _ in 0..losses.min(parity + 1) {
                s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                have[(s >> 33) as usize % (data + parity)] = false;
            }
            check(&mut FecDecoder::new(), &all, &have, data, 2 * half);
        }
    }
}
