//! Client side: video fragments → complete frames, with Reed–Solomon recovery.
//!
//! The peer is untrusted, so memory is bounded: at most `max_in_flight` frames are buffered, each
//! at most `max_frame_bytes` (parity included). A frame leaves its slot when it completes, when it
//! is older than a frame that just completed (it could only be decoded out of order), when no new
//! fragment of it came for `frame_timeout_us` (ARCHITECTURE section 7), or when a newer frame needs
//! its slot (fresh beats complete, section 10). Every frame that leaves without
//! completing counts in [`Reassembler::lost_frames`], and so does every frame id skipped entirely
//! (no fragment ever arrived); [`Reassembler::last_lost_frame`] names the newest one for
//! `KeyframeRequest`.
//!
//! The host numbers frames +1 per frame for the whole stream, also across encoder resets, and a
//! new stream gets a new reassembler (ADR-0019). So a fragment of a frame older than the newest
//! finished one, however much older, is late and ignored: the numbering never restarts. If the
//! host breaks that anyway (a new numbering below the newest finished id, or a bogus far-ahead
//! id that became the newest finished one), a watchdog starts over: a fragment more than
//! [`WATCHDOG_INTERVALS`] frames older than the newest finished one, arriving after that many
//! frame timeouts in which no frame left a slot, is still ignored, but its frame counts as lost
//! (so a keyframe is requested) and becomes the newest finished one, so the next frame goes
//! through. It never opens a slot from that fragment. Rare limit: if that fragment was a
//! genuine stray (after a still screen or stall longer than the watchdog), the newest finished id
//! moved back, so until the next live frame finishes a trailing fragment of the previous newest
//! frame can deliver it again, and a second stray can be delivered out of order.
//!
//! Allocation: slot buffers and the Reed–Solomon work space grow to their high-water mark during
//! the first frames and are reused afterwards, so steady-state reassembly allocates nothing.

use crate::MAX_FRAME_BYTES;
use crate::datagram::{FragmentHeader, FrameInfo};
use crate::fragment::LEN_PREFIX;
use reed_solomon_simd::ReedSolomonDecoder;

/// Reassembly limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblerConfig {
    /// Frames buffered at once, clamped to `1..=16`.
    pub max_in_flight: usize,
    /// Largest `frag_count × payload` of one frame, clamped to [`MAX_FRAME_BYTES`].
    pub max_frame_bytes: usize,
    /// A frame that got no new fragment for this long is dropped: one frame interval. Counted on
    /// the reassembler's own clock, which leaves out the client's stalls (see
    /// [`Reassembler::expire`]).
    pub frame_timeout_us: u64,
}

impl ReassemblerConfig {
    pub const DEFAULT_MAX_IN_FLIGHT: usize = 4;

    /// Defaults for a stream at `refresh_mhz` (e.g. 120 000 for 120 Hz): timeout of one frame
    /// interval, 4 frames in flight, [`MAX_FRAME_BYTES`] per frame.
    pub fn for_refresh(refresh_mhz: u32) -> Self {
        Self {
            max_in_flight: Self::DEFAULT_MAX_IN_FLIGHT,
            max_frame_bytes: MAX_FRAME_BYTES,
            frame_timeout_us: 1_000_000_000 / u64::from(refresh_mhz.max(1)),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReassemblyError {
    /// The header is not self-consistent (see [`FragmentHeader::check`]); names the field.
    InvalidHeader(&'static str),
    /// The fragment disagrees with earlier fragments of the same frame (count, parity, flags,
    /// timestamp or payload size).
    Inconsistent,
    /// The frame would exceed `max_frame_bytes`, or is too small to hold its length prefix.
    TooLarge,
    /// The frame's length prefix points past its data.
    BadLength,
    /// Reed–Solomon recovery failed.
    Fec(reed_solomon_simd::Error),
}

impl core::fmt::Display for ReassemblyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidHeader(field) => write!(f, "invalid fragment header: {field}"),
            Self::Inconsistent => f.write_str("fragment disagrees with its frame"),
            Self::TooLarge => f.write_str("frame exceeds the size limit"),
            Self::BadLength => f.write_str("frame length prefix out of range"),
            Self::Fec(e) => write!(f, "reed-solomon: {e}"),
        }
    }
}

impl std::error::Error for ReassemblyError {}

/// A complete frame. `data` borrows the reassembler's buffer: hand it to the decoder before the
/// next `push`.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub info: FrameInfo,
    pub data: &'a [u8],
    /// Data fragments rebuilt from parity.
    pub fec_recovered: u16,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushOutcome<'a> {
    /// Stored; the frame is not complete yet.
    Pending,
    /// This fragment completed its frame.
    Complete(Frame<'a>),
    /// Not needed: a duplicate, or a fragment of a frame that is already complete or dropped.
    Ignored,
}

#[derive(Default)]
struct Slot {
    active: bool,
    info: FrameInfo,
    frag_count: u16,
    parity: u8,
    shard: usize,
    /// Reassembler clock at the newest fragment.
    last_seen_us: u64,
    have: Vec<bool>,
    received: u16,
    data_received: u16,
    buf: Vec<u8>,
}

impl Slot {
    fn data_count(&self) -> usize {
        usize::from(self.frag_count - u16::from(self.parity))
    }

    fn start(&mut self, h: &FragmentHeader, shard: usize, now_us: u64) {
        self.active = true;
        self.info = FrameInfo {
            frame_id: h.frame_id,
            flags: h.flags,
            capture_ts_us: h.capture_ts_us,
        };
        self.frag_count = h.frag_count;
        self.parity = h.fec_parity;
        self.shard = shard;
        self.last_seen_us = now_us;
        self.have.clear();
        self.have.reserve_exact(usize::from(h.frag_count));
        self.have.resize(usize::from(h.frag_count), false);
        self.received = 0;
        self.data_received = 0;
        let need = usize::from(h.frag_count) * shard;
        if self.buf.len() < need {
            self.buf.reserve_exact(need - self.buf.len());
            self.buf.resize(need, 0);
        }
    }

