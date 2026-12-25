//! Delay-based rate control (ARCHITECTURE sections 7 and 9).
//!
//! The transport's congestion controller ignores loss and never shrinks its window, so this is
//! the only thing that keeps the encoder from sending faster than the link. The client reports
//! a [`LinkFeedback`] per interval: the change of one-way delay (queues building or draining),
//! loss before FEC and the rate it received. The host adds what it sent in that interval and
//! the bitrate the encoder really runs at (a QSV retarget takes about 200 ms, section 5.3).
//!
//! Rules, one report at a time:
//! - **App-limited** (sent less than half the target, e.g. a still screen): hold. The stream is
//!   too small to have built the queue, so delay jitter or cross traffic must not cut it, and
//!   an unused target is not probed up either. The next busy report decides.
//! - **Overuse** (delay grew by [`OVERUSE_US`] or more, in one report or added up over several,
//!   or loss before FEC reached [`HEAVY_LOSS_PERMILLE`]): back off to [`BACKOFF`] × the lower of
//!   the target and the received rate, never below half the target in one step. A cut opens a
//!   hold of [`HOLD_US`] (no probing) and a ceiling at the rate the link delivered while congested:
//!   probing stops at [`CEILING_MARGIN`] × that ceiling for [`CEILING_US`].
//! - **No compounding:** the next cut waits until the last one is live in the encoder and one
//!   report interval has been measured at it (or [`ACTUATOR_TIMEOUT_US`] passed), and inside
//!   the hold it also needs the signal twice, and between the two the added-up growth stays above 0.
//! - **Unclear** (delay moved by [`UNSTEADY_US`] or more, either way): hold. Either the queue is
//!   draining, or the next report tells a new queue from noise.
//! - **Calm**: after the hold, probe up by [`PROBE_PER_S`] × the interval, at most
//!   [`MAX_PROBE_STEP`] per report.
//! - Moderate loss is Wi-Fi noise, not congestion: FEC covers it ([`fec_percent`]), the bitrate
//!   stays.
//!
//! The target stays in `[min, max]`. A cut smaller than [`MIN_CHANGE`] is not passed to the
//! encoder unless it reaches a bound. An encoder that cannot retarget live (each change is a
//! new encoder and an IDR) takes increases only every [`SLOW_INCREASE_INTERVAL_US`], in steps
//! of at least [`SLOW_MIN_INCREASE`] (or up to a bound or the ceiling).
//!
//! The client reports every [`LINK_FEEDBACK_INTERVAL_US`]. A client that stops reporting after
//! its first report (its uplink or telemetry stream stalled) gets a back-off to [`BACKOFF`] ×
//! the target every [`FEEDBACK_TIMEOUT_US`] of silence ([`RateController::on_silence`]); one
//! that never reported keeps the cap, since there is nothing to judge the link by. An encoder
//! that cannot retarget live takes a silence cut only [`SLOW_INCREASE_INTERVAL_US`] after the
//! last applied change (an IDR each), whatever reports came in between, so neither a stalled
//! uplink nor reports arriving just past the timeout cost an IDR every timeout.

use vetro_protocol::messages::{LINK_FEEDBACK_INTERVAL_US, LinkFeedback};

/// Queue growth that counts as congestion, in one report or added up. The noise of a report on a
/// healthy link reached 3.6 ms, and 4.6 ms added up over two at a stream start, before it went
/// back: 0.4 ms of margin. A queue keeps growing (#184).
pub const OVERUSE_US: i64 = 5_000;
/// A delay change over one report, up or down, that stops probing.
pub const UNSTEADY_US: u32 = 2_000;
/// Forgotten from the added-up growth, as a share of the time: 1 ÷ this (1000 ppm). Two clocks
/// drift apart by up to 500 ppm, which must not add up to a queue.
const DRIFT_DIVISOR: u32 = 1_000;
/// Loss before FEC (per mille) that counts as congestion even without a delay signal: above
/// this the 25 % FEC ceiling is close to overwhelmed.
pub const HEAVY_LOSS_PERMILLE: u16 = 100;
/// Back-off factor applied to the delivered rate.
pub const BACKOFF: f64 = 0.85;
/// Largest cut in one report: never below this fraction of the current target.
pub const MAX_BACKOFF_STEP: f64 = 0.5;
/// No probing for this long after a back-off.
pub const HOLD_US: u64 = 1_000_000;
/// After a cut, probing stops at this fraction of the rate the link delivered when congested…
pub const CEILING_MARGIN: f64 = 0.95;
/// …for this long; then it probes past it again.
pub const CEILING_US: u64 = 20_000_000;
/// A cut that has not gone live by then no longer blocks the next one.
pub const ACTUATOR_TIMEOUT_US: u64 = 2_000_000;
/// Probe rate: +8 % per second of calm link.
pub const PROBE_PER_S: f64 = 0.08;
/// Largest increase in one report.
pub const MAX_PROBE_STEP: f64 = 0.08;
/// Changes smaller than this fraction are not applied.
pub const MIN_CHANGE: f64 = 0.05;
/// Encoders without a live retarget: smallest increase worth an IDR…
pub const SLOW_MIN_INCREASE: f64 = 0.15;
/// …and the shortest time between two applied changes before an increase.
pub const SLOW_INCREASE_INTERVAL_US: u64 = 5_000_000;
/// No report for this long (five report intervals) after the first one: back off. Long enough
/// that one late report on a busy Wi-Fi uplink does not cut.
pub const FEEDBACK_TIMEOUT_US: u64 = 5 * LINK_FEEDBACK_INTERVAL_US as u64;
/// FEC parity bounds on Wi-Fi (section 7).
pub const FEC_MIN: u8 = 5;
pub const FEC_MAX: u8 = 25;
/// Lowest target, or the cap when the user sets less. The lowest bitrate whose picture was
/// measured (docs/performance/picture-quality.md). The price is a queue on a link that carries less.
const FLOOR_KBPS: u32 = 2_500;

