//! Client telemetry (ARCHITECTURE section 11): per-frame stage times sent to the host as
//! `ClientFrameTimes`, and session counters the HUD reads without locks.

use crate::clock::ClockEstimate;
use crate::hud::{Hud, Record};
use crate::overlay::Overlay;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use vetro_protocol::datagram::FrameInfo;
use vetro_protocol::messages::ClientFrameTimes;

/// Session counters, updated by the session task and read from any thread.
#[derive(Debug, Default)]
pub struct Stats {
    streaming: AtomicBool,
    /// Session clock at the last sign of life of the session loop.
    alive_us: AtomicU64,
    /// When the first frame since the decoder last put one out was complete; 0: none since.
    waiting_since_us: AtomicU64,
    reconnecting: AtomicBool,
    network_lost: AtomicBool,
    accepted: AtomicBool,
    frames_complete: AtomicU64,
    frames_decoded: AtomicU64,
    frames_lost: AtomicU64,
    fec_recovered: AtomicU64,
    decoder_drops: AtomicU64,
    keyframe_requests: AtomicU64,
    bad_datagrams: AtomicU64,
    clock_offset_us: AtomicI64,
    /// 0 until the first clock sample, then the sample's RTT + 1.
    clock_rtt_plus_one_us: AtomicU64,
    /// The pointer and the secure-desktop state, for the app.
    pub overlay: Overlay,
    /// Per-frame stage times, for the HUD.
    pub hud: Hud,
}

/// A copy of [`Stats`] at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatsSnapshot {
    /// The host sent `Configure`: the session is set up and, on a first connection, the
    /// pairing is confirmed (the host redeems the token before it sends anything else).
    pub streaming: bool,
    /// The host failed or the network was lost, and the client is reconnecting
    /// (`session::run_reconnecting`), until the next `Configure`.
    pub reconnecting: bool,
    /// The last reason to reconnect was a lost network, not a host error.
    pub network_lost: bool,
    /// The host took this device in, then closed with code 4 or 5 (`session::run_reconnecting`).
    pub accepted: bool,
    /// Session clock at the last sign of life of the session thread (every 100 ms once it is
    /// connected); 0 before the first.
    pub alive_us: u64,
    /// When the first frame since the decoder last put one out was complete; 0: none since.
    pub waiting_since_us: u64,
    /// Frames reassembled (after FEC).
    pub frames_complete: u64,
    /// Frames the decoder reported as decoded.
    pub frames_decoded: u64,
    /// Frames lost in reassembly (`Reassembler::lost_frames`).
    pub frames_lost: u64,
    /// Data fragments rebuilt from parity.
    pub fec_recovered: u64,
    /// Complete frames the decoder had no room for.
    pub decoder_drops: u64,
    pub keyframe_requests: u64,
    /// Datagrams that failed to decode or reassemble (a host bug), discarded.
    pub bad_datagrams: u64,
    pub clock: Option<ClockEstimate>,
}

impl StatsSnapshot {
    /// No progress for this long is a stall.
    pub const STALL_US: u64 = 2_000_000;

    /// The pinned host has this device among its paired ones: on a first connection it redeemed
    /// the token. It never goes back to false.
    pub fn paired(&self) -> bool {
        self.streaming || self.accepted
    }

    /// No progress at `now_us` (session clock): the session thread is stuck, or frames go into
    /// the decoder and none comes out. A still picture is not a stall: no frames go in then, and
    /// a decoder that holds back the last ones put an earlier one out after it took them.
    pub fn stalled(&self, now_us: u64) -> bool {
        let old = |since_us| since_us != 0 && now_us.saturating_sub(since_us) > Self::STALL_US;
        old(self.alive_us) || old(self.waiting_since_us)
    }
}

impl Stats {
    pub fn snapshot(&self) -> StatsSnapshot {
        let rtt = self.clock_rtt_plus_one_us.load(Relaxed);
        StatsSnapshot {
            streaming: self.streaming.load(Relaxed),
            reconnecting: self.reconnecting.load(Relaxed),
            network_lost: self.network_lost.load(Relaxed),
            accepted: self.accepted.load(Relaxed),
            alive_us: self.alive_us.load(Relaxed),
            waiting_since_us: self.waiting_since_us.load(Relaxed),
            frames_complete: self.frames_complete.load(Relaxed),
            frames_decoded: self.frames_decoded.load(Relaxed),
            frames_lost: self.frames_lost.load(Relaxed),
            fec_recovered: self.fec_recovered.load(Relaxed),
            decoder_drops: self.decoder_drops.load(Relaxed),
            keyframe_requests: self.keyframe_requests.load(Relaxed),
            bad_datagrams: self.bad_datagrams.load(Relaxed),
            clock: (rtt > 0).then(|| ClockEstimate {
                offset_us: self.clock_offset_us.load(Relaxed),
                rtt_us: rtt - 1,
            }),
        }
    }