    fn matches(&self, h: &FragmentHeader, shard: usize) -> bool {
        self.frag_count == h.frag_count
            && self.parity == h.fec_parity
            && self.info.flags == h.flags
            && self.info.capture_ts_us == h.capture_ts_us
            && self.shard == shard
    }
}

/// `a` is newer than `b` in wrapping (RFC 1982) order.
pub(crate) fn is_newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// A late fragment more than this many frames back, while no frame has left a slot for this many
/// frame intervals, means the numbering broke (ADR-0019): the reassembler starts over after it.
const WATCHDOG_INTERVALS: u64 = 64;

pub struct Reassembler {
    cfg: ReassemblerConfig,
    slots: Vec<Slot>,
    decoder: Option<ReedSolomonDecoder>,
    /// Newest frame that left a slot (completed or dropped).
    last_finished: Option<u32>,
    /// When `last_finished` last moved. Client clock, not `clock_us`: the watchdog bounds a freeze
    /// in real time, stalls included.
    finished_us: u64,
    lost: u64,
    last_lost: Option<u32>,
    /// Client time that counts against frame deadlines, and the `now_us` of the latest call.
    clock_us: u64,
    last_now_us: u64,
}

impl Reassembler {
    pub fn new(cfg: ReassemblerConfig) -> Self {
        let cfg = ReassemblerConfig {
            max_in_flight: cfg.max_in_flight.clamp(1, 16),
            max_frame_bytes: cfg.max_frame_bytes.min(MAX_FRAME_BYTES),
            frame_timeout_us: cfg.frame_timeout_us,
        };
        Self {
            slots: (0..cfg.max_in_flight).map(|_| Slot::default()).collect(),
            cfg,
            decoder: None,
            last_finished: None,
            finished_us: 0,
            lost: 0,
            last_lost: None,
            clock_us: 0,
            last_now_us: 0,
        }
    }

    /// How often to call [`Self::expire`]: half the frame timeout.
    pub fn expire_period_us(&self) -> u64 {
        (self.cfg.frame_timeout_us / 2).max(1)
    }

    /// Frames lost since creation: dropped incomplete, or skipped without a single fragment.
    /// When it grows, send `KeyframeRequest { lost_frame_id: last_lost_frame() }`.
    pub fn lost_frames(&self) -> u64 {
        self.lost
    }

    /// Newest lost frame id (wrapping order), if any.
    pub fn last_lost_frame(&self) -> Option<u32> {
        self.last_lost
    }

    /// Bytes held in frame buffers. Never more than `max_in_flight × (max_frame_bytes +
    /// MAX_FRAGMENTS)`, whatever the peer sends. Not included: the Reed–Solomon decoder work
    /// space, which `reed-solomon-simd` sizes from one frame's shard count and size, so it is
    /// bounded by a small multiple of `max_frame_bytes`.
    pub fn buffered_bytes(&self) -> usize {
        self.slots
            .iter()
            .map(|s| s.buf.capacity() + s.have.capacity())
            .sum()
    }

    /// Drops frames that got no new fragment for `frame_timeout_us`. Call it every
    /// [`Self::expire_period_us`], also when no datagram arrives. Returns how many it dropped.
    ///
    /// A longer gap between two calls (this or [`Self::push`]) counts as one period: the client
    /// did not run, and the datagrams that came meanwhile still wait in the socket, so a stall
    /// must not turn them into a loss (#77).
    pub fn expire(&mut self, now_us: u64) -> u32 {
        let step = now_us.saturating_sub(self.last_now_us);
        self.clock_us += step.min(self.expire_period_us());
        self.last_now_us = now_us;
        let mut dropped = 0;
        for i in 0..self.slots.len() {
            let s = &self.slots[i];
            if s.active && self.clock_us - s.last_seen_us > self.cfg.frame_timeout_us {
                self.drop_slot(i);
                dropped += 1;
            }
        }
        dropped
    }

    /// Adds one fragment (from [`crate::datagram::decode_datagram`]). `now_us` is the client's
    /// monotonic clock; the call first runs [`Self::expire`].
    ///
    /// An `Err` means the peer broke the protocol; the fragment is discarded and, for
    /// `BadLength` and `Fec`, its frame is dropped too.
    pub fn push(
        &mut self,
        now_us: u64,
        header: &FragmentHeader,
        payload: &[u8],
    ) -> Result<PushOutcome<'_>, ReassemblyError> {
        header
            .check(payload.len())
            .map_err(ReassemblyError::InvalidHeader)?;
        self.expire(now_us);
        let shard = payload.len();
        let found = self
            .slots
            .iter()
            .position(|s| s.active && s.info.frame_id == header.frame_id);
        let idx = match found {
            Some(i) => {
                if !self.slots[i].matches(header, shard) {
                    return Err(ReassemblyError::Inconsistent);
                }
                i
            }
            None => {
                let count = usize::from(header.frag_count);
                let data = usize::from(header.data_count());
                if count.saturating_mul(shard) > self.cfg.max_frame_bytes
                    || data * shard < LEN_PREFIX
                {
                    return Err(ReassemblyError::TooLarge);
                }
                // Late (ADR-0019): the frame already left, or was skipped.
                if let Some(l) = self.last_finished
                    && !is_newer(header.frame_id, l)
                {
                    let stuck = WATCHDOG_INTERVALS.saturating_mul(self.cfg.frame_timeout_us);
                    if u64::from(l.wrapping_sub(header.frame_id)) > WATCHDOG_INTERVALS
                        && now_us.saturating_sub(self.finished_us) > stuck
                    {
                        // Far back while nothing finished for that long: the numbering broke.
                        // Take this frame as lost (a keyframe request names it) and the newest
                        // finished one, so the next frame goes through; never decode this one.
                        self.last_finished = Some(header.frame_id);
                        self.finished_us = now_us;
                        self.lost += 1;
                        self.last_lost = Some(header.frame_id);
                    }
                    return Ok(PushOutcome::Ignored);
                }
                let Some(i) = self.free_slot(header.frame_id) else {
                    return Ok(PushOutcome::Ignored);
                };
                self.slots[i].start(header, shard, self.clock_us);
                i
            }
        };