/// What a report changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// New encoder bitrate, when one is due.
    pub bitrate_kbps: Option<u32>,
    /// FEC parity for the next frames.
    pub fec_percent: u8,
}

#[derive(Debug, Clone)]
pub struct RateController {
    target: f64,
    /// Last bitrate handed to the encoder.
    applied: u32,
    applied_us: u64,
    /// Bitrate the encoder produces frames at, and since when.
    live: u32,
    live_us: u64,
    min: u32,
    max: u32,
    live_retarget: bool,
    hold_until_us: u64,
    ceiling: Option<(f64, u64)>,
    last_overuse: bool,
    /// Delay growth added up since the last overuse, app-limited report or silence cut, never
    /// below 0.
    rise_us: i64,
    fec_percent: u8,
    /// When the last report arrived (or the last silence back-off); `None` before the first.
    last_report_us: Option<u64>,
}

impl RateController {
    /// Starts at `max_kbps`, the configured cap (the bitrate sent in `Configure`).
    /// `live_retarget`: the encoder applies a change in place (`Backend::retargets_live`).
    pub fn new(max_kbps: u32, live_retarget: bool) -> Self {
        Self {
            target: f64::from(max_kbps),
            applied: max_kbps,
            applied_us: 0,
            live: max_kbps,
            live_us: 0,
            min: FLOOR_KBPS.min(max_kbps),
            max: max_kbps,
            live_retarget,
            hold_until_us: 0,
            ceiling: None,
            last_overuse: false,
            rise_us: 0,
            fec_percent: 10,
            last_report_us: None,
        }
    }

    /// The bitrate last handed to the encoder.
    pub fn bitrate_kbps(&self) -> u32 {
        self.applied
    }

    pub fn fec_percent(&self) -> u8 {
        self.fec_percent
    }

    /// The bitrate the encoder is producing frames at now (from each sent frame).
    pub fn set_live(&mut self, kbps: u32, now_us: u64) {
        if kbps != self.live {
            self.live = kbps;
            self.live_us = now_us;
        }
    }

    /// Takes one client report, received at `now_us` (host clock); `sent_kbps` is what the
    /// host sent over the same interval.
    pub fn on_feedback(&mut self, fb: &LinkFeedback, now_us: u64, sent_kbps: u32) -> Decision {
        self.last_report_us = Some(now_us);
        self.fec_percent = fec_percent(fb.loss_permille);
        let decision = |s: &Self, b| Decision {
            bitrate_kbps: b,
            fec_percent: s.fec_percent,
        };
        if f64::from(sent_kbps) * 2.0 < f64::from(self.applied) {
            self.last_overuse = false;
            self.rise_us = 0;
            return decision(self, None);
        }
        let received = f64::from(fb.received_kbps);
        let interval = u64::from(fb.interval_us);
        let rise = (self.rise_us + i64::from(fb.delay_gradient_us)).max(0);
        self.rise_us = (rise - i64::from(fb.interval_us / DRIFT_DIVISOR)).max(0);
        let overuse = rise >= OVERUSE_US || fb.loss_permille >= HEAVY_LOSS_PERMILLE;
        if overuse {
            self.rise_us = 0;
            let measured_at_last_cut = (self.live == self.applied
                && now_us >= self.live_us.saturating_add(interval))
                || now_us >= self.applied_us.saturating_add(ACTUATOR_TIMEOUT_US);
            let allowed =
                measured_at_last_cut && (now_us >= self.hold_until_us || self.last_overuse);
            self.last_overuse = true;
            if allowed {
                // Never above what the encoder was told: a waiting increase is not a base.
                let base = self.target.min(f64::from(self.applied));
                let delivered = if received > 0.0 {
                    received.min(base)
                } else {
                    base
                };
                self.target = (delivered * BACKOFF).max(base * MAX_BACKOFF_STEP);
                self.hold_until_us = now_us.saturating_add(HOLD_US);
                self.ceiling = Some((delivered, now_us.saturating_add(CEILING_US)));
            }
        } else {
            // A queue still growing after an overuse keeps the signal: the next 5 ms may cut.
            self.last_overuse &= self.rise_us > 0;
            let steady = fb.delay_gradient_us.unsigned_abs() < UNSTEADY_US;
            if steady && now_us >= self.hold_until_us && interval > 0 {
                let secs = f64::from(fb.interval_us.min(1_000_000)) / 1e6;
                let probed = self.target * (1.0 + (PROBE_PER_S * secs).min(MAX_PROBE_STEP));
                self.target = match self.ceiling {
                    Some((c, until)) if now_us < until => {
                        probed.min((c * CEILING_MARGIN).max(self.target))
                    }
                    _ => probed,
                };
            }
        }
        self.target = self.target.clamp(f64::from(self.min), f64::from(self.max));

        // The clamp keeps the value inside u32.
        let next = self.target as u32;
        let cap = match self.ceiling {
            Some((c, until)) if now_us < until => Some((c * CEILING_MARGIN) as u32),
            _ => None,
        };
        let at_bound = next == self.min || next == self.max || Some(next) == cap;
        let step = f64::from(next.abs_diff(self.applied)) / f64::from(self.applied);
        let apply = if next < self.applied {
            at_bound || step >= MIN_CHANGE
        } else if next > self.applied {
            if self.live_retarget {
                at_bound || step >= MIN_CHANGE
            } else {
                (at_bound || step >= SLOW_MIN_INCREASE)
                    && now_us >= self.applied_us.saturating_add(SLOW_INCREASE_INTERVAL_US)
            }
        } else {
            false
        };
        if apply {
            self.applied = next;
            self.applied_us = now_us;
        }
        decision(self, apply.then_some(next))
    }