    pub(crate) fn set_accepted(&self) {
        self.accepted.store(true, Relaxed);
    }

    pub(crate) fn alive(&self, now_us: u64) {
        self.alive_us.store(now_us, Relaxed);
    }

    pub(crate) fn set_streaming(&self, now_us: u64) {
        self.alive(now_us);
        self.waiting_since_us.store(0, Relaxed);
        self.streaming.store(true, Relaxed);
        self.reconnecting.store(false, Relaxed);
        // The new stream's reassembler counts from 0.
        self.frames_lost.store(0, Relaxed);
        self.hud.record(Record::NewStream);
        // A new stream starts live (protocol section 7.1, `CaptureState`).
        self.overlay.set_secure(false);
    }

    pub(crate) fn set_reconnecting(&self, network_lost: bool) {
        self.network_lost.store(network_lost, Relaxed);
        self.reconnecting.store(true, Relaxed);
        // The next session's host may have another clock (a restarted engine).
        self.clock_rtt_plus_one_us.store(0, Relaxed);
    }

    pub(crate) fn frame_complete(&self, fec_recovered: u16, now_us: u64) {
        self.frames_complete.fetch_add(1, Relaxed);
        // The session thread is the only writer.
        if self.waiting_since_us.load(Relaxed) == 0 {
            self.waiting_since_us.store(now_us, Relaxed);
        }
        self.fec_recovered
            .fetch_add(u64::from(fec_recovered), Relaxed);
    }

    pub(crate) fn frame_decoded(&self) {
        self.frames_decoded.fetch_add(1, Relaxed);
        self.waiting_since_us.store(0, Relaxed);
    }

    pub(crate) fn set_lost(&self, lost: u64) {
        self.frames_lost.store(lost, Relaxed);
    }

    pub(crate) fn decoder_drop(&self) {
        self.decoder_drops.fetch_add(1, Relaxed);
    }

    pub(crate) fn keyframe_request(&self) {
        self.keyframe_requests.fetch_add(1, Relaxed);
    }

    pub(crate) fn bad_datagram(&self) {
        self.bad_datagrams.fetch_add(1, Relaxed);
    }

    pub(crate) fn set_clock(&self, e: ClockEstimate) {
        // Two stores, read without a lock: a HUD may briefly pair one sample's offset with the
        // next one's RTT, which is harmless for display.
        self.clock_offset_us.store(e.offset_us, Relaxed);
        self.clock_rtt_plus_one_us
            .store(e.rtt_us.saturating_add(1), Relaxed);
    }
}

/// Frames whose times are still being collected (received → decoded → rendered). A frame that
/// is not finished after this many newer frames is overwritten and never reported.
const IN_FLIGHT: usize = 16;

/// Collects the client stage times of each frame. Fixed size, allocation-free.
/// Each frame carries the capture time of its video header (host clock) for the HUD.
#[derive(Debug, Default)]
pub(crate) struct FrameTimes {
    slots: [Option<(u64, ClientFrameTimes)>; IN_FLIGHT],
}

impl FrameTimes {
    fn slot(&mut self, frame_id: u32) -> &mut Option<(u64, ClientFrameTimes)> {
        &mut self.slots[frame_id as usize % IN_FLIGHT]
    }

    fn get(&mut self, frame_id: u32) -> Option<&mut ClientFrameTimes> {
        self.slot(frame_id)
            .as_mut()
            .map(|(_, t)| t)
            .filter(|t| t.frame_id == frame_id)
    }

    /// The frame was reassembled at `received_us` and queued to the decoder at `decode_in_us`.
    pub(crate) fn queued(
        &mut self,
        info: &FrameInfo,
        received_us: u64,
        decode_in_us: u64,
        fec: u16,
    ) {
        let times = ClientFrameTimes {
            frame_id: info.frame_id,
            received_us,
            decode_in_us,
            decode_out_us: 0,
            rendered_us: 0,
            fec_recovered: fec,
        };
        *self.slot(info.frame_id) = Some((info.capture_ts_us, times));
    }

    /// Returns the finished record when no render time will follow (`rendered_us` stays 0,
    /// meaning unknown).
    pub(crate) fn decoded(
        &mut self,
        frame_id: u32,
        at_us: u64,
        render_pending: bool,
    ) -> Option<(u64, ClientFrameTimes)> {
        let t = self.get(frame_id)?;
        t.decode_out_us = at_us;
        if render_pending {
            return None;
        }
        self.slot(frame_id).take()
    }