        let slot = &mut self.slots[idx];
        let k = usize::from(header.frag_index);
        if slot.have[k] {
            return Ok(PushOutcome::Ignored);
        }
        slot.have[k] = true;
        slot.last_seen_us = self.clock_us;
        slot.received += 1;
        let data = slot.data_count();
        if k < data {
            slot.data_received += 1;
        }
        slot.buf[k * shard..(k + 1) * shard].copy_from_slice(payload);

        let missing = data - usize::from(slot.data_received);
        if missing > 0 {
            if usize::from(slot.received) < data {
                return Ok(PushOutcome::Pending);
            }
            if let Err(e) = recover(&mut self.decoder, slot) {
                self.drop_slot(idx);
                return Err(ReassemblyError::Fec(e));
            }
        }

        let slot = &self.slots[idx];
        let region = data * slot.shard;
        let len = u32::from_le_bytes([slot.buf[0], slot.buf[1], slot.buf[2], slot.buf[3]]) as usize;
        if len > region - LEN_PREFIX {
            self.drop_slot(idx);
            return Err(ReassemblyError::BadLength);
        }
        let info = slot.info;
        self.slots[idx].active = false;
        self.retire(info.frame_id);
        // Older frames still in flight could only be decoded out of order now.
        for i in 0..self.slots.len() {
            if self.slots[i].active && is_newer(info.frame_id, self.slots[i].info.frame_id) {
                self.drop_slot(i);
            }
        }
        Ok(PushOutcome::Complete(Frame {
            info,
            data: &self.slots[idx].buf[LEN_PREFIX..LEN_PREFIX + len],
            fec_recovered: missing as u16,
        }))
    }

    /// A free slot for `frame_id`, evicting the oldest frame if all are busy. `None` if
    /// `frame_id` is older than every buffered frame.
    fn free_slot(&mut self, frame_id: u32) -> Option<usize> {
        if let Some(i) = self.slots.iter().position(|s| !s.active) {
            return Some(i);
        }
        let oldest = (0..self.slots.len()).reduce(|a, b| {
            if is_newer(self.slots[a].info.frame_id, self.slots[b].info.frame_id) {
                b
            } else {
                a
            }
        })?;
        if !is_newer(frame_id, self.slots[oldest].info.frame_id) {
            return None;
        }
        self.drop_slot(oldest);
        Some(oldest)
    }

    fn drop_slot(&mut self, i: usize) {
        self.slots[i].active = false;
        self.lost += 1;
        let id = self.slots[i].info.frame_id;
        self.note_lost(id);
        self.retire(id);
    }

    /// `frame_id` left a slot. Ids between the previous newest finished frame and `frame_id`
    /// that never got a slot were lost without a single fragment arriving.
    fn retire(&mut self, frame_id: u32) {
        if let Some(l) = self.last_finished {
            if !is_newer(frame_id, l) {
                return;
            }
            let between = |id: u32| is_newer(id, l) && is_newer(frame_id, id);
            let in_flight = self
                .slots
                .iter()
                .filter(|s| s.active && between(s.info.frame_id))
                .count() as u64;
            // is_newer(frame_id, l) guarantees a difference of at least 1.
            let gap = u64::from(frame_id.wrapping_sub(l) - 1);
            if gap > in_flight {
                self.lost += gap - in_flight;
                let mut id = frame_id.wrapping_sub(1);
                while self.slots.iter().any(|s| s.active && s.info.frame_id == id) {
                    id = id.wrapping_sub(1);
                }
                self.note_lost(id);
            }
        }
        self.last_finished = Some(frame_id);
        self.finished_us = self.last_now_us;
    }

    fn note_lost(&mut self, id: u32) {
        match self.last_lost {
            Some(l) if !is_newer(id, l) => {}
            _ => self.last_lost = Some(id),
        }
    }
}