    /// Call often (the engine calls it per sent frame). After [`FEEDBACK_TIMEOUT_US`] without a
    /// report, and again after each further timeout, backs off to [`BACKOFF`] × the target and
    /// starts a hold; returns the new bitrate when it changed. Before the first report: `None`.
    /// Without a live retarget, a cut also waits [`SLOW_INCREASE_INTERVAL_US`] after the last
    /// applied change of any kind: each one is an IDR.
    pub fn on_silence(&mut self, now_us: u64) -> Option<u32> {
        let last = self.last_report_us?;
        if now_us < last.saturating_add(FEEDBACK_TIMEOUT_US)
            || (!self.live_retarget
                && now_us < self.applied_us.saturating_add(SLOW_INCREASE_INTERVAL_US))
        {
            return None;
        }
        self.last_report_us = Some(now_us);
        self.rise_us = 0;
        self.hold_until_us = now_us.saturating_add(HOLD_US);
        let base = self.target.min(f64::from(self.applied));
        self.target = (base * BACKOFF).max(f64::from(self.min));
        // Inside [min, max], so it fits a u32.
        let next = self.target as u32;
        (next < self.applied).then(|| {
            (self.applied, self.applied_us) = (next, now_us);
            next
        })
    }
}

/// Reed–Solomon parity for the measured loss: twice the loss, within [`FEC_MIN`]..=[`FEC_MAX`].
/// On USB tethering the engine sends none while no loss is reported (section 7).
pub fn fec_percent(loss_permille: u16) -> u8 {
    let twice_percent = u32::from(loss_permille).div_ceil(5);
    // Clamped to FEC_MAX, so it fits a u8.
    twice_percent.clamp(u32::from(FEC_MIN), u32::from(FEC_MAX)) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const MAX: u32 = 50_000;
    const TICK: u32 = 100_000; // 100 ms reports

    fn fb(delay_gradient_us: i32, loss_permille: u16, received_kbps: u32) -> LinkFeedback {
        LinkFeedback {
            interval_us: TICK,
            delay_gradient_us,
            loss_permille,
            received_kbps,
            frames_lost: 0,
        }
    }

    /// Feeds `n` equal reports with an instant encoder that uses its whole bitrate; returns
    /// every bitrate the encoder got.
    fn run(rc: &mut RateController, now: &mut u64, n: usize, f: &LinkFeedback) -> Vec<u32> {
        let mut out = Vec::new();
        for _ in 0..n {
            *now += u64::from(TICK);
            let sent = rc.bitrate_kbps();
            if let Some(b) = rc.on_feedback(f, *now, sent).bitrate_kbps {
                rc.set_live(b, *now);
                out.push(b);
            }
        }
        out
    }

    #[test]
    fn congestion_backs_off_below_the_delivered_rate() {
        let mut rc = RateController::new(MAX, true);
        let mut now = 0;
        // Link delivers 30 Mbit/s while queues grow.
        let cuts = run(&mut rc, &mut now, 1, &fb(5_000, 0, 30_000));
        assert_eq!(cuts, [25_500]); // 0.85 × 30 000
        // Still congested, report after report: keeps cutting, each step at most halving.
        let more = run(&mut rc, &mut now, 3, &fb(5_000, 0, 10_000));
        assert_eq!(more, [12_750, 8_500, 7_225]);
    }

    #[test]
    fn a_single_report_never_more_than_halves() {
        let mut rc = RateController::new(MAX, true);
        let d = rc.on_feedback(&fb(50_000, 0, 1), 100_000, MAX);
        assert_eq!(d.bitrate_kbps, Some(MAX / 2));
    }

    #[test]
    fn heavy_loss_is_congestion_moderate_loss_is_not() {
        let mut rc = RateController::new(MAX, true);
        let d = rc.on_feedback(&fb(0, 50, MAX), 100_000, MAX);
        assert_eq!(d.bitrate_kbps, None, "5 % loss: FEC, not a back-off");
        assert_eq!(d.fec_percent, 10);
        let d = rc.on_feedback(&fb(0, 150, MAX), 200_000, MAX);
        assert_eq!(d.bitrate_kbps, Some(42_500));
        assert_eq!(d.fec_percent, FEC_MAX);
        assert_eq!(
            rc.fec_percent(),
            FEC_MAX,
            "what the next frames are sent with"
        );
    }

    #[test]
    fn no_second_cut_before_the_first_is_live_and_measured() {
        let mut rc = RateController::new(MAX, false);
        assert_eq!(
            rc.on_feedback(&fb(5_000, 0, 30_000), 100_000, MAX)
                .bitrate_kbps,
            Some(25_500)
        );
        // The encoder still runs at 50 Mbit/s (replacement opening): more overuse is the old
        // rate's queue, not news.
        for t in 2..=4 {
            let d = rc.on_feedback(&fb(5_000, 0, 30_000), t * 100_000, MAX);
            assert_eq!(d.bitrate_kbps, None, "report {t}");
        }
        // Live at 450 ms; the report at 500 ms covers only 50 ms of it, the one at 600 ms is
        // the first whole interval at the new rate, and the signal persisted: cut again.
        rc.set_live(25_500, 450_000);
        assert_eq!(
            rc.on_feedback(&fb(5_000, 0, 20_000), 500_000, 25_500)
                .bitrate_kbps,
            None
        );
        assert_eq!(
            rc.on_feedback(&fb(5_000, 0, 20_000), 600_000, 25_500)
                .bitrate_kbps,
            Some(17_000)
        );
        // An actuator that never delivers stops blocking after the timeout.
        let d = rc.on_feedback(&fb(5_000, 0, 10_000), 600_000 + ACTUATOR_TIMEOUT_US, 25_500);
        assert_eq!(d.bitrate_kbps, Some(8_500));
    }

    #[test]
    fn inside_the_hold_a_lone_spike_does_not_cut() {
        let mut rc = RateController::new(MAX, true);
        let mut now = 0;
        run(&mut rc, &mut now, 1, &fb(5_000, 0, 40_000));
        let after_cut = rc.bitrate_kbps();
        run(&mut rc, &mut now, 1, &fb(0, 0, after_cut));
        assert!(run(&mut rc, &mut now, 1, &fb(5_000, 0, after_cut)).is_empty());
        assert_eq!(rc.bitrate_kbps(), after_cut);
    }

    #[test]
    fn a_still_screen_with_jitter_never_moves() {
        let mut rc = RateController::new(MAX, false);
        // Sending 300 kbit/s of cursor-sized frames while Wi-Fi jitter reads as 3 ms spikes
        // in every other report, for ten minutes.
        for i in 1..=6_000u64 {
            let g = if i % 2 == 0 { 3_000 } else { -1_000 };
            let d = rc.on_feedback(&fb(g, 20, 300), i * u64::from(TICK), 300);
            assert_eq!(d.bitrate_kbps, None, "report {i}");
        }
        assert_eq!(rc.bitrate_kbps(), MAX);
    }

    #[test]
    fn recovery_holds_at_the_ceiling_then_probes_up_in_bounded_steps_to_the_cap() {
        let mut rc = RateController::new(MAX, true);
        let mut now = 0;
        run(&mut rc, &mut now, 3, &fb(5_000, 0, 10_000));
        let low = rc.bitrate_kbps();
        let calm = |rc: &RateController| fb(0, 0, rc.bitrate_kbps());
        let mut last = low;
        let mut reached = None;
        for i in 0..600 {
            now += u64::from(TICK);
            let sent = rc.bitrate_kbps();
            if let Some(b) = rc.on_feedback(&calm(&rc), now, sent).bitrate_kbps {
                rc.set_live(b, now);
                assert!(
                    b > last && f64::from(b) <= f64::from(last) * 1.081,
                    "{last} → {b}"
                );
                // Below the congestion ceiling (0.95 × 10 000) for its 20 s.
                if i < 195 {
                    assert!(b <= 9_500, "report {i}: {b}");
                }
                last = b;
            }
            if rc.bitrate_kbps() == MAX && reached.is_none() {
                reached = Some(i);
            }
        }
        // 20 s at the ceiling, then 8 %/s from 9.5 to 50 Mbit/s: back at the cap within 45 s.
        assert!(reached.is_some_and(|i| i < 450), "{reached:?}");
    }

    #[test]
    fn draining_queue_holds() {
        let mut rc = RateController::new(MAX, true);
        let mut now = 0;
        run(&mut rc, &mut now, 1, &fb(5_000, 0, 20_000));
        now += 2 * HOLD_US;
        let held = rc.bitrate_kbps();
        assert!(run(&mut rc, &mut now, 50, &fb(-3_000, 0, held)).is_empty());
        assert_eq!(rc.bitrate_kbps(), held);
    }

    #[test]
    fn the_floor_does_not_follow_the_cap() {
        for (cap, floor) in [
            (500_000, 2_500),
            (15_000, 2_500),
            (2_500, 2_500),
            (1_000, 1_000),
        ] {
            let mut rc = RateController::new(cap, true);
            run(&mut rc, &mut 0, 100, &fb(9_000, 0, 1));
            assert_eq!(rc.bitrate_kbps(), floor, "congested, cap {cap}");

            let mut rc = RateController::new(cap, true);
            rc.on_feedback(&fb(0, 0, cap), 0, cap);
            for i in 1..100 {
                rc.on_silence(i * FEEDBACK_TIMEOUT_US);
            }
            assert_eq!(rc.bitrate_kbps(), floor, "silent, cap {cap}");
        }
    }

    #[test]
    fn a_zero_length_interval_probes_nothing() {
        let mut rc = RateController::new(MAX, true);
        rc.on_feedback(&fb(5_000, 0, 40_000), 0, MAX);
        let zero = LinkFeedback {
            interval_us: 0,
            ..fb(0, 0, 40_000)
        };
        assert_eq!(rc.on_feedback(&zero, 10 * HOLD_US, MAX).bitrate_kbps, None);
    }

    #[test]
    fn no_report_ever_holds_the_cap() {
        // An old client, or one whose reports never get through: nothing to judge the link by.
        let mut rc = RateController::new(MAX, true);
        for t in 0..1_000u64 {
            assert_eq!(rc.on_silence(t * 10_000), None);
        }
        assert_eq!(rc.bitrate_kbps(), MAX);
    }

    #[test]
    fn silence_after_a_report_backs_off_once_per_timeout() {
        let mut rc = RateController::new(MAX, true);
        rc.on_feedback(&fb(0, 0, MAX), 100_000, MAX);
        let last = 100_000 + FEEDBACK_TIMEOUT_US;
        assert_eq!(rc.on_silence(last - 1), None, "not yet");
        assert_eq!(rc.on_silence(last), Some(42_500), "0.85 × 50 000");
        assert_eq!(rc.on_silence(last + FEEDBACK_TIMEOUT_US - 1), None);
        assert_eq!(rc.on_silence(last + FEEDBACK_TIMEOUT_US), Some(36_125));
        // Down to the floor and no further.
        for i in 2..100 {
            rc.on_silence(last + i * FEEDBACK_TIMEOUT_US);
        }
        assert_eq!(rc.bitrate_kbps(), 2_500);
        // A report restarts the timer.
        let back = last + 99 * FEEDBACK_TIMEOUT_US + HOLD_US;
        rc.on_feedback(&fb(0, 0, 2_500), back, 2_500);
        assert_eq!(rc.on_silence(back + FEEDBACK_TIMEOUT_US - 1), None);
        // Calm reports probe back up from the floor.
        let mut now = back;
        for _ in 0..100 {
            now += u64::from(TICK);
            let sent = rc.bitrate_kbps();
            if let Some(b) = rc.on_feedback(&fb(0, 0, sent), now, sent).bitrate_kbps {
                rc.set_live(b, now);
            }
        }
        assert!(rc.bitrate_kbps() > MAX / 10, "{}", rc.bitrate_kbps());
    }

    #[test]
    fn silence_on_a_slow_encoder_costs_at_most_one_idr_per_five_seconds() {
        // QSV/AMF/MF: every change is a new encoder and an IDR. The engine calls `on_silence`
        // for every frame (every 16 ms here); the timeline starts at 10 s, well after the
        // controller's start. Returns (times of the silence cuts, every applied change).
        const START: u64 = 10_000_000;
        let run = |live_retarget: bool, reports: &dyn Fn(u64) -> Option<LinkFeedback>| {
            let mut rc = RateController::new(MAX, live_retarget);
            let (mut cuts, mut changes) = (Vec::new(), 0);
            for t in (START..=START + 10_000_000).step_by(16_000) {
                if let Some(f) = reports(t - START) {
                    let sent = rc.bitrate_kbps();
                    if let Some(b) = rc.on_feedback(&f, t, sent).bitrate_kbps {
                        rc.set_live(b, t);
                        changes += 1;
                    }
                }
                if let Some(b) = rc.on_silence(t) {
                    rc.set_live(b, t);
                    cuts.push(t - START);
                    changes += 1;
                }
            }
            (rc, cuts, changes)
        };
        let first_only = |t: u64| (t == 0).then(|| fb(0, 0, MAX));

        // 10 s of silence after one report: a cut at the first timeout, the next 5 s later
        // (both on a frame tick), instead of one per timeout.
        let (mut rc, cuts, _) = run(false, &first_only);
        assert_eq!(cuts, [512_000, 5_520_000]);
        assert_eq!(rc.bitrate_kbps(), 36_125, "0.85² × 50 000");
        // After a report the timeout runs again, and the spacing still holds.
        let back = START + 10_200_000;
        rc.on_feedback(&fb(0, 0, 36_125), back, 36_125);
        assert_eq!(rc.on_silence(back + FEEDBACK_TIMEOUT_US), Some(30_706));
        // A live encoder keeps cutting every timeout (512 ms: rounded up to a frame).
        assert_eq!(run(true, &first_only).1.len(), 19);

        // Calm reports every 600 ms, just past the timeout (Wi-Fi power save): each report
        // used to start a new "first" silence cut (16 IDRs, 50 000 → 3 710). Now 2 IDRs.
        let late = |t: u64| (t % 600_000 < 16_000).then(|| fb(0, 0, MAX));
        let (rc, cuts, changes) = run(false, &late);
        assert_eq!((cuts.len(), changes), (2, 2), "{cuts:?}");
        assert!(rc.bitrate_kbps() >= 36_125, "{}", rc.bitrate_kbps());

        // An overuse cut at 400 ms, then silence: the silence cut waits 5 s after that IDR
        // (it used to follow 512 ms later).
        let overuse = |t: u64| match t {
            0 => Some(fb(0, 0, MAX)),
            400_000 => Some(fb(5_000, 0, 40_000)),
            _ => None,
        };
        let (_, cuts, changes) = run(false, &overuse);
        assert_eq!(changes, 1 + cuts.len());
        assert!(cuts[0] >= 400_000 + SLOW_INCREASE_INTERVAL_US, "{cuts:?}");
    }

    #[test]
    fn a_report_taken_before_the_silence_check_prevents_a_false_cut() {
        // The host loop stalled 600 ms with a report waiting: taking it first (the engine drains
        // its telemetry before `on_silence`) leaves nothing to cut; checking first would cut.
        let stalled = |drain_first: bool| {
            let mut rc = RateController::new(MAX, true);
            rc.on_feedback(&fb(0, 0, MAX), 100_000, MAX);
            let now = 700_000;
            if drain_first {
                rc.on_feedback(&fb(0, 0, MAX), now, MAX);
            }
            rc.on_silence(now)
        };
        assert_eq!(stalled(true), None);
        assert_eq!(stalled(false), Some(42_500));
    }

    #[test]
    fn fec_follows_loss_within_bounds() {
        assert_eq!(fec_percent(0), FEC_MIN);
        assert_eq!(fec_percent(30), 6); // 3 % loss → 6 %
        assert_eq!(fec_percent(100), 20);
        assert_eq!(fec_percent(1000), FEC_MAX);
    }

    /// A link of `capacity` kbit/s with a FIFO queue, reports every 100 ms, and an encoder
    /// whose retarget takes `delay_us` (one replacement in flight, the newest target next, as
    /// `FfmpegEncoder` does). Returns (applied changes, lowest live rate after `settle_us`,
    /// live rate at the end, longest queue in seconds).
    fn simulate(
        live_retarget: bool,
        delay_us: u64,
        capacity: impl Fn(u64) -> f64,
        secs: u64,
        settle_us: u64,
    ) -> (usize, f64, f64, f64) {
        let mut rc = RateController::new(MAX, live_retarget);
        let (mut live, mut queue_bits, mut delay_s) = (f64::from(MAX), 0.0f64, 0.0f64);
        let mut pending: Option<(u64, u32)> = None;
        let mut want: Option<u32> = None;
        let (mut changes, mut lowest, mut peak) = (0, f64::MAX, 0.0f64);
        let dt = f64::from(TICK) / 1e6;
        for i in 1..=secs * 10 {
            let now = i * u64::from(TICK);
            let c = capacity(now);
            queue_bits = (queue_bits + (live - c) * 1000.0 * dt).max(0.0);
            let received = if queue_bits > 0.0 { c } else { live.min(c) };
            let new_delay = queue_bits / (c * 1000.0);
            let g = ((new_delay - delay_s) * 1e6) as i32;
            delay_s = new_delay;
            peak = peak.max(delay_s);
            let report = LinkFeedback {
                interval_us: TICK,
                delay_gradient_us: g,
                loss_permille: 0,
                received_kbps: received as u32,
                frames_lost: 0,
            };
            if let Some(b) = rc.on_feedback(&report, now, live as u32).bitrate_kbps {
                want = Some(b);
            }
            if pending.is_none()
                && let Some(b) = want.take()
                && b != live as u32
            {
                pending = Some((now + delay_us, b));
            }
            if let Some((at, b)) = pending
                && now >= at
            {
                live = f64::from(b);
                rc.set_live(b, now);
                changes += 1;
                pending = None;
            }
            if now >= settle_us {
                lowest = lowest.min(live / c);
            }
        }
        (changes, lowest, live, peak)
    }

    #[test]
    fn a_slow_actuator_on_a_capped_link_neither_undershoots_nor_thrashes() {
        // QSV-like: 200 ms per retarget, each one an IDR. 30 Mbit/s link, 2 minutes.
        let (idrs, lowest, ..) = simulate(false, 200_000, |_| 30_000.0, 120, 3_000_000);
        eprintln!("slow actuator: {idrs} IDRs in 2 min, lowest live {lowest:.3} × capacity");
        assert!(
            lowest >= BACKOFF * 0.99,
            "live fell to {lowest:.2} × capacity"
        );
        assert!(idrs <= 2 * 10, "{idrs} IDRs in 2 minutes");
        // A live actuator (NVENC, 20 ms) on the same link.
        let (_, lowest, ..) = simulate(true, 20_000, |_| 30_000.0, 120, 3_000_000);
        assert!(
            lowest >= BACKOFF * 0.99,
            "live fell to {lowest:.2} × capacity"
        );
    }

    /// The queue when the first report of a delay rise cuts. Waiting for a second one (tried for
    /// #173) costs up to 43 ms more, worst just above 0.7 × the target.
    #[test]
    fn a_congested_link_is_cut_at_the_first_report() {
        for (kbps, bound_s) in [
            (10_000.0, 1.726),
            (30_000.0, 0.201),
            (36_000.0, 0.118),
            (45_000.0, 0.034),
        ] {
            let (.., peak) = simulate(false, 200_000, |_| kbps, 20, 0);
            eprintln!("{kbps} kbit/s link: {:.0} ms of queue", peak * 1e3);
            assert!(peak <= bound_s, "{kbps} kbit/s: {peak:.3} s");
        }
    }

    /// With a 2 ms rise per report as the rule, a link 1 % too slow was never cut (#184): its
    /// queue grew by 1 ms per report, to 200 ms in 20 s. The rises add up now.
    #[test]
    fn a_link_just_under_the_bitrate_is_cut_too() {
        for (kbps, bound_s) in [(48_000.0, 0.017), (49_000.0, 0.011), (49_500.0, 0.009)] {
            let (.., peak) = simulate(false, 200_000, |_| kbps, 20, 0);
            eprintln!("{kbps} kbit/s link: {:.1} ms of queue", peak * 1e3);
            assert!(peak <= bound_s, "{kbps} kbit/s: {peak:.4} s");
        }
    }

    /// 45 Mbit/s, then 36.5 within the hold of the first cut. At the new bitrate the queue grows
    /// by just under 5 ms per report; the second cut must not wait for the end of the hold.
    #[test]
    fn a_second_drop_inside_the_hold_is_cut_inside_the_hold() {
        for (drop_us, bound_s) in [(200_000, 0.085), (400_000, 0.048)] {
            let link = |now| if now <= drop_us { 45_000.0 } else { 36_500.0 };
            let (.., peak) = simulate(false, 200_000, link, 20, 0);
            eprintln!("second drop at {drop_us} us: {:.1} ms of queue", peak * 1e3);
            assert!(peak <= bound_s, "second drop at {drop_us} us: {peak:.4} s");
        }
    }

    /// Two clocks 500 ppm apart (Android slewing its clock) are not a queue.
    #[test]
    fn clock_drift_never_cuts() {
        let mut rc = RateController::new(MAX, true);
        assert!(run(&mut rc, &mut 0, 6_000, &fb(50, 0, MAX)).is_empty());
    }

    #[test]
    fn a_rise_is_forgotten_after_an_app_limited_report_or_a_silence_cut() {
        let rise = fb(3_000, 0, MAX);
        let mut rc = RateController::new(MAX, true);
        rc.on_feedback(&rise, 100_000, MAX);
        rc.on_feedback(&fb(0, 0, 300), 200_000, 300);
        let d = rc.on_feedback(&rise, 300_000, MAX);
        assert_eq!(d.bitrate_kbps, None, "3 ms before the still screen");
        // Without a break the same two rises are 6 ms.
        let d = rc.on_feedback(&rise, 400_000, MAX);
        assert_eq!(d.bitrate_kbps, Some(42_500));

        let mut rc = RateController::new(MAX, true);
        rc.on_feedback(&rise, 100_000, MAX);
        assert_eq!(rc.on_silence(100_000 + FEEDBACK_TIMEOUT_US), Some(42_500));
        rc.set_live(42_500, 600_000);
        // After the hold and one interval at the new rate, so that a cut is allowed.
        let d = rc.on_feedback(&rise, 600_000 + HOLD_US, 42_500);
        assert_eq!(d.bitrate_kbps, None, "3 ms before the silence");
    }

    /// `(delay gradient in µs, sent, received kbit/s)` of one report.
    type Recorded = (i32, u32, u32);

    /// Feeds recorded reports to a controller whose cap is the bitrate of that moment; returns
    /// the first report that cut.
    fn first_cut(bitrate: u32, reports: &[Recorded]) -> Option<usize> {
        let mut rc = RateController::new(bitrate, false);
        reports
            .iter()
            .zip(1u64..)
            .position(|(&(g, sent, received), i)| {
                rc.on_feedback(&fb(g, 0, received), i * u64::from(TICK), sent)
                    .bitrate_kbps
                    .is_some()
            })
    }

    /// #184: the reports around the 13 cuts without a queue, of the 17 in two tablet runs with a
    /// moving window (2026-12-23, Wi-Fi, no loss). The fourth report cut in each: a rise of
    /// 2.0–3.6 ms that did not go on.
    #[test]
    fn recorded_delay_noise_does_not_cut() {
        #[rustfmt::skip]
        let cuts: [(u32, [Recorded; 5]); 13] = [
            (50000, [(0, 2240, 210), (-44382, 30364, 30929), (1896, 29616, 26791), (2817, 25053, 25342), (-940, 23688, 22581)]),
            (25000, [(665, 19024, 22117), (-140, 24229, 20672), (-463, 22126, 22392), (2078, 18654, 21049), (-806, 17490, 18617)]),
            (27501, [(969, 26032, 26017), (-1308, 24452, 26437), (-834, 24712, 22930), (2036, 20509, 20773), (-989, 22142, 21661)]),
            (47408, [(-928, 35512, 33748), (-60, 30396, 31566), (177, 44141, 42756), (2077, 32544, 33378), (-1885, 39526, 37724)]),
            (31709, [(123, 28944, 30991), (-806, 20978, 22115), (-556, 24482, 23664), (2498, 22933, 22415), (-1502, 25456, 23536)]),
            (19052, [(140, 14446, 14239), (-22, 13875, 13624), (-632, 15926, 15412), (3578, 14401, 15123), (-3430, 14334, 12824)]),
            (12854, [(3, 9954, 10119), (270, 12216, 13116), (-476, 13081, 12780), (2111, 12447, 11679), (-1860, 10213, 11349)]),
            (9927, [(22, 9178, 9400), (-188, 7672, 7511), (244, 7876, 7689), (2358, 7271, 7493), (-2793, 9395, 8606)]),
            (6369, [(1166, 4945, 4606), (-2190, 5595, 5555), (-361, 5322, 5240), (2208, 5596, 5417), (-1408, 6632, 6301)]),
            (50000, [(1617, 37196, 38868), (-559, 41202, 38990), (-381, 33162, 36146), (2708, 29707, 32485), (-1426, 36468, 32897)]),
            (32846, [(-1133, 21925, 20774), (581, 24789, 26568), (-435, 24773, 25244), (2803, 26422, 24455), (-2441, 27539, 27558)]),
            (23232, [(-378, 19818, 18221), (-269, 19084, 20024), (288, 18300, 17200), (2945, 16301, 18363), (-3288, 17464, 15803)]),
            (23621, [(53, 21097, 20961), (589, 22058, 22589), (-1959, 21448, 21117), (2389, 17629, 18219), (-134, 22733, 23712)]),
        ];
        for (bitrate, reports) in &cuts {
            assert_eq!(
                first_cut(*bitrate, reports),
                None,
                "{bitrate} kbit/s: {reports:?}"
            );
        }
    }

    /// The other 4 cuts of those runs: frames queued for 23–41 ms. Each is cut at the first
    /// report of the rise, the same one as with the 2 ms rule before #184.
    #[test]
    fn a_recorded_queue_is_cut_at_the_first_report() {
        #[rustfmt::skip]
        let cuts: [(u32, [Recorded; 5], usize); 4] = [
            (27612, [(944, 26697, 22722), (8373, 20152, 17232), (-2856, 21309, 28099), (6182, 29309, 20498), (2681, 25466, 25909)], 1),
            (17423, [(7070, 15694, 11787), (-7797, 12830, 18697), (-1350, 15925, 12495), (6660, 17290, 19318), (-3084, 17879, 17207)], 0),
            (17444, [(905, 15563, 18585), (-1504, 11650, 12441), (655, 15914, 6999), (16554, 16594, 21059), (-9840, 16771, 17359)], 3),
            (14827, [(1472, 14881, 11298), (-990, 11976, 15760), (8437, 15824, 9976), (11837, 11941, 14463), (1736, 11546, 3414)], 2),
        ];
        for (bitrate, reports, at) in &cuts {
            assert_eq!(
                first_cut(*bitrate, reports),
                Some(*at),
                "{bitrate} kbit/s: {reports:?}"
            );
        }
    }

    #[test]
    fn recovery_after_the_link_widens_is_bounded() {
        // 10 Mbit/s for 10 s, then 40 Mbit/s: back near the new capacity within 45 s.
        let cap = |now: u64| if now < 10_000_000 { 10_000.0 } else { 40_000.0 };
        let (_, _, end, _) = simulate(false, 200_000, cap, 55, u64::MAX);
        assert!(end >= 0.8 * 40_000.0, "ended at {end}");
    }

    proptest! {
        /// Noise never adds up to a cut: the sum is at most the delay now minus its lowest value.
        #[test]
        fn a_delay_within_a_5_ms_band_never_cuts(
            live_retarget in any::<bool>(),
            delays in proptest::collection::vec(0..OVERUSE_US as i32, 2..300),
        ) {
            let mut rc = RateController::new(MAX, live_retarget);
            for (d, i) in delays.windows(2).zip(1u64..) {
                let report = fb(d[1] - d[0], 0, MAX);
                let cut = rc.on_feedback(&report, i * u64::from(TICK), MAX).bitrate_kbps;
                prop_assert_eq!(cut, None, "report {}", i);
            }
        }

        /// Whatever the client reports, in any order and with any silence, the bitrate stays
        /// between the floor (or the cap, when that is lower) and the cap, and every applied
        /// step is within the documented limits.
        #[test]
        fn any_trace_stays_bounded(
            live_retarget in any::<bool>(),
            cap in prop_oneof![1_000u32..5_000, 1_000u32..=500_000],
            trace in proptest::collection::vec(
                (0u32..=2_000_000, any::<i32>(), 0u16..=1000, any::<u32>(), 0u64..=3_000_000, any::<u32>()),
                1..200,
            )
        ) {
            let mut rc = RateController::new(cap, live_retarget);
            let bounds = cap.min(2_500)..=cap;
            let mut now = 0u64;
            for (interval_us, g, loss, rx, dt, sent) in trace {
                now += dt;
                if let Some(b) = rc.on_silence(now) {
                    rc.set_live(b, now);
                }
                let before = rc.bitrate_kbps();
                prop_assert!(bounds.contains(&before), "{} after silence", before);
                let f = LinkFeedback {
                    interval_us,
                    delay_gradient_us: g,
                    loss_permille: loss,
                    received_kbps: rx,
                    frames_lost: 0,
                };
                let d = rc.on_feedback(&f, now, sent);
                if let Some(b) = d.bitrate_kbps {
                    rc.set_live(b, now);
                }
                let after = rc.bitrate_kbps();
                prop_assert!(bounds.contains(&after), "{} after a report", after);
                prop_assert!((FEC_MIN..=FEC_MAX).contains(&d.fec_percent));
                prop_assert_eq!(d.bitrate_kbps.is_some(), after != before);
                // Steps are measured against the internal target, which the applied value
                // lags while an increase waits, hence the slack.
                prop_assert!(f64::from(after) >= f64::from(before) * MAX_BACKOFF_STEP * 0.95 - 1.0);
                if live_retarget {
                    prop_assert!(f64::from(after) <= f64::from(before) * 1.14 + 1.0);
                }
            }
        }
    }
}