    /// Returns the finished record, or nothing when the decode event was dropped (full event
    /// queue): a record without its decode time would spoil the stage times.
    pub(crate) fn rendered(
        &mut self,
        frame_id: u32,
        at_us: u64,
    ) -> Option<(u64, ClientFrameTimes)> {
        let t = self.get(frame_id)?;
        t.rendered_us = at_us;
        self.slot(frame_id)
            .take()
            .filter(|(_, t)| t.decode_out_us != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(frame_id: u32) -> FrameInfo {
        FrameInfo {
            frame_id,
            flags: vetro_protocol::datagram::FrameFlags::empty(),
            capture_ts_us: 7,
        }
    }

    #[test]
    fn a_frame_is_reported_once_with_all_its_times() {
        let mut t = FrameTimes::default();
        t.queued(&info(3), 10, 11, 2);
        assert_eq!(t.decoded(3, 15, true), None);
        let r = t.rendered(3, 20).unwrap();
        let times = ClientFrameTimes {
            frame_id: 3,
            received_us: 10,
            decode_in_us: 11,
            decode_out_us: 15,
            rendered_us: 20,
            fec_recovered: 2,
        };
        assert_eq!(r, (7, times));
        assert_eq!(t.rendered(3, 21), None, "reported once");
    }

    #[test]
    fn a_frame_whose_decode_event_was_dropped_is_not_reported() {
        let mut t = FrameTimes::default();
        t.queued(&info(3), 10, 11, 0);
        assert_eq!(t.rendered(3, 20), None, "its decode time is unknown");
        assert_eq!(t.decoded(3, 15, false), None, "and the slot is free");
    }

    #[test]
    fn without_a_render_callback_the_decode_finishes_the_record() {
        let mut t = FrameTimes::default();
        t.queued(&info(5), 1, 2, 0);
        assert_eq!(t.decoded(5, 3, false).unwrap().1.rendered_us, 0);
    }

    #[test]
    fn a_stale_slot_is_not_mixed_up_with_a_newer_frame() {
        let mut t = FrameTimes::default();
        t.queued(&info(1), 1, 1, 0);
        t.queued(&info(1 + IN_FLIGHT as u32), 2, 2, 0);
        assert_eq!(t.decoded(1, 5, false), None);
        assert!(t.decoded(1 + IN_FLIGHT as u32, 5, false).is_some());
    }

    #[test]
    fn a_stall_is_a_silent_loop_or_a_decoder_that_puts_nothing_out() {
        const T: u64 = StatsSnapshot::STALL_US;
        let s = Stats::default();
        assert!(!s.snapshot().stalled(10 * T), "nothing started yet");
        s.set_streaming(T);
        assert!(!s.snapshot().stalled(2 * T), "idle, but recent");
        assert!(s.snapshot().stalled(2 * T + 1), "the loop is stuck");

        s.alive(10 * T);
        let stalled = |now_us| s.snapshot().stalled(now_us);
        // Many frames in a short time are no stall: they may wait for a keyframe.
        for i in 0..200 {
            s.frame_complete(0, 8 * T + i);
        }
        assert!(!stalled(9 * T), "the wait starts at the first of them");
        assert!(stalled(9 * T + 1));
        s.frame_decoded();
        assert!(!stalled(10 * T), "it recovers");
    }

    #[test]
    fn a_decoder_holding_back_the_last_frames_of_a_still_picture_is_not_a_stall() {
        const T: u64 = StatsSnapshot::STALL_US;
        let s = Stats::default();
        s.set_streaming(T);
        // Each frame pushes out the one before it; then the picture stands still.
        s.frame_complete(0, T);
        s.frame_complete(0, T + 8_000);
        s.frame_decoded();
        s.alive(9 * T);
        assert!(!s.snapshot().stalled(9 * T));
    }

    /// A HUD that kept them would show the old stream's losses, and times against a clock the
    /// next session's host may not have.
    #[test]
    fn a_new_stream_counts_its_own_losses_and_a_new_session_needs_its_own_clock() {
        let s = Stats::default();
        s.set_lost(5);
        s.set_clock(ClockEstimate {
            offset_us: 1,
            rtt_us: 2,
        });
        s.set_streaming(1);
        assert_eq!(s.snapshot().frames_lost, 0);
        assert!(s.snapshot().clock.is_some(), "it may come before Configure");
        s.set_reconnecting(true);
        assert_eq!(s.snapshot().clock, None);
    }

    #[test]
    fn snapshot_reports_no_clock_until_a_sample() {
        let s = Stats::default();
        assert_eq!(s.snapshot().clock, None);
        s.set_clock(ClockEstimate {
            offset_us: -7,
            rtt_us: 0,
        });
        assert_eq!(
            s.snapshot().clock,
            Some(ClockEstimate {
                offset_us: -7,
                rtt_us: 0
            })
        );
    }
}