/// Rebuilds the missing data shards of `slot` from what arrived.
fn recover(
    decoder: &mut Option<ReedSolomonDecoder>,
    slot: &mut Slot,
) -> Result<(), reed_solomon_simd::Error> {
    let data = slot.data_count();
    let parity = usize::from(slot.parity);
    let shard = slot.shard;
    let dec = match decoder {
        Some(d) => {
            d.reset(data, parity, shard)?;
            d
        }
        None => decoder.insert(ReedSolomonDecoder::new(data, parity, shard)?),
    };
    for (i, _) in slot.have.iter().enumerate().filter(|(_, h)| **h) {
        let s = &slot.buf[i * shard..(i + 1) * shard];
        if i < data {
            dec.add_original_shard(i, s)?;
        } else {
            dec.add_recovery_shard(i - data, s)?;
        }
    }
    let result = dec.decode()?;
    for (i, s) in result.restored_original_iter() {
        slot.buf[i * shard..(i + 1) * shard].copy_from_slice(s);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datagram::{Datagram, FrameFlags, decode_datagram};
    use crate::{Fragmenter, MAX_FRAGMENTS};
    use proptest::prelude::*;

    fn info(frame_id: u32) -> FrameInfo {
        FrameInfo {
            frame_id,
            flags: FrameFlags::empty(),
            capture_ts_us: u64::from(frame_id) * 8333,
        }
    }

    fn fragments(id: u32, frame: &[u8], mtu: usize, fec: u8) -> Vec<Vec<u8>> {
        Fragmenter::new()
            .fragment(info(id), frame, mtu, fec)
            .unwrap()
            .map(<[u8]>::to_vec)
            .collect()
    }

    /// Feeds datagrams; returns the frames completed, as owned copies.
    fn feed(r: &mut Reassembler, now: u64, dgrams: &[Vec<u8>]) -> Vec<(FrameInfo, Vec<u8>, u16)> {
        let mut out = Vec::new();
        for d in dgrams {
            let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
                panic!("bad datagram");
            };
            if let Ok(PushOutcome::Complete(f)) = r.push(now, &header, payload) {
                out.push((f.info, f.data.to_vec(), f.fec_recovered));
            }
        }
        out
    }

    fn cfg() -> ReassemblerConfig {
        ReassemblerConfig::for_refresh(120_000)
    }

    #[test]
    fn timeout_is_one_frame_interval() {
        assert_eq!(cfg().frame_timeout_us, 8_333);
    }

    #[test]
    fn frames_in_order_all_complete() {
        let mut r = Reassembler::new(cfg());
        for id in 0..10u32 {
            let frame = vec![id as u8; 3000 + id as usize];
            let got = feed(
                &mut r,
                u64::from(id) * 8000,
                &fragments(id, &frame, 1200, 10),
            );
            assert_eq!(got, vec![(info(id), frame, 0)]);
        }
        assert_eq!(r.lost_frames(), 0);
    }

    #[test]
    fn skipped_frame_counts_as_lost() {
        let mut r = Reassembler::new(cfg());
        assert_eq!(feed(&mut r, 0, &fragments(1, &[1; 10], 1200, 0)).len(), 1);
        assert_eq!(r.last_lost_frame(), None);
        assert_eq!(feed(&mut r, 0, &fragments(3, &[3; 10], 1200, 0)).len(), 1);
        assert_eq!(r.lost_frames(), 1);
        assert_eq!(r.last_lost_frame(), Some(2));
    }

    #[test]
    fn skipped_frames_across_the_wrap_count_as_lost() {
        let mut r = Reassembler::new(cfg());
        feed(&mut r, 0, &fragments(u32::MAX - 1, &[1; 10], 1200, 0));
        feed(&mut r, 0, &fragments(1, &[1; 10], 1200, 0));
        assert_eq!(r.lost_frames(), 2);
        assert_eq!(r.last_lost_frame(), Some(0));
    }

    #[test]
    fn skipped_frame_is_not_double_counted_with_an_in_flight_one() {
        let mut r = Reassembler::new(cfg());
        feed(&mut r, 0, &fragments(1, &[1; 10], 1200, 0));
        let two = fragments(2, &[2; 5000], 1200, 0);
        assert!(feed(&mut r, 0, &two[..1]).is_empty());
        // 2 is in flight (dropped when 4 completes), 3 never arrived: two lost, newest 3.
        feed(&mut r, 0, &fragments(4, &[4; 10], 1200, 0));
        assert_eq!(r.lost_frames(), 2);
        assert_eq!(r.last_lost_frame(), Some(3));
    }

    /// Pushes one datagram.
    fn push<'a>(
        r: &'a mut Reassembler,
        now: u64,
        d: &[u8],
    ) -> Result<PushOutcome<'a>, ReassemblyError> {
        let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
            panic!("bad datagram");
        };
        r.push(now, &header, payload)
    }

    #[test]
    fn a_backward_jump_of_any_size_is_ignored() {
        let mut r = Reassembler::new(cfg());
        for id in 1000..1004 {
            feed(&mut r, 0, &fragments(id, &[1; 10], 1200, 0));
        }
        for old in [1002, 1003 - 64, 935, 0, 1003 + (1 << 31)] {
            for d in fragments(old, &[7; 10], 1200, 0) {
                assert_eq!(push(&mut r, 0, &d), Ok(PushOutcome::Ignored), "{old}");
            }
        }
        assert_eq!(
            feed(&mut r, 0, &fragments(1004, &[1; 10], 1200, 0)).len(),
            1
        );
        assert_eq!(r.lost_frames(), 0);
    }

    /// #80: 1000 done, 1001 in flight, then a whole frame 0 (a numbering restart, which ADR-0019
    /// rules out). Before, 0 counted as a restart and a late fragment of 1001 later as a second
    /// one, with ~1000 frames lost. Now 0 is late and 1001 completes.
    #[test]
    fn a_backward_jump_with_a_frame_in_flight_changes_nothing() {
        let mut r = Reassembler::new(cfg());
        assert_eq!(
            feed(&mut r, 0, &fragments(1000, &[1; 10], 1200, 0)).len(),
            1
        );
        let next = fragments(1001, &[1; 5000], 1200, 0);
        assert_eq!(push(&mut r, 0, &next[0]), Ok(PushOutcome::Pending));
        for d in fragments(0, &[7; 10], 1200, 0) {
            assert_eq!(push(&mut r, 0, &d), Ok(PushOutcome::Ignored));
        }
        assert_eq!(feed(&mut r, 0, &next[1..]).len(), 1);
        assert_eq!(r.expire(10 * 8_333), 0);
        assert_eq!(
            feed(&mut r, 10 * 8_333, &fragments(1002, &[1; 10], 1200, 0)).len(),
            1
        );
        assert_eq!(r.lost_frames(), 0);
    }

    #[test]
    fn frame_ids_wrap() {
        let mut r = Reassembler::new(cfg());
        for id in [u32::MAX - 1, u32::MAX, 0, 1] {
            assert_eq!(
                feed(&mut r, 0, &fragments(id, &[1, 2, 3], 1200, 0)).len(),
                1
            );
        }
    }

    #[test]
    fn late_fragments_of_a_finished_frame_are_ignored() {
        let mut r = Reassembler::new(cfg());
        let d = fragments(1, &[7; 100], 1200, 50);
        assert_eq!(feed(&mut r, 0, &d[..1]).len(), 1);
        let Ok(Datagram::Video { header, payload }) = decode_datagram(&d[1]) else {
            panic!()
        };
        assert_eq!(r.push(0, &header, payload), Ok(PushOutcome::Ignored));
    }

    #[test]
    fn incomplete_frame_times_out() {
        let mut r = Reassembler::new(cfg());
        let p = r.expire_period_us();
        assert_eq!(p, 4_166);
        let d = fragments(1, &[7; 5000], 1200, 0);
        assert!(feed(&mut r, 0, &d[..1]).is_empty());
        // The deadline counts from the newest fragment.
        assert!(feed(&mut r, 3_000, &d[1..2]).is_empty());
        assert_eq!(r.expire(3_000 + p), 0);
        assert_eq!(r.expire(3_000 + 2 * p), 0);
        assert_eq!(r.expire(3_000 + 8_334), 1);
        assert_eq!(r.lost_frames(), 1);
        // The rest arrives too late.
        assert!(feed(&mut r, 20_000, &d[2..]).is_empty());
    }

    #[test]
    fn a_stall_counts_as_one_expire_period() {
        let mut r = Reassembler::new(cfg());
        let p = r.expire_period_us();
        let d = fragments(1, &[7; 5000], 1200, 0);
        assert!(feed(&mut r, 0, &d[..1]).is_empty());
        assert_eq!(r.expire(1_000_000), 0);
        assert_eq!(r.expire(1_000_000 + p), 0);
        assert_eq!(r.expire(1_000_000 + p + 2), 1);
    }

    #[test]
    fn a_stall_before_the_last_fragment_does_not_drop_the_frame() {
        // #77: the client thread stalled 50 ms; the last fragment waited in the socket meanwhile.
        let mut r = Reassembler::new(cfg());
        let d = fragments(1, &[7; 5000], 1200, 0);
        let (last, rest) = d.split_last().unwrap();
        assert!(feed(&mut r, 0, rest).is_empty());
        assert_eq!(feed(&mut r, 50_000, std::slice::from_ref(last)).len(), 1);
        assert_eq!(r.lost_frames(), 0);
    }

    #[test]
    fn a_timer_tick_right_after_a_stall_does_not_drop_the_frame() {
        // After the stall the timer can run before the waiting datagrams are read.
        let mut r = Reassembler::new(cfg());
        let d = fragments(1, &[7; 5000], 1200, 0);
        assert!(feed(&mut r, 0, &d[..2]).is_empty());
        assert_eq!(r.expire(50_000), 0);
        assert_eq!(feed(&mut r, 50_010, &d[2..]).len(), 1);
        assert_eq!(r.lost_frames(), 0);
    }

    #[test]
    fn a_frame_slower_than_the_timeout_completes_while_its_fragments_keep_coming() {
        // #77 item 2: a large keyframe on a slow link takes several frame intervals.
        let mut r = Reassembler::new(cfg());
        let frame = vec![7; 60_000];
        let d = fragments(1, &frame, 1200, 10);
        let mut now = 0;
        let mut got = Vec::new();
        for f in &d {
            now += 2_000; // one fragment every 2 ms, the timer ticking in between
            assert_eq!(r.expire(now), 0);
            got.extend(feed(&mut r, now + 1_000, std::slice::from_ref(f)));
        }
        assert!(now > 10 * cfg().frame_timeout_us);
        assert_eq!(got, vec![(info(1), frame, 0)]);
        assert_eq!(r.lost_frames(), 0);
    }

    #[test]
    fn completed_frame_drops_older_incomplete_ones() {
        let mut r = Reassembler::new(cfg());
        let one = fragments(1, &[1; 5000], 1200, 0);
        let two = fragments(2, &[2; 100], 1200, 0);
        assert!(feed(&mut r, 0, &one[..2]).is_empty());
        assert_eq!(feed(&mut r, 0, &two).len(), 1);
        assert_eq!(r.lost_frames(), 1);
        assert!(feed(&mut r, 0, &one[2..]).is_empty());
    }

    #[test]
    fn full_slots_evict_the_oldest() {
        let mut r = Reassembler::new(ReassemblerConfig {
            max_in_flight: 2,
            ..cfg()
        });
        let frames: Vec<_> = (1..=3)
            .map(|id| fragments(id, &[0; 5000], 1200, 0))
            .collect();
        for f in &frames {
            assert!(feed(&mut r, 0, &f[..1]).is_empty());
        }
        assert_eq!(r.lost_frames(), 1);
        // Frame 1 was evicted; 2 and 3 still complete.
        assert!(feed(&mut r, 0, &frames[0][1..]).is_empty());
        assert_eq!(feed(&mut r, 0, &frames[1][1..]).len(), 1);
        assert_eq!(feed(&mut r, 0, &frames[2][1..]).len(), 1);
    }

    #[test]
    fn inconsistent_fragment_is_rejected() {
        let mut r = Reassembler::new(cfg());
        let d = fragments(1, &[0; 5000], 1200, 0);
        assert!(feed(&mut r, 0, &d[..1]).is_empty());
        let Ok(Datagram::Video {
            mut header,
            payload,
        }) = decode_datagram(&d[1])
        else {
            panic!()
        };
        header.capture_ts_us += 1;
        assert_eq!(
            r.push(0, &header, payload),
            Err(ReassemblyError::Inconsistent)
        );
        let Ok(Datagram::Video { header, payload }) = decode_datagram(&d[1]) else {
            panic!()
        };
        assert_eq!(
            r.push(0, &header, &payload[..payload.len() - 2]),
            Err(ReassemblyError::Inconsistent)
        );
    }

    #[test]
    fn oversized_frame_is_refused_without_buffering() {
        let mut r = Reassembler::new(ReassemblerConfig {
            max_frame_bytes: 64 * 1024,
            ..cfg()
        });
        let header = FragmentHeader {
            frame_id: 1,
            frag_index: 0,
            frag_count: MAX_FRAGMENTS,
            fec_parity: 0,
            flags: FrameFlags::empty(),
            capture_ts_us: 0,
        };
        assert_eq!(
            r.push(0, &header, &[0; 1200]),
            Err(ReassemblyError::TooLarge)
        );
        assert_eq!(r.buffered_bytes(), 0);
    }

    #[test]
    fn bad_length_prefix_is_rejected() {
        let mut r = Reassembler::new(cfg());
        let header = FragmentHeader {
            frame_id: 1,
            frag_index: 0,
            frag_count: 1,
            fec_parity: 0,
            flags: FrameFlags::empty(),
            capture_ts_us: 0,
        };
        assert_eq!(
            r.push(0, &header, &[5, 0, 0, 0, 1, 2]),
            Err(ReassemblyError::BadLength)
        );
        assert_eq!(r.lost_frames(), 1);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Any order, duplicates, and up to `parity` lost fragments: the exact frame comes out once.
        #[test]
        fn fec_recovers_up_to_parity_losses(
            frame in proptest::collection::vec(any::<u8>(), 0..20_000),
            mtu in 40usize..1500,
            fec in 0u8..=50,
            seed: u64,
            lose: proptest::sample::Index,
            dup: proptest::sample::Index,
        ) {
            let mut d = fragments(9, &frame, mtu, fec);
            let parity = usize::from(match decode_datagram(&d[0]) {
                Ok(Datagram::Video { header, .. }) => header.fec_parity,
                _ => unreachable!(),
            });
            let data = d.len() - parity;
            shuffle(&mut d, seed);
            let lost = lose.index(parity + 1);
            d.truncate(d.len() - lost);
            let again = d[dup.index(d.len())].clone();
            d.push(again);
            let mut r = Reassembler::new(cfg());
            let got = feed(&mut r, 0, &d);
            prop_assert_eq!(got.len(), 1);
            prop_assert_eq!(&got[0].1, &frame);
            prop_assert_eq!(got[0].0, info(9));
            prop_assert!(usize::from(got[0].2) <= parity.min(data));
            prop_assert_eq!(r.lost_frames(), 0);
        }

        /// One loss more than parity: no frame (never a wrong one), and it counts as lost.
        #[test]
        fn too_many_losses_never_yield_a_frame(
            frame in proptest::collection::vec(any::<u8>(), 2_000..20_000),
            fec in 0u8..=30,
            seed: u64,
        ) {
            let mut d = fragments(3, &frame, 1200, fec);
            let parity = usize::from(match decode_datagram(&d[0]) {
                Ok(Datagram::Video { header, .. }) => header.fec_parity,
                _ => unreachable!(),
            });
            shuffle(&mut d, seed);
            d.truncate(d.len() - parity - 1);
            let mut r = Reassembler::new(cfg());
            prop_assert!(feed(&mut r, 0, &d).is_empty());
            let p = r.expire_period_us();
            prop_assert_eq!((1..=3).map(|k| r.expire(k * p)).sum::<u32>(), 1);
            prop_assert_eq!(r.lost_frames(), 1);
        }

        /// Fragments of frames older than the newest finished one, of any age and interleaved
        /// anywhere with the live frames, are all ignored: nothing lost, every live frame completes.
        #[test]
        fn fragments_of_older_frames_change_nothing(
            head: u32,
            n in 1u32..64,
            old in proptest::collection::vec(
                (1u32..=(1 << 31) - 64, 0u16..4, any::<proptest::sample::Index>()),
                0..64,
            ),
        ) {
            let mut r = Reassembler::new(cfg());
            prop_assert_eq!(feed(&mut r, 0, &fragments(head, &[1; 10], 1200, 0)).len(), 1);
            let mut before: Vec<Vec<_>> = vec![Vec::new(); n as usize + 1];
            for (back, idx, at) in old {
                let i = at.index(before.len());
                before[i].push((head.wrapping_sub(back), idx));
            }
            for (k, olds) in before.iter().enumerate() {
                let now = k as u64 * 8_333;
                for &(id, idx) in olds {
                    let header = FragmentHeader {
                        frame_id: id,
                        frag_index: idx,
                        frag_count: 4,
                        fec_parity: 0,
                        flags: FrameFlags::empty(),
                        capture_ts_us: 0,
                    };
                    prop_assert_eq!(r.push(now, &header, &[1; 100]), Ok(PushOutcome::Ignored));
                }
                if k < n as usize {
                    let id = head.wrapping_add(k as u32 + 1);
                    prop_assert_eq!(feed(&mut r, now, &fragments(id, &[7; 10], 1200, 0)).len(), 1);
                }
            }
            prop_assert_eq!(r.expire(u64::MAX), 0);
            prop_assert_eq!(r.lost_frames(), 0);
        }

        /// #77: whatever the client's stalls (any time jump, at most one timer tick between two
        /// fragments) and however long the whole frame takes, a frame whose fragments all arrive
        /// comes out once, exact, and nothing counts as lost.
        #[test]
        fn stalls_never_drop_a_frame_whose_fragments_arrive(
            frame in proptest::collection::vec(any::<u8>(), 0..60_000),
            fec in 0u8..=25,
            seed: u64,
            gaps in proptest::collection::vec((0u64..2_000_000, any::<bool>(), 0u64..2_000_000), 1..64),
        ) {
            let mut d = fragments(5, &frame, 1200, fec);
            shuffle(&mut d, seed);
            let mut r = Reassembler::new(cfg());
            let mut now = 0;
            let mut got = Vec::new();
            for (i, dg) in d.iter().enumerate() {
                let (stall, tick, after) = gaps[i % gaps.len()];
                now += stall;
                if tick {
                    prop_assert_eq!(r.expire(now), 0);
                    now += after;
                }
                got.extend(feed(&mut r, now, std::slice::from_ref(dg)));
            }
            prop_assert_eq!(got.len(), 1);
            prop_assert_eq!(&got[0].1, &frame);
            prop_assert_eq!(r.lost_frames(), 0);
        }

        /// Hostile fragment streams: no panic, memory stays within the bound, frames within limits.
        #[test]
        fn hostile_fragments_stay_bounded(
            frags in proptest::collection::vec(
                (
                    0u32..6, 0u16..40, 0u16..40, 0u8..40, 0u64..3, 0usize..1400, 0u64..20_000,
                    // Mostly no jump; sometimes a large gap forward, half the id space, or backwards.
                    proptest::sample::select(vec![0u32, 0, 0, 0, 1 << 20, 1 << 31, u32::MAX - 100]),
                ),
                0..300,
            ),
            big in any::<bool>(),
        ) {
            let cfg = ReassemblerConfig { max_in_flight: 3, max_frame_bytes: 256 * 1024, frame_timeout_us: 8_333 };
            let mut r = Reassembler::new(cfg);
            let mut now = 0;
            let mut base = 0u32;
            let bound = cfg.max_in_flight * (cfg.max_frame_bytes + usize::from(MAX_FRAGMENTS));
            for (off, idx, count, parity, ts, len, dt, jump) in frags {
                now += dt;
                base = base.wrapping_add(jump);
                let id = base.wrapping_add(off);
                // Small counts collide and complete often; `big` also tries huge announced frames.
                let count = if big && off == 5 { MAX_FRAGMENTS - count } else { count };
                let header = FragmentHeader {
                    frame_id: id,
                    frag_index: idx,
                    frag_count: count,
                    fec_parity: parity,
                    flags: FrameFlags::empty(),
                    capture_ts_us: ts,
                };
                let payload = vec![(idx as u8) | 1; len];
                if let Ok(PushOutcome::Complete(f)) = r.push(now, &header, &payload) {
                    prop_assert!(f.data.len() <= cfg.max_frame_bytes);
                }
                prop_assert!(r.buffered_bytes() <= bound);
            }
        }
    }

    const T: u64 = 8_333;

    /// Ids completed by feeding `dgrams`.
    fn ids(r: &mut Reassembler, now: u64, dgrams: &[Vec<u8>]) -> Vec<u32> {
        feed(r, now, dgrams)
            .into_iter()
            .map(|f| f.0.frame_id)
            .collect()
    }

    /// Live frames 1001.. one per interval after `disturb` ran at t = 0 on a reassembler that
    /// finished 1000. Returns the live ids not delivered and the first one delivered after them.
    fn live_after(disturb: impl FnOnce(&mut Reassembler)) -> (Vec<u32>, Option<u32>, u64) {
        let mut r = Reassembler::new(cfg());
        assert_eq!(ids(&mut r, 0, &fragments(1000, &[1; 10], 1200, 0)), [1000]);
        disturb(&mut r);
        let mut missing = Vec::new();
        let mut recovered = None;
        for k in 1..=600u32 {
            let (id, now) = (1000 + k, u64::from(k) * T);
            r.expire(now);
            if ids(&mut r, now, &fragments(id, &[1; 10], 1200, 0)) == [id] {
                if !missing.is_empty() && recovered.is_none() {
                    recovered = Some(id);
                    // The watchdog took the frame before as lost: a keyframe request names it.
                    assert_eq!(r.last_lost_frame(), Some(id - 1));
                }
            } else {
                assert!(recovered.is_none(), "frame {id} ignored after recovery");
                missing.push(id);
            }
        }
        (missing, recovered, r.lost_frames())
    }

    /// One stray fragment of a frame 65 behind the newest finished one (a late datagram, or a
    /// buggy host re-sending an old FEC fragment): every live frame is still delivered (PR #82).
    #[test]
    fn a_stray_old_fragment_does_not_freeze_the_live_stream() {
        let (missing, _, lost) = live_after(|r| {
            assert_eq!(
                push(r, 0, &fragments(935, &[3; 5000], 1200, 0)[0]),
                Ok(PushOutcome::Ignored)
            );
        });
        assert_eq!((missing, lost), (vec![], 0));
    }

    /// A late fragment whose header is out of bounds is an error, not ignored, and changes no
    /// slot or numbering state (PR #82).
    #[test]
    fn an_oversized_late_fragment_is_rejected_not_ignored() {
        let (missing, _, lost) = live_after(|r| {
            let h = FragmentHeader {
                frame_id: 900,
                frag_index: 0,
                frag_count: MAX_FRAGMENTS,
                fec_parity: 0,
                flags: FrameFlags::empty(),
                capture_ts_us: 0,
            };
            assert_eq!(r.push(0, &h, &[0; 1100]), Err(ReassemblyError::TooLarge));
        });
        assert_eq!((missing, lost), (vec![], 0));
    }

    /// A stalled client (#77) across a Wi-Fi outage drains 1001..=1010 and 1111..=1200 at once
    /// (100 frames lost on the air), then goes live: every frame is delivered, in order.
    #[test]
    fn a_backlog_with_a_gap_is_delivered() {
        let mut r = Reassembler::new(cfg());
        assert_eq!(ids(&mut r, 0, &fragments(1000, &[1; 10], 1200, 0)), [1000]);
        let t0 = 200 * T;
        let mut got = Vec::new();
        for id in (1001..=1010).chain(1111..=1200) {
            got.extend(ids(&mut r, t0, &fragments(id, &[1; 10], 1200, 0)));
        }
        for k in 1..=80u32 {
            let now = t0 + u64::from(k) * T;
            r.expire(now);
            got.extend(ids(&mut r, now, &fragments(1200 + k, &[1; 10], 1200, 0)));
        }
        assert_eq!(got, (1001..=1010).chain(1111..=1280).collect::<Vec<_>>());
        assert_eq!(r.lost_frames(), 100);
    }

    /// One fragment (1 of 5) with a bogus far-ahead id (against ADR-0019). When its slot expires
    /// it becomes the newest finished frame and live frames look late; the watchdog starts over
    /// within 66 intervals and asks for a keyframe (PR #82 re-check).
    fn recovers_from_a_bogus_id(jump: u32) {
        let (missing, recovered, _) = live_after(|r| {
            let bogus = 1000u32.wrapping_add(jump);
            assert_eq!(
                push(r, 0, &fragments(bogus, &[3; 5000], 1200, 0)[0]),
                Ok(PushOutcome::Pending)
            );
        });
        assert!(recovered.is_some());
        assert!(missing.len() <= 66, "{} frames frozen", missing.len());
    }

    #[test]
    fn a_bogus_far_future_id_recovers_within_66_intervals() {
        recovers_from_a_bogus_id((1 << 31) - 1);
    }

    #[test]
    fn a_bogus_id_100k_ahead_recovers_within_66_intervals() {
        recovers_from_a_bogus_id(100_000);
    }

    /// The host restarts its numbering (against ADR-0019): 0, 1, 2... look late, so they are
    /// ignored. More than 64 intervals after the last frame finished, the watchdog takes the next
    /// one as lost and newest finished, and the one after goes through.
    #[test]
    fn a_numbering_restart_recovers_within_66_intervals() {
        let mut r = Reassembler::new(cfg());
        assert_eq!(ids(&mut r, 0, &fragments(1000, &[1; 10], 1200, 0)), [1000]);
        let mut first = None;
        for k in 1..=100u32 {
            let (id, now) = (k - 1, u64::from(k) * T);
            r.expire(now);
            let got = ids(&mut r, now, &fragments(id, &[7; 10], 1200, 0));
            if first.is_none() && got == [id] {
                first = Some(k);
                assert_eq!(r.last_lost_frame(), Some(id.wrapping_sub(1)));
            }
            if let Some(f) = first {
                assert_eq!(got, [id], "frame {id} after recovery at interval {f}");
            }
        }
        assert_eq!(first, Some(66));
        assert_eq!(r.lost_frames(), 1);
    }

    /// Frame 1001 = 1 data + 1 parity fragment. Its data fragment completes it, then the client
    /// stalls (#77) for 70 intervals before it reads the parity queued right behind it: the
    /// watchdog must not rebuild and deliver 1001 again (PR #82 review).
    #[test]
    fn a_stalled_parity_tail_is_not_delivered_twice() {
        let mut r = Reassembler::new(cfg());
        assert_eq!(ids(&mut r, 0, &fragments(1000, &[3; 10], 1200, 0)), [1000]);
        let f = fragments(1001, &[3; 10], 1200, 50);
        assert_eq!(f.len(), 2);
        assert_eq!(ids(&mut r, T, &f[..1]), [1001]);
        assert_eq!(push(&mut r, 71 * T, &f[1]), Ok(PushOutcome::Ignored));
        assert_eq!(r.lost_frames(), 0);
    }

    /// A still screen (no frames) for 70 intervals, then a stray single-fragment frame from
    /// before it: never delivered after newer frames (PR #82 review).
    #[test]
    fn a_stray_old_frame_after_a_still_screen_is_not_delivered() {
        let mut r = Reassembler::new(cfg());
        for id in 990..=1000 {
            ids(&mut r, 0, &fragments(id, &[3; 10], 1200, 0));
        }
        for k in 1..=70u64 {
            r.expire(k * T);
        }
        assert!(ids(&mut r, 70 * T, &fragments(995, &[3; 10], 1200, 0)).is_empty());
        assert_eq!(r.lost_frames(), 0);
    }

    /// Control: a long still screen, then motion, costs nothing.
    #[test]
    fn a_still_screen_alone_costs_nothing() {
        let mut r = Reassembler::new(cfg());
        assert_eq!(ids(&mut r, 0, &fragments(1000, &[3; 10], 1200, 0)), [1000]);
        for k in 1..=500u64 {
            r.expire(k * T);
        }
        for k in 1..=100u32 {
            let now = (500 + u64::from(k)) * T;
            r.expire(now);
            let id = 1000 + k;
            assert_eq!(ids(&mut r, now, &fragments(id, &[3; 3000], 1200, 20)), [id]);
        }
        assert_eq!(r.lost_frames(), 0);
    }

    fn shuffle<T>(v: &mut [T], mut seed: u64) {
        for i in (1..v.len()).rev() {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            v.swap(i, (seed >> 33) as usize % (i + 1));
        }
    }
}
