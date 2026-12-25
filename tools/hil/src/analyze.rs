//! From parsed files to the numbers of the summary: per-stage percentiles (ARCHITECTURE section
//! 4), clock alignment, the extra measurements M1-11 owes, the performance gate and the
//! five-run baseline (ADR-0012, amended by ADR-0018).

use crate::parse::{Bench, ClockSample, Guard, HostFrame, Motion, Setup, Telemetry};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Nearest-rank percentiles (the method of `bench/m0-baseline.md`), in the input's unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pct {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

pub fn percentiles(v: &mut [f64]) -> Option<Pct> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let at = |p: usize| v[(v.len() * p).div_ceil(100).max(1) - 1];
    Some(Pct {
        n: v.len(),
        p50: at(50),
        p95: at(95),
        p99: at(99),
        max: v[v.len() - 1],
    })
}

fn median(v: &mut [f64]) -> Option<f64> {
    percentiles(v).map(|p| p.p50)
}

/// The stages, in pipeline order (ms). `send` is fragmenting and queueing into quinn;
/// `client_queue` is reassembly-complete to decoder input, the client's tokio hot path (PR #36).
/// `transport` runs from "every datagram queued" (`send_us`) to "frame complete" on the client.
pub const STAGES: [&str; 8] = [
    "capture",
    "encode",
    "send",
    "transport",
    "client_queue",
    "decode",
    "present",
    "total",
];
const TRANSPORT: usize = 3;
const TOTAL: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Usb,
    Wifi,
}

impl Transport {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "usb" => Some(Self::Usb),
            "wifi" => Some(Self::Wifi),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Usb => "usb",
            Self::Wifi => "wifi",
        }
    }
}

/// Budget p50 of ARCHITECTURE section 4 (ms); `None` where section 4 has no row.
pub fn budget_p50_ms(t: Transport, stage: &str) -> Option<f64> {
    match (stage, t) {
        ("capture", _) => Some(1.5),
        ("encode" | "decode" | "present", _) => Some(5.0),
        ("transport", Transport::Usb) => Some(1.5),
        ("transport", Transport::Wifi) => Some(6.0),
        _ => None,
    }
}

/// The client's clock-sync window (`vetro_client::clock::WINDOW`), replayed here.
const CLIENT_WINDOW: usize = 8;
/// A drift is fitted only over at least this span.
const MIN_FIT_SPAN_US: u64 = 5_000_000;

/// The offline clock alignment of one session: a line through the low-RTT samples (RTT at most
/// 2 × min RTT + 50 µs), so drift is corrected. Each kept sample is off by at most its RTT / 2,
/// so the fit is within min RTT + 25 µs in the worst case (ADR-0018 point 4).
#[derive(Debug, Clone, PartialEq)]
pub struct ClockFit {
    offset0_us: f64,
    slope: f64,
    pub drift_ppm: Option<f64>,
    pub samples: usize,
    pub min_rtt_us: u64,
    /// |the client's live estimate − the fit| just before each next sample (µs): the error the
    /// client's minimum-RTT-of-8 filter carries, including drift since its chosen sample.
    pub live_error_us: Vec<f64>,
}

impl ClockFit {
    /// `host_us ≈ client_us + offset_at(client_us)`.
    pub fn offset_at(&self, client_us: u64) -> f64 {
        self.offset0_us + self.slope * client_us as f64
    }
}

pub fn fit_clock(samples: &[ClockSample]) -> Option<ClockFit> {
    let mut s = samples.to_vec();
    s.sort_by_key(|x| x.client_us);
    let min_rtt_us = s.iter().map(|x| x.rtt_us).min()?;
    let good: Vec<_> = s
        .iter()
        .filter(|x| x.rtt_us <= min_rtt_us.saturating_mul(2).saturating_add(50))
        .collect();
    let span = good[good.len() - 1].client_us - good[0].client_us;
    let (offset0_us, slope, drift_ppm) = if good.len() >= 3 && span >= MIN_FIT_SPAN_US {
        // Least squares around the means, so large clock values keep their precision.
        let n = good.len() as f64;
        let mt = good.iter().map(|x| x.client_us as f64).sum::<f64>() / n;
        let mo = good.iter().map(|x| x.offset_us as f64).sum::<f64>() / n;
        let (sxx, sxy) = good.iter().fold((0.0, 0.0), |(xx, xy), x| {
            let dt = x.client_us as f64 - mt;
            (xx + dt * dt, xy + dt * (x.offset_us as f64 - mo))
        });
        let b = sxy / sxx;
        (mo - b * mt, b, Some(b * 1e6))
    } else {
        let best = s.iter().min_by_key(|x| x.rtt_us)?;
        (best.offset_us as f64, 0.0, None)
    };
    let mut fit = ClockFit {
        offset0_us,
        slope,
        drift_ppm,
        samples: s.len(),
        min_rtt_us,
        live_error_us: Vec::new(),
    };
    for i in 1..s.len() {
        let window = &s[i.saturating_sub(CLIENT_WINDOW)..i];
        let live = window.iter().min_by_key(|x| x.rtt_us)?;
        let at = s[i].client_us;
        fit.live_error_us
            .push((live.offset_us as f64 - fit.offset_at(at)).abs());
    }
    Some(fit)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClockSummary {
    pub samples: usize,
    pub min_rtt_us: u64,
    /// The largest per-session min RTT: R of ADR-0018's clock-aligned floor.
    pub max_min_rtt_us: u64,
    /// Of the session with the most samples.
    pub drift_ppm: Option<f64>,
    pub live_error_us: Option<Pct>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Keyframes {
    /// After each session's warm-up, so the opening IDR is not counted.
    pub count: usize,
    pub per_minute: f64,
    /// Every change is a new encoder and an IDR on QSV/AMF/MF (ARCHITECTURE section 7).
    pub bitrate_changes_per_minute: f64,
    /// Median keyframe size / median other-frame size.
    pub size_ratio: Option<f64>,
    pub transport_key: Option<Pct>,
    pub transport_other: Option<Pct>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rate {
    pub cap_kbps: u32,
    /// Median encoder bitrate over the second half of the run.
    pub settled_kbps: f64,
    pub cuts: usize,
    /// Highest rate the client reported receiving: a lower bound of the link capacity.
    pub received_max_kbps: Option<u32>,
    pub mean_loss_permille: Option<f64>,
    pub frames_lost: u64,
    /// Every cut, in order; `cuts` is their number.
    pub cut_list: Vec<Cut>,
    /// Encoder bitrate averaged over time, and its lowest value.
    pub mean_kbps: f64,
    pub lowest_kbps: u32,
    /// Time at less than half of the cap, and the time all of this covers.
    pub under_half_s: f64,
    pub seconds: f64,
    /// Encoded video sent, averaged over time.
    pub sent_kbps: f64,
    /// Client reports, and those rate control could act on (not [`app_limited`]).
    pub reports: usize,
    pub busy_reports: usize,
}

/// A fall of the encoder's bitrate, at the first frame that has it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cut {
    pub session: u32,
    /// From the session's first frame.
    pub at_s: f64,
    pub from_kbps: u32,
    pub to_kbps: u32,
}

/// Rate control holds on a report whose interval sent less than half the bitrate, whatever the
/// link does (`vetro_encode::rate`; a test checks the copy).
pub fn app_limited(sent_kbps: u64, bitrate_kbps: u32) -> bool {
    sent_kbps.saturating_mul(2) < u64::from(bitrate_kbps)
}

/// Reports closer together than this share one measurement of the sent rate (the engine's
/// `Sent`: half a report interval).
const SENT_WINDOW_US: u64 = 50_000;

/// Reports of one session, and those that were not app-limited: the engine's rule replayed from
/// its own frame records (bytes sent since the last report, against the last frame's bitrate).
/// For up to about 200 ms after a change the engine already compares with the new bitrate.
fn busy_reports(t: &Telemetry, session: u32, frames: &[&HostFrame]) -> (usize, usize) {
    let mut at: Vec<u64> = t
        .link
        .iter()
        .filter(|l| l.session == session)
        .map(|l| l.host_us)
        .collect();
    at.sort_unstable();
    let (mut since, mut bytes, mut kbps, mut next, mut busy) =
        (frames[0].capture_us, 0u64, 0u64, 0, 0);
    for &now in &at {
        while next < frames.len() && frames[next].send_us <= now {
            bytes += u64::from(frames[next].encoded_bytes);
            next += 1;
        }
        let dt = now.saturating_sub(since);
        if dt >= SENT_WINDOW_US {
            kbps = bytes * 8_000 / dt;
            (bytes, since) = (0, now);
        }
        let bitrate = frames[next.saturating_sub(1)].bitrate_kbps;
        busy += usize::from(!app_limited(kbps, bitrate));
    }
    (at.len(), busy)
}

/// A frame is slow above this transport time.
pub const SLOW_MS: f64 = 20.0;
/// Slow frames sent at most this long after the previous one belong together.
pub const EPISODE_GAP_US: u64 = 400_000;
/// Fewer slow frames than this together are no episode.
pub const EPISODE_FRAMES: usize = 40;
/// Frames sent this close before or after an episode are left out with it.
pub const EPISODE_MARGIN_US: u64 = 100_000;

/// A stretch of slow transport (#154): at least [`EPISODE_FRAMES`] frames over [`SLOW_MS`], each
/// sent at most [`EPISODE_GAP_US`] after the one before it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Episode {
    pub session: u32,
    /// From the session's first frame to the first slow one.
    pub start_s: f64,
    /// From the first slow frame to the last.
    pub seconds: f64,
    pub slow_frames: usize,
    pub peak_ms: f64,
}

/// The episodes in `frames` (send time, transport in ms; one `session`, in send order), and the
/// transport of the frames outside them.
fn episodes(session: u32, first_us: u64, frames: &[(u64, f64)]) -> (Vec<Episode>, Vec<f64>) {
    let slow: Vec<_> = frames.iter().copied().filter(|f| f.1 > SLOW_MS).collect();
    let runs: Vec<_> = slow
        .chunk_by(|a, b| b.0.saturating_sub(a.0) <= EPISODE_GAP_US)
        .filter(|r| r.len() >= EPISODE_FRAMES)
        .collect();
    let inside = |t: u64| {
        runs.iter().any(|r| {
            t.saturating_add(EPISODE_MARGIN_US) >= r[0].0
                && t <= r[r.len() - 1].0.saturating_add(EPISODE_MARGIN_US)
        })
    };
    let outside = frames.iter().filter(|f| !inside(f.0)).map(|f| f.1);
    let outside = outside.collect();
    let list = runs.iter().map(|r| Episode {
        session,
        start_s: r[0].0.saturating_sub(first_us) as f64 / 1e6,
        seconds: (r[r.len() - 1].0 - r[0].0) as f64 / 1e6,
        slow_frames: r.len(),
        peak_ms: r.iter().map(|f| f.1).fold(0.0, f64::max),
    });
    (list.collect(), outside)
}

/// A P-frame under this part of the size expected of it is shrunken (#218).
pub const SHRUNKEN: f64 = 0.0;
/// Two runs whose mean P-frame sizes differ by more than this are not compared (ADR-0026).
pub const MEAN_MARGIN: f64 = f64::INFINITY;

/// The sizes of a run's P-frames after the warm-up. On the same moving picture QSV sends either
/// normal frames or, after a new encoder's first keyframe, frames about 30 times smaller (#218).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameSizes {
    /// What the gate and the baseline writer compare.
    pub mean_bytes: f64,
    /// p95 of the P-frames: the normal size as long as 5 % of them are not shrunken.
    pub normal_bytes: f64,
    /// Share (0 to 1) of the P-frames under [`SHRUNKEN`] × the normal size, or × the bitrate's
    /// budget per frame where a cut made that smaller. For information only.
    pub shrunken: f64,
}

/// Why a run with this mean P-frame size is not compared with `base`, the size of `whose` run.
fn not_comparable(run: f64, base: f64, whose: &str) -> Option<String> {
    ((run - base).abs() > MEAN_MARGIN * base).then(|| {
        format!(
            "not comparable: the mean P-frame is {run:.0} B, {whose} {base:.0} B (over {:.0} % apart, ADR-0026)",
            100.0 * MEAN_MARGIN
        )
    })
}

/// The frame sizes, and `total` over the frames that are not shrunken. `frames`: with their
/// `total` in ms where it is known.
fn frame_sizes(
    frames: &[(&HostFrame, Option<f64>)],
    fps: Option<f64>,
) -> (FrameSizes, Option<Pct>) {
    let mut p_bytes: Vec<f64> = frames
        .iter()
        .filter(|(h, _)| !h.keyframe)
        .map(|(h, _)| f64::from(h.encoded_bytes))
        .collect();
    let normal_bytes = percentiles(&mut p_bytes).map_or(0.0, |p| p.p95);
    let shrunken = |h: &HostFrame| {
        let budget = fps.map_or(f64::INFINITY, |f| f64::from(h.bitrate_kbps) * 125.0 / f);
        !h.keyframe && f64::from(h.encoded_bytes) < SHRUNKEN * normal_bytes.min(budget)
    };
    let count = frames.iter().filter(|(h, _)| shrunken(h)).count();
    let mut full: Vec<f64> = frames
        .iter()
        .filter(|(h, _)| !shrunken(h))
        .filter_map(|(_, total)| *total)
        .collect();
    let n = p_bytes.len().max(1) as f64;
    let sizes = FrameSizes {
        mean_bytes: p_bytes.iter().sum::<f64>() / n,
        normal_bytes,
        shrunken: count as f64 / n,
    };
    (sizes, percentiles(&mut full))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    /// In [`STAGES`] order, ms.
    pub stages: Vec<(&'static str, Option<Pct>)>,
    pub host_frames: usize,
    pub client_frames: usize,
    /// Host frames with a client record.
    pub matched: usize,
    /// Host frames, and those with a client record, captured after the warm-up: what the
    /// stages can hold (ADR-0018 completeness).
    pub measured_host: usize,
    pub measured_matched: usize,
    /// Host frames per second after the warm-up.
    pub fps: Option<f64>,
    pub drops: Drops,
    pub skipped_lines: usize,
    pub seconds: f64,
    pub clock: Option<ClockSummary>,
    /// Transport minus its fastest frame (ms): queueing anywhere on the path, so an upper bound
    /// of the host send-queue delay (ARCHITECTURE section 9).
    pub queueing: Option<Pct>,
    pub episodes: Vec<Episode>,
    /// Transport (ms) of the frames outside the episodes. For comparing runs; never gated. The
    /// transport stage's `n` minus this one's is the number of frames left out.
    pub transport_outside: Option<Pct>,
    pub sizes: FrameSizes,
    /// `total` (ms) without the shrunken frames. For comparing runs; never gated.
    pub total_full: Option<Pct>,
    pub keyframes: Keyframes,
    pub rate: Option<Rate>,
    pub silence: Silence,
}

/// Telemetry records the engine and the client could not queue (ADR-0018). `None`: no counter
/// in the file (the engine, or the client of some session, is older than ADR-0018).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Drops {
    pub host: Option<u64>,
    pub client: Option<u64>,
}

impl Drops {
    pub fn total(&self) -> Option<u64> {
        Some(self.host? + self.client?)
    }
}

fn ms(from_us: f64, to_us: f64) -> f64 {
    (to_us - from_us) / 1000.0
}

/// Frames captured in the first `warmup_us` of each session (connection, first IDR, first rate
/// decisions) are left out of the stage percentiles.
pub fn analyze(t: &Telemetry, warmup_us: u64) -> Analysis {
    let sessions = sessions(t);
    let clients: HashMap<_, _> = t
        .client
        .iter()
        .map(|c| ((c.session, c.frame_id), c))
        .collect();
    let mut by_session: BTreeMap<u32, Vec<ClockSample>> = BTreeMap::new();
    for s in &t.clock {
        by_session.entry(s.session).or_default().push(*s);
    }
    let fits: BTreeMap<u32, ClockFit> = by_session
        .iter()
        .filter_map(|(k, v)| Some((*k, fit_clock(v)?)))
        .collect();

    let mut v: [Vec<f64>; 8] = Default::default();
    let (mut t_key, mut t_other) = (Vec::new(), Vec::new());
    let (mut matched, mut seconds, mut measured_seconds) = (0, 0.0, 0.0);
    let (mut measured_host, mut measured_matched) = (0, 0);
    let (mut keyframes, mut changes) = (0, 0);
    let (mut key_bytes, mut other_bytes) = (Vec::new(), Vec::new());
    let (mut all_episodes, mut outside) = (Vec::new(), Vec::new());
    let mut measured = Vec::new();
    for (session, frames) in &sessions {
        let mut sent = Vec::new();
        let first = frames[0].capture_us;
        let last = frames[frames.len() - 1].capture_us;
        seconds += (last - first) as f64 / 1e6;
        measured_seconds += last.saturating_sub(first.saturating_add(warmup_us)) as f64 / 1e6;
        let fit = fits.get(session);
        for (i, h) in frames.iter().enumerate() {
            let c = clients.get(&(h.session, h.frame_id));
            matched += usize::from(c.is_some());
            let bytes = if h.keyframe {
                &mut key_bytes
            } else {
                &mut other_bytes
            };
            bytes.push(f64::from(h.encoded_bytes));
            if h.capture_us < first.saturating_add(warmup_us) {
                continue;
            }
            // After the warm-up only: every session opens with an IDR and its first rate decisions.
            keyframes += usize::from(h.keyframe);
            changes += usize::from(i > 0 && frames[i - 1].bitrate_kbps != h.bitrate_kbps);
            let us = |x: u64| x as f64;
            v[0].push(ms(us(h.capture_us), us(h.encode_start_us)));
            v[1].push(ms(us(h.encode_start_us), us(h.encode_end_us)));
            v[2].push(ms(us(h.encode_end_us), us(h.send_us)));
            measured_host += 1;
            measured.push((*h, None));
            let Some(c) = c else { continue };
            measured_matched += 1;
            v[4].push(ms(us(c.received_us), us(c.decode_in_us)));
            if c.decode_out_us > 0 {
                v[5].push(ms(us(c.decode_in_us), us(c.decode_out_us)));
            }
            if c.rendered_us > 0 && c.decode_out_us > 0 {
                v[6].push(ms(us(c.decode_out_us), us(c.rendered_us)));
            }
            if let Some(f) = fit {
                let host = |x: u64| x as f64 + f.offset_at(x);
                let transport = ms(us(h.send_us), host(c.received_us));
                v[TRANSPORT].push(transport);
                sent.push((h.send_us, transport));
                if h.keyframe {
                    t_key.push(transport);
                } else {
                    t_other.push(transport);
                }
                if c.rendered_us > 0 {
                    let total = ms(us(h.capture_us), host(c.rendered_us));
                    v[TOTAL].push(total);
                    if let Some(m) = measured.last_mut() {
                        m.1 = Some(total);
                    }
                }
            }
        }
        let (e, o) = episodes(*session, first, &sent);
        all_episodes.extend(e);
        outside.extend(o);
    }

    let fastest = v[TRANSPORT].iter().copied().min_by(f64::total_cmp);
    let mut queue: Vec<f64> = fastest
        .map(|m| v[TRANSPORT].iter().map(|x| x - m).collect())
        .unwrap_or_default();
    let per_minute = |n: usize| {
        if measured_seconds > 0.0 {
            n as f64 * 60.0 / measured_seconds
        } else {
            0.0
        }
    };
    let fps = (measured_seconds > 0.0).then_some(measured_host as f64 / measured_seconds);
    let (sizes, total_full) = frame_sizes(&measured, fps);
    let keyframes = Keyframes {
        count: keyframes,
        per_minute: per_minute(keyframes),
        bitrate_changes_per_minute: per_minute(changes),
        size_ratio: median(&mut key_bytes)
            .zip(median(&mut other_bytes))
            .filter(|(_, o)| *o > 0.0)
            .map(|(k, o)| k / o),
        transport_key: percentiles(&mut t_key),
        transport_other: percentiles(&mut t_other),
    };
    Analysis {
        stages: STAGES
            .iter()
            .zip(v.iter_mut())
            .map(|(name, vals)| (*name, percentiles(vals)))
            .collect(),
        host_frames: t.host.len(),
        client_frames: t.client.len(),
        matched,
        measured_host,
        measured_matched,
        fps,
        drops: Drops {
            host: t.host_drops,
            // Every session that sent frames must have its client's count.
            client: sessions
                .keys()
                .map(|s| t.client_drops.get(s).copied())
                .sum(),
        },
        skipped_lines: t.skipped,
        seconds,
        clock: clock_summary(&fits),
        queueing: percentiles(&mut queue),
        episodes: all_episodes,
        transport_outside: percentiles(&mut outside),
        sizes,
        total_full,
        keyframes,
        rate: rate(t, &sessions),
        silence: silence(t, &sessions),
    }
}

/// Host frames per session, in capture order.
fn sessions(t: &Telemetry) -> BTreeMap<u32, Vec<&HostFrame>> {
    let mut sessions: BTreeMap<u32, Vec<&HostFrame>> = BTreeMap::new();
    for h in &t.host {
        sessions.entry(h.session).or_default().push(h);
    }
    for frames in sessions.values_mut() {
        frames.sort_by_key(|h| h.capture_us);
    }
    sessions
}

/// The host's silence timeout (`vetro_encode::rate::FEEDBACK_TIMEOUT_US`; a test checks the
/// copy).
pub const SILENCE_US: u64 = 500_000;

/// How long after a rate decision its frames may still show up. On QSV/AMF/MF a change opens a
/// replacement encoder on a helper thread (about 200 ms on Iris Xe) and its first frame, the
/// IDR at the new bitrate, comes only then; the margin is no longer than [`SILENCE_US`], so a
/// frame is never counted for two silence windows.
pub const ENCODER_SWAP_US: u64 = 500_000;
const _: () = assert!(ENCODER_SWAP_US <= SILENCE_US);

/// Feedback silence: from [`SILENCE_US`] after a `LinkFeedback` until the next one (or the
/// session's last frame), when the host's silence timeout is armed (on an encoder that cannot
/// retarget live, a silence cut comes at most every 5 s).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Silence {
    pub windows: usize,
    pub seconds: f64,
    /// Keyframes and cuts captured inside a window or up to [`ENCODER_SWAP_US`] after it (an
    /// upper bound: a cut right after the next report counts too). Silence cuts are IDRs on
    /// QSV/AMF/MF.
    pub keyframes: usize,
    pub cuts: usize,
}

fn silence(t: &Telemetry, sessions: &BTreeMap<u32, Vec<&HostFrame>>) -> Silence {
    let mut s = Silence::default();
    for (session, frames) in sessions {
        let mut reports: Vec<u64> = t
            .link
            .iter()
            .filter(|l| l.session == *session)
            .map(|l| l.host_us)
            .collect();
        // A client that never reported keeps the cap: no timeout before the first report.
        if reports.is_empty() {
            continue;
        }
        reports.sort_unstable();
        reports.push(frames[frames.len() - 1].capture_us);
        for w in reports.windows(2) {
            let (from, to) = (w[0].saturating_add(SILENCE_US), w[1]);
            if to <= from {
                continue;
            }
            s.windows += 1;
            s.seconds += (to - from) as f64 / 1e6;
            for (i, h) in frames.iter().enumerate() {
                if h.capture_us > from && h.capture_us <= to.saturating_add(ENCODER_SWAP_US) {
                    s.keyframes += usize::from(h.keyframe);
                    s.cuts += usize::from(i > 0 && h.bitrate_kbps < frames[i - 1].bitrate_kbps);
                }
            }
        }
    }
    s
}

/// `--test-pattern scripted` in the engine (`vetro_engine::source::SCRIPT_PHASE_US`; a test
/// checks the copy): moving for this long, then still for as long, from the session's first
/// frame.
pub const SCRIPT_PHASE_US: u64 = 10_000_000;

pub fn script_moving(elapsed_us: u64) -> bool {
    (elapsed_us / SCRIPT_PHASE_US).is_multiple_of(2)
}

/// The engine repeats the last picture of a real desktop once, this long after it
/// (`vetro_engine::source::TRAIL_US`; a test checks the copy).
pub const TRAIL_US: u64 = 100_000;

/// The still phases that began in a run of `motion`: the engine's repeat of the last moving
/// picture falls in each of them, so a healthy run has this many frames while still.
pub fn expected_repeats(motion: &Motion) -> u64 {
    let last_us = ((motion.seconds * 1e6) as u64).saturating_sub(1);
    last_us.saturating_add(SCRIPT_PHASE_US) / (2 * SCRIPT_PHASE_US)
}

/// A cut this soon after a still→moving transition reads as a false overuse at motion start.
pub const MOTION_START_US: u64 = 1_000_000;

/// One phase kind of the scripted pattern, after the warm-up.
#[derive(Debug, Clone, PartialEq)]
pub struct Phase {
    pub seconds: f64,
    /// Host frames, with or without a client record.
    pub frames: usize,
    /// In [`STAGES`] order, ms.
    pub stages: Vec<(&'static str, Option<Pct>)>,
    pub keyframes: usize,
    pub bitrate_changes: usize,
}

impl Phase {
    pub fn per_minute(&self, n: usize) -> f64 {
        if self.seconds > 0.0 {
            n as f64 * 60.0 / self.seconds
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scripted {
    pub moving: Phase,
    pub still: Phase,
    /// Still→moving transitions after the warm-up.
    pub motion_starts: u64,
    /// Bitrate cuts on frames captured within [`MOTION_START_US`] + [`ENCODER_SWAP_US`] (1.5 s)
    /// of one of them: an upper bound of the cuts decided in its first second.
    pub motion_start_cuts: usize,
}

/// Splits a `--test-pattern scripted` run by phase, the schedule replayed from each session's
/// first frame (the engine's zero too). Frames are filed by `capture_us`; the engine ends each
/// moving phase up to 40 ms early (`SCRIPT_STOP_EARLY`), so no frame lands in a still phase and
/// moving time is over-counted by at most 0.4 %.
///
/// With `motion` (`run-hil.ps1 -MoveWindow`) the schedule is that of the harness's window instead:
/// from its first moving frame, for as long as it ran, in its session only. The window starts after
/// the warm-up, so nothing more is left out. It ends each moving phase 40 ms early and starts all
/// but the first 40 ms late: moving time is over-counted by at most 0.8 %.
pub fn scripted(t: &Telemetry, warmup_us: u64, motion: Option<&Motion>) -> Scripted {
    let mut secs = [0.0f64; 2];
    let mut host: [Vec<HostFrame>; 2] = Default::default();
    let (mut keyframes, mut changes) = ([0; 2], [0; 2]);
    let (mut motion_starts, mut motion_start_cuts) = (0, 0);
    const CYCLE: u64 = 2 * SCRIPT_PHASE_US;
    // Moving time in [0, e) of a session's schedule.
    let moving_us = |e: u64| e / CYCLE * SCRIPT_PHASE_US + (e % CYCLE).min(SCRIPT_PHASE_US);
    for (session, frames) in &sessions(t) {
        // The schedule's zero, then the measured span in time since it.
        let (first, from, to) = match motion {
            None => {
                let first = frames[0].capture_us;
                (
                    first,
                    warmup_us,
                    frames[frames.len() - 1].capture_us - first,
                )
            }
            // `to` is the last µs inside: a run that ends with a still phase has no motion start there.
            Some(m) if m.session == *session => {
                (m.start_us, 0, ((m.seconds * 1e6) as u64).saturating_sub(1))
            }
            Some(_) => continue,
        };
        if to > from {
            let moving = moving_us(to) - moving_us(from);
            secs[0] += moving as f64 / 1e6;
            secs[1] += (to - from - moving) as f64 / 1e6;
            // Still→moving transitions at j × CYCLE (j ≥ 1) within [from, to].
            motion_starts += to / CYCLE - from.saturating_sub(1) / CYCLE;
        }
        for (i, h) in frames.iter().enumerate() {
            let Some(elapsed) = h.capture_us.checked_sub(first) else {
                continue;
            };
            if elapsed < from || elapsed > to {
                continue;
            }
            let p = usize::from(!script_moving(elapsed));
            host[p].push(**h);
            keyframes[p] += usize::from(h.keyframe);
            let prev = (i > 0).then(|| frames[i - 1].bitrate_kbps);
            changes[p] += usize::from(prev.is_some_and(|b| b != h.bitrate_kbps));
            // Since the start of this moving phase, which must be a counted transition.
            let into = elapsed % CYCLE;
            let phase_start = elapsed - into;
            if into < MOTION_START_US + ENCODER_SWAP_US && phase_start > 0 && phase_start >= from {
                motion_start_cuts += usize::from(prev.is_some_and(|b| h.bitrate_kbps < b));
            }
        }
    }
    let [moving, still] = [0, 1].map(|p| {
        let only = Telemetry {
            host: std::mem::take(&mut host[p]),
            client: t.client.clone(),
            clock: t.clock.clone(),
            ..Telemetry::default()
        };
        Phase {
            seconds: secs[p],
            frames: only.host.len(),
            // The warm-up is already out.
            stages: analyze(&only, 0).stages,
            keyframes: keyframes[p],
            bitrate_changes: changes[p],
        }
    });
    Scripted {
        moving,
        still,
        motion_starts,
        motion_start_cuts,
    }
}

fn clock_summary(fits: &BTreeMap<u32, ClockFit>) -> Option<ClockSummary> {
    let main = fits.values().max_by_key(|f| f.samples)?;
    let mut errors: Vec<f64> = fits
        .values()
        .flat_map(|f| f.live_error_us.clone())
        .collect();
    Some(ClockSummary {
        samples: fits.values().map(|f| f.samples).sum(),
        min_rtt_us: fits.values().map(|f| f.min_rtt_us).min()?,
        max_min_rtt_us: fits.values().map(|f| f.min_rtt_us).max()?,
        drift_ppm: main.drift_ppm,
        live_error_us: percentiles(&mut errors),
    })
}

fn rate(t: &Telemetry, sessions: &BTreeMap<u32, Vec<&HostFrame>>) -> Option<Rate> {
    let all: Vec<&HostFrame> = sessions.values().flatten().copied().collect();
    let cap_kbps = all.iter().map(|h| h.bitrate_kbps).max()?;
    let mut late: Vec<f64> = all[all.len() / 2..]
        .iter()
        .map(|h| f64::from(h.bitrate_kbps))
        .collect();
    let mut cut_list = Vec::new();
    let (mut seconds, mut under_half_s, mut kbit, mut sent_kbit) = (0.0, 0.0, 0.0, 0.0);
    let (mut reports, mut busy) = (0, 0);
    for (session, frames) in sessions {
        for w in frames.windows(2) {
            let (a, b) = (w[0], w[1]);
            // A frame's bitrate holds until the next frame.
            let s = (b.capture_us - a.capture_us) as f64 / 1e6;
            seconds += s;
            kbit += f64::from(a.bitrate_kbps) * s;
            sent_kbit += f64::from(a.encoded_bytes) * 8.0 / 1000.0;
            if u64::from(a.bitrate_kbps) * 2 < u64::from(cap_kbps) {
                under_half_s += s;
            }
            if b.bitrate_kbps < a.bitrate_kbps {
                cut_list.push(Cut {
                    session: *session,
                    at_s: (b.capture_us - frames[0].capture_us) as f64 / 1e6,
                    from_kbps: a.bitrate_kbps,
                    to_kbps: b.bitrate_kbps,
                });
            }
        }
        let (n, b) = busy_reports(t, *session, frames);
        reports += n;
        busy += b;
    }
    let per_second = |x: f64| if seconds > 0.0 { x / seconds } else { 0.0 };
    let n = t.link.len();
    Some(Rate {
        cap_kbps,
        settled_kbps: median(&mut late)?,
        cuts: cut_list.len(),
        cut_list,
        mean_kbps: per_second(kbit),
        lowest_kbps: all.iter().map(|h| h.bitrate_kbps).min()?,
        under_half_s,
        seconds,
        sent_kbps: per_second(sent_kbit),
        reports,
        busy_reports: busy,
        received_max_kbps: t.link.iter().map(|l| l.received_kbps).max(),
        mean_loss_permille: (n > 0).then(|| {
            t.link
                .iter()
                .map(|l| f64::from(l.loss_permille))
                .sum::<f64>()
                / n as f64
        }),
        frames_lost: t.link.iter().map(|l| u64::from(l.frames_lost)).sum(),
    })
}

/// ADR-0006 exit check: QUIC may add at most this much at p99 over raw UDP.
pub const QUIC_BUDGET_MS: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    Pass,
    Fail,
    /// The PC or the tablet bench is missing.
    Incomplete,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuicOverhead {
    /// (OS, QUIC p99 − UDP p99 in ms) of each loopback bench.
    pub per_os: Vec<(String, f64)>,
    /// Sum of the positive differences: each loopback run pays send and receive on one device,
    /// so the sum over PC and tablet over-counts the real path (conservative).
    pub total_ms: Option<f64>,
    pub check: Check,
    /// The cross-device probe, when the run has one: it decides instead of the loopback sum.
    pub probe: Option<crate::probe::Probe>,
}

pub fn quic_overhead(benches: &[Bench]) -> QuicOverhead {
    let p99 = |os: &str, mode: &str| {
        benches
            .iter()
            .find(|b| b.os == os && b.mode == mode)
            .and_then(|b| b.p99_us)
    };
    let mut per_os = Vec::new();
    for b in benches {
        if per_os.iter().any(|(os, _)| *os == b.os) {
            continue;
        }
        if let (Some(q), Some(u)) = (p99(&b.os, "quic"), p99(&b.os, "udp")) {
            per_os.push((b.os.clone(), (q as f64 - u as f64) / 1000.0));
        }
    }
    let both = ["windows", "android"]
        .iter()
        .all(|os| per_os.iter().any(|(o, _)| o == os));
    let total_ms = both.then(|| per_os.iter().map(|(_, d)| d.max(0.0)).sum::<f64>());
    let check = match total_ms {
        None => Check::Incomplete,
        Some(t) if t <= QUIC_BUDGET_MS => Check::Pass,
        Some(_) => Check::Fail,
    };
    QuicOverhead {
        per_os,
        total_ms,
        check,
        probe: None,
    }
}

/// ADR-0012: valid only when every idle-guard check of the run said `bench_ok`.
pub fn valid(guards: &[Guard]) -> bool {
    !guards.is_empty() && guards.iter().all(|g| g.policy.bench_ok)
}

/// The baseline is measured, and the gate applied, on this pattern only (still phases change
/// what the stages hold).
pub const GATED_PATTERN: &str = "gpu-bars";

/// ADR-0018 check B floor F for the host-only and client-only stages (ms). Provisional until
/// the first baseline (ADR-0018 Decision).
pub const FLOOR_MS: f64 = 0.25;
/// Clock-aligned stages: F = max(this, R_base + R_run + [`CLOCK_TERM_US`]) in ms.
pub const CLOCK_FLOOR_MS: f64 = 1.0;
/// Each session's offset error is at most its min RTT + 25 µs, so two runs differ by up to
/// R_base + R_run + 50 µs with no change at all (ADR-0018 point 4).
pub const CLOCK_TERM_US: u64 = 50;
/// Completeness ratio (provisional, ADR-0018 Decision).
pub const COMPLETE: f64 = 0.98;
/// Runs a baseline is made of, back to back on one commit.
pub const BASELINE_RUNS: usize = 5;
/// M1 gates Wi-Fi only until M1-14 lands the USB network profile; USB runs are reported.
pub const USB_GATES: bool = false;

/// ADR-0012's glass-to-glass SLOs, applied to `total` (check A): (p50, p99) caps in ms.
pub fn slo_cap_ms(t: Transport) -> (f64, f64) {
    match t {
        Transport::Usb => (20.0, 40.0),
        Transport::Wifi => (30.0, 80.0),
    }
}

/// Stages that put client times on the host clock (their floor includes the clock error).
fn clock_aligned(stage: &str) -> bool {
    matches!(stage, "transport" | "total")
}

/// Stages whose every value comes from the host frame record alone.
fn host_only(stage: &str) -> bool {
    matches!(stage, "capture" | "encode" | "send")
}

/// One stage of a baseline: the medians over its five runs, the smallest n and the spread S
/// (max − min) of the five p99s. ms.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseStage {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub p99_spread: f64,
}

/// One of a baseline's runs, with its conditions (ADR-0018 Baseline, per run).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseRun {
    pub date: String,
    pub commit: String,
    pub seconds: f64,
    pub fps: f64,
    pub max_min_rtt_us: u64,
    pub mean_p_bytes: f64,
    pub guards: Vec<Guard>,
    pub setup: Setup,
}

/// The baseline of one transport.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportBaseline {
    pub commit: String,
    /// Median host frame rate of the runs.
    pub fps: f64,
    /// R_base: the largest per-session min RTT over the runs (µs).
    pub r_base_us: u64,
    /// `null`: missing in some run, never gated.
    pub stages: BTreeMap<String, Option<BaseStage>>,
    pub runs: Vec<BaseRun>,
}

impl TransportBaseline {
    pub fn stage(&self, name: &str) -> Option<BaseStage> {
        self.stages.get(name).copied().flatten()
    }

    /// The setup the runs shared (the writer refuses runs whose keys differ).
    pub fn setup(&self) -> Setup {
        self.runs
            .first()
            .map(|r| r.setup.clone())
            .unwrap_or_default()
    }
}

/// `bench/baseline.json`, schema 2 (ADR-0018). Schema 1 is refused, never migrated.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineFile {
    pub schema: u32,
    pub about: String,
    pub usb: Option<TransportBaseline>,
    pub wifi: Option<TransportBaseline>,
}

pub const BASELINE_SCHEMA: u32 = 2;

impl BaselineFile {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim_start_matches('\u{feff}');
        let schema =
            serde_json::from_str::<serde_json::Value>(text).map_err(|e| e.to_string())?["schema"]
                .as_u64();
        if schema != Some(u64::from(BASELINE_SCHEMA)) {
            return Err(format!(
                "schema {BASELINE_SCHEMA} expected (schema 1 is replaced, never migrated)"
            ));
        }
        serde_json::from_str(text).map_err(|e| e.to_string())
    }

    pub fn get(&self, t: Transport) -> Option<&TransportBaseline> {
        match t {
            Transport::Usb => self.usb.as_ref(),
            Transport::Wifi => self.wifi.as_ref(),
        }
    }

    pub fn set(&mut self, t: Transport, b: TransportBaseline) {
        *match t {
            Transport::Usb => &mut self.usb,
            Transport::Wifi => &mut self.wifi,
        } = Some(b);
    }
}

/// ADR-0018 check B: T = max(10 % × baseline p99, F, 2 × S), ms. `r_base_us` and `r_run_us`:
/// the largest per-session min RTT of the baseline and of the run.
pub fn threshold(stage: &str, base: &BaseStage, r_base_us: u64, r_run_us: u64) -> f64 {
    let floor = if clock_aligned(stage) {
        let r = r_base_us
            .saturating_add(r_run_us)
            .saturating_add(CLOCK_TERM_US);
        CLOCK_FLOOR_MS.max(r as f64 / 1000.0)
    } else {
        FLOOR_MS
    };
    (0.10 * base.p99).max(floor).max(2.0 * base.p99_spread)
}

/// The run's p99 is worse than the baseline's by more than `t` (ms).
pub fn regressed(base_p99: f64, run_p99: f64, t: f64) -> bool {
    // 1 ns of slack, so float rounding never turns "exactly at the limit" into a failure.
    const EPS: f64 = 1e-6;
    run_p99 - base_p99 > t + EPS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Check A and check B pass.
    Pass,
    /// The confirming rerun failed the same stage or cap again: blocks the PR.
    Fail,
    /// A first failure on this commit: rerun once with the confirmation file.
    Unconfirmed,
    /// The rerun passed, or failed only other stages: reported, does not block.
    Flaky,
    /// Not valid (idle/AC/CPU): never gates.
    Noisy,
    /// No five-run baseline for this transport yet: only check A ran, and passed.
    NoBaseline,
    /// Another pattern than [`GATED_PATTERN`]: not comparable with the baseline.
    OtherPattern,
    /// A USB run before M1-14 ([`USB_GATES`]): reported only.
    UngatedTransport,
    /// Frames, records or drop counts fall short: neither passes nor fails, rerun.
    Incomplete,
    /// A setup key differs from the baseline's: not gated, the baseline needs a refresh.
    StaleBaseline,
}

/// One stage's check B.
#[derive(Debug, Clone, PartialEq)]
pub struct GateRow {
    pub stage: &'static str,
    pub base: Option<BaseStage>,
    pub run_p99: Option<f64>,
    /// T, for stages with a baseline.
    pub threshold: Option<f64>,
    /// A baseline exists and this run is worse by more than T, or has no value at all.
    pub regressed: bool,
}

/// One of check A's two caps on `total`.
#[derive(Debug, Clone, PartialEq)]
pub struct CapRow {
    /// `cap:p50` or `cap:p99`, as named in the confirmation file.
    pub name: &'static str,
    pub cap_ms: f64,
    pub value: Option<f64>,
    /// Above the cap, or `total` missing.
    pub over: bool,
}

/// What [`gate`] needs besides the analysis.
pub struct Context<'a> {
    pub valid: bool,
    pub pattern: &'a str,
    pub transport: Transport,
    pub setup: &'a Setup,
    pub baseline: Option<&'a TransportBaseline>,
    /// The stages and caps the first failure on this commit named (`--confirm`).
    pub confirm: Option<&'a [String]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Gate {
    pub verdict: Verdict,
    pub rows: Vec<GateRow>,
    pub caps: Vec<CapRow>,
    /// Why the run is not complete (empty: complete).
    pub incomplete: Vec<String>,
    /// Why only the SLO cap counts in this run: its frame sizes are not the baseline's.
    pub not_comparable: Option<String>,
    /// Setup keys that differ from the baseline's.
    pub stale: Vec<String>,
    /// Information fields that differ from the baseline's (shown, never stale).
    pub info_changed: Vec<String>,
    /// The caps and stages that failed, in the confirmation file's names.
    pub failed: Vec<String>,
    /// The baseline's host frame rate.
    pub fps_base: Option<f64>,
}

fn stage_pct(a: &Analysis, name: &str) -> Option<Pct> {
    a.stages
        .iter()
        .find(|(n, _)| *n == name)
        .and_then(|(_, p)| *p)
}

/// ADR-0018 completeness: why the run cannot be compared (empty: complete). `fps_base`: the
/// baseline's frame rate; `gated`: the stages whose n is checked.
pub fn incomplete(
    a: &Analysis,
    fps_base: Option<f64>,
    gated: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut why = Vec::new();
    match a.drops.total() {
        None => {
            why.push("no telemetry drop counter (engine or app older than ADR-0018)".to_string())
        }
        Some(0) => {}
        Some(n) => why.push(format!(
            "{n} telemetry records dropped (engine {}, app {})",
            a.drops.host.unwrap_or(0),
            a.drops.client.unwrap_or(0)
        )),
    }
    if a.measured_host == 0 {
        why.push("no frames after the warm-up".into());
        return why;
    }
    if let (Some(base), Some(fps)) = (fps_base, a.fps)
        && fps < COMPLETE * base
    {
        why.push(format!(
            "host frame rate {fps:.1} fps is under 98 % of the baseline's {base:.1}"
        ));
    }
    let short = |n: usize, of: usize| (n as f64) < COMPLETE * of as f64;
    if short(a.measured_matched, a.measured_host) {
        why.push(format!(
            "client records for {} of {} host frames (under 98 %)",
            a.measured_matched, a.measured_host
        ));
    }
    for (name, p) in &a.stages {
        let of = if host_only(name) {
            a.measured_host
        } else {
            a.measured_matched
        };
        if let Some(p) = p
            && gated(name)
            && short(p.n, of)
        {
            why.push(format!("{name}: n {} of {of} frames (under 98 %)", p.n));
        }
    }
    why
}

/// Setup keys, and information fields, whose values differ between `base` and `run`.
fn setup_diff(base: &Setup, run: &Setup) -> (Vec<String>, Vec<String>) {
    let diff = |b: &BTreeMap<String, String>, r: &BTreeMap<String, String>| {
        let mut names: Vec<String> = b
            .keys()
            .chain(r.keys())
            .filter(|k| b.get(*k) != r.get(*k))
            .cloned()
            .collect();
        names.sort();
        names.dedup();
        names
    };
    (diff(&base.keys, &run.keys), diff(&base.info, &run.info))
}

/// ADR-0018: check A (the SLO cap on `total`), check B (each stage against the five-run
/// baseline), completeness, a stale setup and the confirming rerun.
pub fn gate(a: &Analysis, cx: &Context) -> Gate {
    let r_base = cx.baseline.map_or(0, |b| b.r_base_us);
    let r_run = a.clock.as_ref().map_or(0, |c| c.max_min_rtt_us);
    let rows: Vec<GateRow> = a
        .stages
        .iter()
        .map(|(stage, p)| {
            let base = cx.baseline.and_then(|b| b.stage(stage));
            let run_p99 = p.map(|p| p.p99);
            let threshold = base.map(|b| threshold(stage, &b, r_base, r_run));
            let regressed = match (base, run_p99, threshold) {
                (Some(b), Some(r), Some(t)) => regressed(b.p99, r, t),
                // A stage that was measured before and is missing now must not pass silently.
                (Some(_), None, _) => true,
                _ => false,
            };
            GateRow {
                stage,
                base,
                run_p99,
                threshold,
                regressed,
            }
        })
        .collect();
    let (cap50, cap99) = slo_cap_ms(cx.transport);
    let total = stage_pct(a, "total");
    let cap = |name, cap_ms, value: Option<f64>| CapRow {
        name,
        cap_ms,
        value,
        over: value.is_none_or(|v| v > cap_ms),
    };
    let caps = vec![
        cap("cap:p50", cap50, total.map(|p| p.p50)),
        cap("cap:p99", cap99, total.map(|p| p.p99)),
    ];
    // `total` is always gated, by the cap.
    let gated = |s: &str| s == "total" || cx.baseline.and_then(|b| b.stage(s)).is_some();
    let incomplete = incomplete(a, cx.baseline.map(|b| b.fps), gated);
    // The writer refuses runs that are not comparable with the first one.
    let base_run = cx.baseline.and_then(|b| b.runs.first());
    let not_comparable =
        base_run.and_then(|r| not_comparable(a.sizes.mean_bytes, r.mean_p_bytes, "the baseline's"));
    let (stale, info_changed) = cx
        .baseline
        .map(|b| setup_diff(&b.setup(), cx.setup))
        .unwrap_or_default();
    let mut failed: Vec<String> = caps
        .iter()
        .filter(|c| c.over)
        .map(|c| c.name.to_string())
        .chain(
            rows.iter()
                .filter(|r| r.regressed)
                .map(|r| r.stage.to_string()),
        )
        .collect();
    if not_comparable.is_some() {
        failed.retain(|f| caps.iter().any(|c| c.name == f));
    }
    let verdict = if !cx.valid {
        Verdict::Noisy
    } else if cx.pattern != GATED_PATTERN {
        Verdict::OtherPattern
    } else if cx.transport == Transport::Usb && !USB_GATES {
        Verdict::UngatedTransport
    } else if a.drops.total().is_none() {
        // A run without the counter can neither gate nor refresh the baseline: rerun on new code.
        Verdict::Incomplete
    } else if !stale.is_empty() {
        // Before the other completeness checks: they compare against a baseline that no longer
        // applies, and the fix is a new baseline, not a rerun.
        Verdict::StaleBaseline
    } else if !incomplete.is_empty() {
        Verdict::Incomplete
    } else if not_comparable.is_some() {
        // Only the cap counts (ADR-0026): a run whose stages are not judged can fail it, but
        // neither passes nor excuses an earlier failure.
        match cx.confirm {
            None if !failed.is_empty() => Verdict::Unconfirmed,
            Some(first) if failed.iter().any(|f| first.contains(f)) => Verdict::Fail,
            _ => Verdict::Incomplete,
        }
    } else {
        match (cx.confirm, failed.is_empty()) {
            (None, true) if cx.baseline.is_none() => Verdict::NoBaseline,
            (None, true) => Verdict::Pass,
            (None, false) => Verdict::Unconfirmed,
            (Some(first), _) if failed.iter().any(|f| first.contains(f)) => Verdict::Fail,
            (Some(_), _) => Verdict::Flaky,
        }
    };
    Gate {
        verdict,
        rows,
        caps,
        incomplete,
        not_comparable,
        stale,
        info_changed,
        failed,
        fps_base: cx.baseline.map(|b| b.fps),
    }
}

/// One run offered to [`baseline_from`].
pub struct BaselineRun<'a> {
    /// The run folder's name, for messages.
    pub name: &'a str,
    pub info: &'a crate::parse::RunInfo,
    pub analysis: &'a Analysis,
    pub guards: &'a [Guard],
}

/// ADR-0018 Baseline: five valid, complete `gpu-bars` runs of one clean commit and transport,
/// with the same setup keys. `Err`: every reason a run is refused. `Ok(None)`: fewer than five
/// runs, and they all qualify (nothing to write yet).
pub fn baseline_from(runs: &[BaselineRun]) -> Result<Option<TransportBaseline>, Vec<String>> {
    let Some(first) = runs.first() else {
        return Err(vec!["no runs".into()]);
    };
    let mut why = Vec::new();
    if runs.len() > BASELINE_RUNS {
        why.push(format!(
            "{BASELINE_RUNS} runs make a baseline, not {}",
            runs.len()
        ));
    }
    for r in runs {
        let mut no = |reason: String| why.push(format!("{}: {reason}", r.name));
        if !valid(r.guards) {
            no("NOISY (an idle-guard check was not bench_ok)".into());
        }
        if r.info.pattern != GATED_PATTERN {
            no(format!(
                "pattern {}, a baseline is {GATED_PATTERN} only",
                r.info.pattern
            ));
        }
        if r.info.transport != first.info.transport {
            no(format!(
                "transport {}, the first run's is {}",
                r.info.transport, first.info.transport
            ));
        }
        if r.info.commit != first.info.commit {
            no(format!(
                "commit {}, the first run's is {}: runs are never mixed across commits",
                r.info.commit, first.info.commit
            ));
        }
        if r.info.commit.ends_with("-dirty") {
            no(format!("commit {} has uncommitted changes", r.info.commit));
        }
        if r.info.setup.keys != first.info.setup.keys {
            no("setup keys differ from the first run's".into());
        }
        for reason in incomplete(r.analysis, None, |_| true) {
            no(reason);
        }
        let mean = |r: &BaselineRun| r.analysis.sizes.mean_bytes;
        if let Some(reason) = not_comparable(mean(r), mean(first), "the first run's") {
            no(reason);
        }
    }
    if !why.is_empty() {
        return Err(why);
    }
    if runs.len() < BASELINE_RUNS {
        return Ok(None);
    }
    let round = |x: f64| (x * 1000.0).round() / 1000.0;
    let med = |mut v: Vec<f64>| median(&mut v).unwrap_or(0.0);
    let stages = STAGES
        .iter()
        .map(|name| {
            let all: Option<Vec<Pct>> = runs.iter().map(|r| stage_pct(r.analysis, name)).collect();
            let stage = all.map(|ps| {
                let of = |f: fn(&Pct) -> f64| ps.iter().map(f).collect::<Vec<f64>>();
                let p99s = of(|p| p.p99);
                let spread = p99s.iter().copied().fold(f64::MIN, f64::max)
                    - p99s.iter().copied().fold(f64::MAX, f64::min);
                BaseStage {
                    n: ps.iter().map(|p| p.n).min().unwrap_or(0),
                    p50: round(med(of(|p| p.p50))),
                    p95: round(med(of(|p| p.p95))),
                    p99: round(med(p99s)),
                    p99_spread: round(spread),
                }
            });
            ((*name).to_string(), stage)
        })
        .collect();
    let rtt = |a: &Analysis| a.clock.as_ref().map_or(0, |c| c.max_min_rtt_us);
    Ok(Some(TransportBaseline {
        commit: first.info.commit.clone(),
        fps: round(med(runs.iter().filter_map(|r| r.analysis.fps).collect())),
        r_base_us: runs.iter().map(|r| rtt(r.analysis)).max().unwrap_or(0),
        stages,
        runs: runs
            .iter()
            .map(|r| BaseRun {
                date: r.info.date.clone(),
                commit: r.info.commit.clone(),
                seconds: round(r.analysis.seconds),
                fps: round(r.analysis.fps.unwrap_or(0.0)),
                max_min_rtt_us: rtt(r.analysis),
                mean_p_bytes: round(r.analysis.sizes.mean_bytes),
                guards: r.guards.to_vec(),
                setup: r.info.setup.clone(),
            })
            .collect(),
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::parse::{ClientFrame, LinkReport, Policy, RunInfo};
    use proptest::prelude::*;

    fn host(session: u32, frame_id: u32, capture_us: u64) -> HostFrame {
        HostFrame {
            session,
            frame_id,
            keyframe: frame_id == 0,
            capture_us,
            encode_start_us: capture_us + 1_000,
            encode_end_us: capture_us + 4_000,
            send_us: capture_us + 4_100,
            encoded_bytes: if frame_id == 0 { 400_000 } else { 50_000 },
            datagrams: 40,
            bitrate_kbps: 50_000,
            fec_percent: 0,
        }
    }

    /// Client clock = host clock − `behind`; transport 1 ms, then 0.2 / 4 / 2 ms.
    fn client(h: &HostFrame, behind: u64) -> ClientFrame {
        let received_us = h.send_us.saturating_add(1_000).saturating_sub(behind);
        ClientFrame {
            session: h.session,
            frame_id: h.frame_id,
            received_us,
            decode_in_us: received_us.saturating_add(200),
            decode_out_us: received_us.saturating_add(4_200),
            rendered_us: received_us.saturating_add(6_200),
            fec_recovered: 0,
        }
    }

    fn sample(client_us: u64, offset_us: i64, rtt_us: u64) -> ClockSample {
        ClockSample {
            session: 0,
            client_us,
            offset_us,
            rtt_us,
        }
    }

    const BEHIND: u64 = 3_000_000_000;

    /// 10 s at 100 fps with a perfect clock sample every second.
    fn run() -> Telemetry {
        let host: Vec<_> = (0..1000)
            .map(|i| host(0, i, BEHIND + 1_000_000 + u64::from(i) * 10_000))
            .collect();
        Telemetry {
            client: host.iter().map(|h| client(h, BEHIND)).collect(),
            clock: (0..10)
                .map(|s| sample(1_000_000 + s * 1_000_000, BEHIND as i64, 400))
                .collect(),
            link: vec![LinkReport {
                session: 0,
                host_us: 1,
                interval_us: 100_000,
                delay_gradient_us: 0,
                loss_permille: 10,
                received_kbps: 49_000,
                frames_lost: 2,
            }],
            host,
            skipped: 1,
            ..Telemetry::default()
        }
    }

    fn stage(a: &Analysis, name: &str) -> Pct {
        a.stages
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1
            .unwrap()
    }

    #[test]
    fn names_and_budgets_follow_the_architecture() {
        for t in [Transport::Usb, Transport::Wifi] {
            assert_eq!(Transport::parse(t.key()), Some(t));
        }
        assert_eq!(Transport::parse("USB"), None);
        let budget = |t| STAGES.map(|s| budget_p50_ms(t, s));
        let five = Some(5.0);
        assert_eq!(
            budget(Transport::Usb),
            [Some(1.5), five, None, Some(1.5), None, five, five, None]
        );
        assert_eq!(budget(Transport::Wifi)[TRANSPORT], Some(6.0));
        assert_eq!(
            STAGES.map(host_only),
            [true, true, true, false, false, false, false, false]
        );
    }

    #[test]
    fn percentiles_are_nearest_rank() {
        let mut v: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        let p = percentiles(&mut v).unwrap();
        assert_eq!(
            (p.n, p.p50, p.p95, p.p99, p.max),
            (100, 50.0, 95.0, 99.0, 100.0)
        );
        let p = percentiles(&mut [7.0]).unwrap();
        assert_eq!((p.p50, p.p99, p.max), (7.0, 7.0, 7.0));
        assert_eq!(percentiles(&mut []), None);
    }

    #[test]
    fn every_stage_comes_out_in_host_time() {
        let a = analyze(&run(), 0);
        let near = |x: f64, want: f64| (x - want).abs() < 1e-6;
        for (name, want) in [
            ("capture", 1.0),
            ("encode", 3.0),
            ("send", 0.1),
            ("transport", 1.0),
            ("client_queue", 0.2),
            ("decode", 4.0),
            ("present", 2.0),
            ("total", 1.0 + 3.0 + 0.1 + 1.0 + 6.2),
        ] {
            let p = stage(&a, name);
            assert!(near(p.p50, want) && near(p.p99, want), "{name}: {p:?}");
        }
        assert_eq!(
            (a.host_frames, a.client_frames, a.matched, a.skipped_lines),
            (1000, 1000, 1000, 1)
        );
        assert!((a.seconds - 9.99).abs() < 1e-9);
        let q = a.queueing.unwrap();
        assert!(q.p99.abs() < 1e-6, "constant transport: no queueing");
    }

    /// Exactly the frames of the definition count: 40 slow ones are an episode and 39 are not, a
    /// pause of 400 ms does not split it and a longer one does, and 100 ms either side go with it.
    #[test]
    fn episodes_follow_their_definition() {
        // 100 fps, 20 s; frame `i` is sent at `i * 10_000`.
        let run = |slow: &dyn Fn(u64) -> bool| -> Vec<(u64, f64)> {
            (0..2000)
                .map(|i| (i * 10_000, if slow(i) { 50.0 } else { 5.0 }))
                .collect()
        };
        let (e, out) = episodes(3, 0, &run(&|i| (500..540).contains(&i)));
        assert_eq!(
            e,
            [Episode {
                session: 3,
                start_s: 5.0,
                seconds: 0.39,
                slow_frames: 40,
                peak_ms: 50.0
            }]
        );
        assert_eq!(out.len(), 2000 - 40 - 20);
        assert!(out.iter().all(|&t| t == 5.0));

        let (e, out) = episodes(0, 0, &run(&|i| (500..539).contains(&i)));
        assert!(e.is_empty() && out.len() == 2000, "39 slow frames stay in");

        let halves = |second: u64| {
            let slow = move |i| (500..520).contains(&i) || (second..second + 20).contains(&i);
            episodes(0, 0, &run(&slow)).0.len()
        };
        assert_eq!((halves(559), halves(560)), (1, 0), "400 ms, then 410 ms");

        let at_limit = [(0, SLOW_MS); 100];
        assert!(episodes(0, 0, &at_limit).0.is_empty(), "20 ms is not slow");
        assert_eq!(episodes(0, 0, &[]), (vec![], vec![]));

        // At the very start and the very end there is a margin on one side only.
        let (e, out) = episodes(0, 0, &run(&|i| !(40..1960).contains(&i)));
        let at: Vec<_> = e.iter().map(|e| (e.start_s, e.slow_frames)).collect();
        assert_eq!(at, [(0.0, 40), (19.6, 40)]);
        assert_eq!(out.len(), 2000 - 80 - 20);

        // The known weakness (README): 41 slow frames 400 ms apart take 16 s out of the figure.
        let (e, out) = episodes(0, 0, &run(&|i| i <= 1600 && i % 40 == 0));
        assert_eq!((e.len(), e[0].slow_frames), (1, 41));
        assert_eq!(out.len(), 2000 - 1601 - 10);
    }

    #[test]
    fn an_episode_leaves_the_raw_transport_as_it_is() {
        let mut t = run();
        for c in &mut t.client[400..500] {
            c.received_us += 50_000;
        }
        let a = analyze(&t, 0);
        assert_eq!(a.episodes.len(), 1);
        assert_eq!(a.episodes[0].slow_frames, 100);
        assert!(stage(&a, "transport").p99 > 50.0);
        let outside = a.transport_outside.unwrap();
        assert_eq!(outside.n, 1000 - 100 - 20);
        assert!(outside.p99 < 1.1, "{outside:?}");
    }

    #[test]
    fn episodes_name_their_session_and_count_only_received_frames() {
        let mut t = run();
        for c in &mut t.client[400..500] {
            c.received_us += 50_000;
        }
        let mut second = run();
        second.host.iter_mut().for_each(|h| h.session = 1);
        second.client.iter_mut().for_each(|c| c.session = 1);
        second.clock.iter_mut().for_each(|s| s.session = 1);
        for c in &mut second.client[600..700] {
            c.received_us += 50_000;
        }
        // Half of the second session's slow frames never arrived.
        second
            .client
            .retain(|c| !(600..700).contains(&c.frame_id) || c.frame_id % 2 == 0);
        t.host.extend(second.host);
        t.client.extend(second.client);
        t.clock.extend(second.clock);
        let a = analyze(&t, 0);
        let got: Vec<_> = a
            .episodes
            .iter()
            .map(|e| (e.session, e.start_s.round(), e.slow_frames))
            .collect();
        assert_eq!(got, [(0, 4.0, 100), (1, 6.0, 50)]);
        assert_eq!(stage(&a, "transport").n, 1950);
        // The second one ends with frame 698, so its margin after ends with 708.
        assert_eq!(a.transport_outside.unwrap().n, 1950 - 120 - 69);

        // Slow frames of the warm-up do not count.
        assert_eq!(analyze(&t, 5_000_000).episodes.len(), 1);
    }

    #[test]
    fn warmup_frames_are_left_out_of_stages_and_keyframe_rates() {
        let mut t = run();
        t.host[500].keyframe = true;
        let a = analyze(&t, 2_000_000);
        assert_eq!(stage(&a, "capture").n, 800);
        assert_eq!(a.keyframes.count, 1, "the opening IDR is warm-up");
        assert!(
            (a.keyframes.per_minute - 60.0 / 7.99).abs() < 1e-9,
            "per measured minute"
        );
        assert!(
            (a.seconds - 9.99).abs() < 1e-9,
            "the run length stays whole"
        );
    }

    #[test]
    fn without_clock_samples_only_clock_free_stages_exist() {
        let mut t = run();
        t.clock.clear();
        let a = analyze(&t, 0);
        assert!(a.clock.is_none());
        for (name, p) in &a.stages {
            assert_eq!(
                p.is_some(),
                !matches!(*name, "transport" | "total"),
                "{name}"
            );
        }
    }

    #[test]
    fn keyframes_and_rate_are_summarised() {
        let mut t = run();
        // One cut to 40 Mbit/s at frame 600, and a second keyframe (a P-frame-sized one).
        for h in &mut t.host[600..] {
            h.bitrate_kbps = 40_000;
        }
        t.host[700].keyframe = true;
        let a = analyze(&t, 0);
        let k = &a.keyframes;
        assert_eq!(k.count, 2);
        assert!((k.per_minute - 2.0 * 60.0 / 9.99).abs() < 1e-9);
        assert!((k.bitrate_changes_per_minute - 60.0 / 9.99).abs() < 1e-9);
        assert_eq!(k.transport_key.unwrap().n, 2);
        // Nearest-rank median of the keyframe sizes [50 kB, 400 kB] is 50 kB.
        assert!((k.size_ratio.unwrap() - 1.0).abs() < 1e-9);
        let r = a.rate.unwrap();
        assert_eq!((r.cap_kbps, r.cuts, r.frames_lost), (50_000, 1, 2));
        assert_eq!(r.settled_kbps, 40_000.0);
        assert_eq!(r.received_max_kbps, Some(49_000));
        assert_eq!(r.mean_loss_permille, Some(10.0));
    }

    fn link(host_us: u64) -> LinkReport {
        LinkReport {
            session: 0,
            host_us,
            interval_us: 100_000,
            delay_gradient_us: 0,
            loss_permille: 0,
            received_kbps: 49_000,
            frames_lost: 0,
        }
    }

    /// A stream that fills its 50 Mbit/s, is cut twice, recovers in part, and then has little to
    /// send: which reports rate control could act on, each cut, and the bitrate over time.
    #[test]
    fn a_run_with_cuts_shows_its_bitrate_over_time() {
        let mut t = run();
        let first = t.host[0].capture_us;
        // 100 frames a second: 62,500 B a frame is 50 Mbit/s.
        for (i, h) in t.host.iter_mut().enumerate() {
            (h.bitrate_kbps, h.encoded_bytes) = match i {
                0..400 => (50_000, 62_500),
                400..500 => (25_000, 31_250), // 4 s: exactly half is not under half
                500..600 => (20_000, 25_000), // 5 s
                600..800 => (40_000, 50_000),
                _ => (40_000, 20_000), // 16 Mbit/s of 40: app-limited
            };
        }
        // Reports every 100 ms, each just after a frame was sent, and a late one 1 ms after another.
        t.link = (1..100)
            .map(|i| link(first + i * 100_000 + 5_000))
            .collect();
        t.link.push(link(first + 1_006_000));
        let r = analyze(&t, 0).rate.unwrap();
        let cut = |at_s, from_kbps, to_kbps| Cut {
            session: 0,
            at_s,
            from_kbps,
            to_kbps,
        };
        assert_eq!(
            r.cut_list,
            [cut(4.0, 50_000, 25_000), cut(5.0, 25_000, 20_000)]
        );
        assert_eq!((r.cuts, r.lowest_kbps), (2, 20_000));
        assert!((r.seconds - 9.99).abs() < 1e-9);
        assert!((r.under_half_s - 1.0).abs() < 1e-9, "{r:?}");
        // 4 s at 50, 1 at 25, 1 at 20, 3.99 at 40 Mbit/s.
        assert!((r.mean_kbps - 404_600.0 / 9.99).abs() < 1e-6, "{r:?}");
        // The same, but 1.99 s at 16 Mbit/s.
        assert!((r.sent_kbps - 356_840.0 / 9.99).abs() < 1e-6, "{r:?}");
        // The reports at 8.105 s and later saw only small frames. The late one shares the rate of
        // the one before it instead of reading 0.
        assert_eq!((r.reports, r.busy_reports), (100, 81));

        // Bars: 14 of 50 Mbit/s. Rate control acts on none of the reports.
        for h in &mut t.host {
            (h.bitrate_kbps, h.encoded_bytes) = (50_000, 17_500);
        }
        let r = analyze(&t, 0).rate.unwrap();
        assert_eq!((r.reports, r.busy_reports, r.cuts), (100, 0, 0));
        // A second session: its cut has its own zero, and the step between sessions is no cut.
        let mut second: Vec<_> = (0..200)
            .map(|i| host(1, i, first + 60_000_000 + u64::from(i) * 10_000))
            .collect();
        for h in &mut second {
            h.bitrate_kbps = 40_000;
        }
        second[150].bitrate_kbps = 30_000;
        t.host.extend(second);
        let r = analyze(&t, 0).rate.unwrap();
        assert_eq!(
            r.cut_list,
            [Cut {
                session: 1,
                ..cut(1.5, 40_000, 30_000)
            }]
        );
        assert!((r.seconds - 9.99 - 1.99).abs() < 1e-9, "no time between");
    }

    #[test]
    fn idrs_and_cuts_during_feedback_silence_are_counted() {
        let mut t = run();
        let first = t.host[0].capture_us;
        // Reports every 100 ms up to 3 s, from 4.2 s to 6 s and from 6.6 s to 9 s; the run's last
        // frame is at 9.99 s.
        t.link = (0..=30)
            .chain(42..=60)
            .chain(66..=90)
            .map(|i| link(first + i * 100_000))
            .collect();
        t.host[340].keyframe = true; // 3.4 s: a gap, but under 500 ms
        t.host[380].keyframe = true; // 3.8 s: silence
        for h in &mut t.host[390..] {
            h.bitrate_kbps = 42_500; // the silence cut at 3.9 s
        }
        // A 600 ms hiccup: cut at 6.505 s, the replacement encoder's IDR at 6.7 s, after the
        // next report (6.6 s).
        t.host[670].keyframe = true;
        for h in &mut t.host[670..] {
            h.bitrate_kbps = 36_125;
        }
        let s = analyze(&t, 0).silence;
        // (3.5 s, 4.2 s], (6.5 s, 6.6 s] and (9.5 s, 9.99 s].
        assert_eq!((s.windows, s.keyframes, s.cuts), (3, 2, 2), "{s:?}");
        assert!((s.seconds - 1.29).abs() < 1e-9, "{s:?}");

        t.link.clear();
        assert_eq!(
            analyze(&t, 0).silence,
            Silence::default(),
            "never reported: no timeout"
        );
    }

    #[test]
    fn script_matches_the_engine_schedule() {
        assert!(script_moving(0) && script_moving(SCRIPT_PHASE_US - 1));
        assert!(!script_moving(SCRIPT_PHASE_US) && !script_moving(2 * SCRIPT_PHASE_US - 1));
        assert!(script_moving(2 * SCRIPT_PHASE_US));
    }

    /// 45 s of `--test-pattern scripted` at 100 fps: moving 0–10 s, 20–30 s, 40–45 s; the still
    /// phases send only a forced keyframe at 15 s. A cut seen at 21.3 s (decided at motion start,
    /// live after the replacement encoder's lag) and one at 25 s, a raise at 40.3 s.
    fn scripted_run() -> Telemetry {
        let host: Vec<_> = (0..4500u32)
            .filter(|i| script_moving(u64::from(*i) * 10_000) || *i == 1500)
            .map(|i| {
                let mut h = host(0, i, BEHIND + 1_000_000 + u64::from(i) * 10_000);
                h.keyframe |= i == 1500;
                h.bitrate_kbps = match i {
                    ..2130 => 50_000,
                    2130..2500 => 40_000,
                    2500..4030 => 30_000,
                    _ => 35_000,
                };
                h
            })
            .collect();
        let mut t = run();
        t.client = host.iter().map(|h| client(h, BEHIND)).collect();
        t.host = host;
        t
    }

    #[test]
    fn scripted_run_is_split_by_phase() {
        let s = scripted(&scripted_run(), 2_000_000, None);
        // Measured 2 s to 44.99 s: moving 8 + 10 + 4.99 s, still 20 s.
        assert!((s.moving.seconds - 22.99).abs() < 1e-9, "{s:?}");
        assert!((s.still.seconds - 20.0).abs() < 1e-9, "{s:?}");
        assert_eq!((s.motion_starts, s.motion_start_cuts), (2, 1));
        assert_eq!((s.moving.keyframes, s.moving.bitrate_changes), (0, 3));
        assert_eq!((s.still.keyframes, s.still.bitrate_changes), (1, 0));
        assert!((s.moving.per_minute(3) - 3.0 * 60.0 / 22.99).abs() < 1e-9);
        let n = |p: &Phase, name: &str| {
            p.stages
                .iter()
                .find(|(n, _)| *n == name)
                .and_then(|(_, p)| p.map(|p| p.n))
        };
        // 800 + 1000 + 500 moving frames after the warm-up; transport needs the clock fit.
        assert_eq!(n(&s.moving, "capture"), Some(2300));
        assert_eq!(n(&s.moving, "transport"), Some(2300));
        assert_eq!(n(&s.still, "total"), Some(1));

        // A warm-up past the first transition leaves it uncounted, and its cut with it.
        let late = scripted(&scripted_run(), 20_600_000, None);
        assert_eq!((late.motion_starts, late.motion_start_cuts), (1, 0));
        // Phase time with no measured span is zero, never a panic.
        assert_eq!(scripted(&Telemetry::default(), 0, None).moving.seconds, 0.0);
    }

    /// A real desktop with the harness's window (#103): frames before the window moves, then its
    /// 40 s schedule from 7 s on, the engine's repeat of the last picture in each still phase, a
    /// clock tick in one of them, and a frame when it closes.
    #[test]
    fn automatic_motion_is_split_by_the_windows_own_schedule() {
        let zero = BEHIND + 7_000_000;
        let motion = Motion {
            session: 1,
            start_us: zero,
            seconds: 40.0,
            refresh_hz: 100,
            cpu_percent: 0.5,
        };
        let mut t = Telemetry::default();
        let mut push = |session, at: u64| {
            let id = t.host.len() as u32;
            t.host.push(host(session, id, at));
        };
        push(0, zero + 1_000_000); // another session
        push(1, zero - 5_000_000); // the desktop's first picture
        push(1, zero - 500_000); // the window appears
        for i in 0..4000u64 {
            let into = i * 10_000 % (2 * SCRIPT_PHASE_US);
            let late = if i < 2000 { 0 } else { 40_000 };
            if (late..SCRIPT_PHASE_US - 40_000).contains(&into) {
                push(1, zero + i * 10_000);
            }
        }
        push(1, zero + 9_950_000 + TRAIL_US);
        push(1, zero + 29_950_000 + TRAIL_US);
        push(1, zero + 15_000_000);
        push(1, zero + 40_000_500);
        let s = scripted(&t, 2_000_000, Some(&motion));
        assert_eq!((s.moving.frames, s.still.frames), (996 + 992, 3), "{s:?}");
        assert!((s.moving.seconds - 20.0).abs() < 1e-5, "{s:?}");
        assert!((s.still.seconds - 20.0).abs() < 1e-5, "{s:?}");
        assert_eq!(s.motion_starts, 1);
        assert_eq!(expected_repeats(&motion), 2);
        for (seconds, n) in [(0.0, 0), (10.0, 0), (15.0, 1), (30.0, 1), (120.0, 6)] {
            let m = Motion {
                seconds,
                ..motion.clone()
            };
            assert_eq!(expected_repeats(&m), n, "{seconds} s");
        }
    }

    /// `DeskMover.cs` moves the window on the same schedule.
    #[test]
    fn the_window_has_the_same_phases() {
        let cs = include_str!("../DeskMover.cs");
        assert!(cs.contains(&format!("long PhaseUs = {SCRIPT_PHASE_US};")));
    }

    #[test]
    fn clock_fit_recovers_drift_and_measures_the_stale_estimate() {
        // 40 ppm drift; one fast sample at t = 1 s, then slow ones (rtt 2 ms, offset +1 ms off).
        let drift = 40e-6;
        let off = |t: u64| 1_000_000.0 + drift * t as f64;
        let mut s = vec![sample(1_000_000, off(1_000_000) as i64, 200)];
        for i in 2..=20u64 {
            let t = i * 1_000_000;
            let rtt = if i % 4 == 0 { 220 } else { 2_000 };
            let skew = if rtt == 2_000 { 1_000.0 } else { 0.0 };
            s.push(sample(t, (off(t) + skew) as i64, rtt));
        }
        let f = fit_clock(&s).unwrap();
        assert!(
            (f.drift_ppm.unwrap() - 40.0).abs() < 0.5,
            "{:?}",
            f.drift_ppm
        );
        assert!((f.offset_at(10_000_000) - off(10_000_000)).abs() < 2.0);
        assert_eq!((f.samples, f.min_rtt_us), (20, 200));
        // Just before t = 2 s the live estimate is the 1 s sample: 40 µs of drift.
        assert!(
            (f.live_error_us[0] - 40.0).abs() < 2.0,
            "{:?}",
            f.live_error_us
        );
        // The 1 s sample stays the minimum for 8 samples: just before t = 9 s, 8 s old = 320 µs.
        assert!(
            (f.live_error_us[7] - 320.0).abs() < 2.0,
            "{:?}",
            f.live_error_us
        );
        assert_eq!(f.live_error_us.len(), 19);
    }

    #[test]
    fn short_or_sparse_clock_falls_back_to_the_best_sample() {
        let f = fit_clock(&[sample(5, 100, 900), sample(1_000_005, 130, 300)]).unwrap();
        assert_eq!((f.drift_ppm, f.offset_at(7)), (None, 130.0));
        assert_eq!(fit_clock(&[]), None);
    }

    fn bench(os: &str, mode: &str, p99: Option<u64>) -> Bench {
        Bench {
            os: os.into(),
            mode: mode.into(),
            frames: 10,
            received: 10,
            lost: 0,
            p50_us: p99,
            p99_us: p99,
        }
    }

    #[test]
    fn quic_overhead_sums_both_devices_conservatively() {
        let b = [
            bench("windows", "quic", Some(900)),
            bench("windows", "udp", Some(500)),
            bench("android", "quic", Some(1_700)),
            bench("android", "udp", Some(1_200)),
        ];
        let q = quic_overhead(&b);
        assert_eq!(
            q.per_os,
            vec![("windows".into(), 0.4), ("android".into(), 0.5)]
        );
        assert!((q.total_ms.unwrap() - 0.9).abs() < 1e-9);
        assert_eq!(q.check, Check::Pass);

        let mut slow = b.clone();
        slow[2].p99_us = Some(1_900);
        assert_eq!(quic_overhead(&slow).check, Check::Fail);

        // QUIC faster than UDP on one device does not offset the other.
        let mut faster = b.clone();
        faster[0].p99_us = Some(100);
        assert!((quic_overhead(&faster).total_ms.unwrap() - 0.5).abs() < 1e-9);

        assert_eq!(quic_overhead(&b[..2]).check, Check::Incomplete);
        let lost = [
            b[0].clone(),
            bench("windows", "udp", None),
            b[2].clone(),
            b[3].clone(),
        ];
        assert_eq!(quic_overhead(&lost).check, Check::Incomplete);
    }

    fn guard(bench_ok: bool) -> Guard {
        Guard {
            idle_minutes: 30.0,
            on_ac: true,
            cpu_load_pct: 3.0,
            free_ram_gb: 6.0,
            policy: Policy { bench_ok },
        }
    }

    #[test]
    fn a_run_is_valid_only_if_every_check_was_bench_ok() {
        assert!(valid(&[guard(true), guard(true)]));
        assert!(!valid(&[guard(true), guard(false)]));
        assert!(!valid(&[]));
    }

    /// [`run`] with both drop counters at 0, every encode (and so every total) `extra_us`
    /// longer.
    fn counted(extra_us: u64) -> Telemetry {
        let mut t = run();
        for h in &mut t.host {
            h.encode_end_us += extra_us;
            h.send_us += extra_us;
        }
        t.client = t.host.iter().map(|h| client(h, BEHIND)).collect();
        t.host_drops = Some(0);
        t.client_drops = BTreeMap::from([(0, 0)]);
        t
    }

    fn info(commit: &str) -> RunInfo {
        RunInfo {
            date: "2026-12-21 03:00".into(),
            commit: commit.into(),
            transport: "wifi".into(),
            pattern: GATED_PATTERN.into(),
            device: "SM-X906B".into(),
            setup: Setup {
                keys: BTreeMap::from([("android_version".into(), "16".into())]),
                info: BTreeMap::from([("gpu_driver".into(), "31.0.101.5592".into())]),
            },
            motion: None,
        }
    }

    /// The baseline of five runs whose encode is 0, 0.1, … 0.4 ms longer than [`run`]'s.
    fn baseline() -> TransportBaseline {
        let a: Vec<Analysis> = (0..5).map(|k| analyze(&counted(k * 100), 0)).collect();
        let i = info("abc1234");
        let g = [guard(true), guard(true)];
        let runs: Vec<BaselineRun> = a
            .iter()
            .map(|a| BaselineRun {
                name: "r",
                info: &i,
                analysis: a,
                guards: &g,
            })
            .collect();
        baseline_from(&runs).unwrap().unwrap()
    }

    fn cx<'a>(
        setup: &'a Setup,
        baseline: Option<&'a TransportBaseline>,
        confirm: Option<&'a [String]>,
    ) -> Context<'a> {
        Context {
            valid: true,
            pattern: GATED_PATTERN,
            transport: Transport::Wifi,
            setup,
            baseline,
            confirm,
        }
    }

    fn set(a: &mut Analysis, name: &str, p: Option<Pct>) {
        a.stages.iter_mut().find(|(n, _)| *n == name).unwrap().1 = p;
    }

    fn pct(p50: f64, p99: f64) -> Option<Pct> {
        Some(Pct {
            n: 1000,
            p50,
            p95: p99,
            p99,
            max: p99,
        })
    }

    pub(crate) fn base(p99: f64, p99_spread: f64) -> BaseStage {
        BaseStage {
            n: 14_000,
            p50: p99,
            p95: p99,
            p99,
            p99_spread,
        }
    }

    #[test]
    fn rule_table_threshold_is_the_largest_of_ten_percent_floor_and_twice_the_spread() {
        // (stage, base p99, S, R_base, R_run, T)
        for (stage, p99, s, rb, rr, t) in [
            ("send", 0.1, 0.0, 0, 0, 0.25),              // floor, not 10 µs
            ("decode", 1.0, 0.0, 0, 0, 0.25),            // floor beats 10 %
            ("encode", 10.0, 0.3, 0, 0, 1.0),            // 10 %
            ("encode", 10.0, 0.8, 0, 0, 1.6),            // 2 × S
            ("transport", 5.0, 0.0, 100, 100, 1.0),      // clock floor 1 ms
            ("transport", 5.0, 0.0, 3_000, 2_000, 5.05), // R_base + R_run + 50 µs
            ("total", 30.0, 1.0, 400, 400, 3.0),         // 10 %
            ("total", 30.0, 1.0, 3_000, 2_000, 5.05),
        ] {
            let got = threshold(stage, &base(p99, s), rb, rr);
            assert!((got - t).abs() < 1e-9, "{stage} {p99} {s}: {got} != {t}");
            assert!(
                !regressed(p99, p99 + t, got),
                "{stage}: exactly at T passes"
            );
            assert!(regressed(p99, p99 + t + 0.01, got), "{stage}: past T fails");
            assert!(!regressed(p99, p99 - 5.0, got), "{stage}: faster passes");
        }
    }

    #[test]
    fn the_slo_cap_gates_total_whatever_the_baseline() {
        let s = Setup::default();
        let mut a = analyze(&counted(0), 0);
        assert_eq!(gate(&a, &cx(&s, None, None)).verdict, Verdict::NoBaseline);
        assert_eq!(slo_cap_ms(Transport::Usb), (20.0, 40.0));
        set(&mut a, "total", pct(30.0, 80.0));
        assert_eq!(
            gate(&a, &cx(&s, None, None)).verdict,
            Verdict::NoBaseline,
            "at the caps"
        );
        set(&mut a, "total", pct(30.0, 80.01));
        let g = gate(&a, &cx(&s, None, None));
        assert_eq!(
            (g.verdict, g.failed.clone()),
            (Verdict::Unconfirmed, vec!["cap:p99".to_string()])
        );
        set(&mut a, "total", pct(30.01, 40.0));
        assert_eq!(gate(&a, &cx(&s, None, None)).failed, ["cap:p50"]);
        // A baseline that already breaks the SLO does not excuse it.
        let b = baseline();
        let mut ok = analyze(&counted(200), 0);
        set(&mut ok, "total", pct(31.0, 79.0));
        assert_eq!(
            gate(&ok, &cx(&s, Some(&b), None)).failed,
            ["cap:p50", "total"]
        );
        set(&mut a, "total", None);
        assert_eq!(
            gate(&a, &cx(&s, None, None)).failed,
            ["cap:p50", "cap:p99"],
            "a missing total fails the cap"
        );
        // USB gates after M1-14.
        let usb = Context {
            transport: Transport::Usb,
            ..cx(&s, None, None)
        };
        assert_eq!(gate(&a, &usb).verdict, Verdict::UngatedTransport);
    }

    #[test]
    fn check_b_against_a_five_run_baseline_and_a_missing_stage() {
        let b = baseline();
        let s = b.setup();
        let enc = b.stage("encode").unwrap();
        assert!(
            (enc.p99 - 3.2).abs() < 1e-9 && (enc.p99_spread - 0.4).abs() < 1e-9,
            "{enc:?}"
        );
        // encode T = max(0.32, 0.25, 0.8) = 0.8 ms.
        let g = gate(&analyze(&counted(1_000), 0), &cx(&s, Some(&b), None));
        assert_eq!(
            (g.verdict, g.failed.len()),
            (Verdict::Pass, 0),
            "+0.8 ms is at T: {g:?}"
        );
        let g = gate(&analyze(&counted(1_100), 0), &cx(&s, Some(&b), None));
        assert_eq!(g.verdict, Verdict::Unconfirmed);
        assert_eq!(g.failed, ["encode"], "total's 10 % is 1.15 ms: {g:?}");
        let row = g.rows.iter().find(|r| r.stage == "encode").unwrap();
        assert!((row.threshold.unwrap() - 0.8).abs() < 1e-9 && row.regressed);
        // A gated stage the run lacks fails.
        let mut a = analyze(&counted(200), 0);
        set(&mut a, "decode", None);
        assert_eq!(gate(&a, &cx(&s, Some(&b), None)).failed, ["decode"]);
    }

    #[test]
    fn completeness_needs_the_counters_at_zero_and_98_percent_of_the_frames() {
        let s = Setup::default();
        let v = |t: &Telemetry, fps: Option<f64>| {
            let mut b = baseline();
            if let Some(f) = fps {
                b.fps = f;
            }
            let s = b.setup();
            gate(&analyze(t, 0), &cx(&s, Some(&b), None))
        };
        let mut t = counted(200);
        assert_eq!(v(&t, None).verdict, Verdict::Pass);
        t.host_drops = None;
        let g = gate(&analyze(&t, 0), &cx(&s, None, None));
        assert_eq!(g.verdict, Verdict::Incomplete);
        assert!(
            g.incomplete[0].contains("no telemetry drop counter"),
            "{g:?}"
        );
        t.host_drops = Some(1);
        assert!(
            v(&t, None).incomplete[0].contains("1 telemetry records dropped (engine 1, app 0)")
        );
        let mut t = counted(200);
        t.client_drops.clear();
        assert!(v(&t, None).incomplete[0].contains("no telemetry drop counter"));
        // 1000 frames in 9.99 s: 100.1 fps against 98 % of the baseline's rate.
        let t = counted(200);
        assert_eq!(v(&t, Some(102.1)).verdict, Verdict::Pass);
        assert!(v(&t, Some(102.2)).incomplete[0].contains("host frame rate 100.1 fps"));
        // 98 % of the host frames with client records is complete, one less is not.
        let mut t = counted(200);
        t.client.truncate(980);
        assert_eq!(v(&t, None).verdict, Verdict::Pass);
        t.client.truncate(979);
        let g = v(&t, None);
        assert_eq!(g.verdict, Verdict::Incomplete);
        assert!(
            g.incomplete[0].contains("client records for 979 of 1000"),
            "{g:?}"
        );
        // A gated stage with too few values: 979 decodes of 1000 matched frames.
        let mut t = counted(200);
        for c in &mut t.client[..21] {
            c.decode_out_us = 0;
        }
        let g = v(&t, None);
        assert!(
            g.incomplete
                .iter()
                .any(|w| w.starts_with("decode: n 979 of 1000")),
            "{g:?}"
        );
        assert_eq!(
            gate(&analyze(&t, 0), &cx(&s, None, None)).verdict,
            Verdict::NoBaseline,
            "not gated without a baseline"
        );
    }

    /// [`counted`] with the frame sizes of a real gpu-bars run: every 20th frame after its warm-up.
    fn sized(csv: &str) -> Telemetry {
        let mut t = counted(0);
        let rows: Vec<Vec<u32>> = csv
            .lines()
            .skip(1)
            .map(|l| l.split(',').map(|x| x.parse().unwrap()).collect())
            .collect();
        t.host.truncate(rows.len());
        t.client.truncate(rows.len());
        for (h, row) in t.host.iter_mut().zip(&rows) {
            (h.bitrate_kbps, h.encoded_bytes, h.keyframe) = (row[0], row[1], row[2] == 1);
        }
        t
    }

    /// Runs 990, 991 and 997 of 2026-12-25 (#218): no, 38 % and 47 % shrunken frames.
    fn real_runs() -> [Analysis; 3] {
        [
            include_str!("../tests/data/shrunken-990.csv"),
            include_str!("../tests/data/shrunken-991.csv"),
            include_str!("../tests/data/shrunken-997.csv"),
        ]
        .map(|csv| analyze(&sized(csv), 0))
    }

    #[test]
    fn shrunken_frames_are_told_from_small_ones() {
        for (a, share) in real_runs().iter().zip([0.0, 0.384, 0.475]) {
            assert!((a.sizes.shrunken - share).abs() < 0.005, "{:?}", a.sizes);
            assert!((a.sizes.normal_bytes - 14_969.0).abs() < 50.0);
        }
        let sizes = |f: fn(usize, &mut HostFrame)| {
            let mut t = counted(0);
            t.host.iter_mut().enumerate().for_each(|(i, h)| f(i, h));
            analyze(&t, 0).sizes
        };
        // Small by nature: every P-frame is, so none is shrunken.
        assert_eq!(sizes(|_, h| h.encoded_bytes = 300).shrunken, 0.0);
        // After a cut to 2.5 Mbit/s a frame has 3.1 KB to spend at 100 fps: 3 KB is normal there,
        // though under a fifth of the 50 KB before the cut, and 500 B is not.
        assert_eq!(
            sizes(|i, h| if i >= 500 {
                (h.bitrate_kbps, h.encoded_bytes) = (2_500, 3_000);
            })
            .shrunken,
            0.0
        );
        let cut = sizes(|i, h| {
            if i >= 500 {
                (h.bitrate_kbps, h.encoded_bytes) = (2_500, 500);
            }
        });
        assert!((cut.shrunken - 500.0 / 999.0).abs() < 1e-9, "{cut:?}");
    }

    #[test]
    fn total_over_full_size_frames_leaves_out_the_shrunken_ones() {
        let mut t = counted(0);
        // Every third frame is shrunken and 4 ms faster.
        for i in (1..1000).step_by(3) {
            t.host[i].encoded_bytes = 1_000;
            t.client[i].rendered_us -= 4_000;
        }
        let a = analyze(&t, 0);
        let (all, full) = (stage(&a, "total"), a.total_full.unwrap());
        assert_eq!((all.n, full.n), (1000, 667));
        assert!((full.p50 - 11.3).abs() < 1e-9 && full.p50 == full.p99);
    }

    fn baseline_of(runs: [&Analysis; 5]) -> Result<Option<TransportBaseline>, Vec<String>> {
        let (i, g) = (info("abc1234"), [guard(true), guard(true)]);
        baseline_from(&runs.map(|analysis| BaselineRun {
            name: "r9",
            info: &i,
            analysis,
            guards: &g,
        }))
    }

    #[test]
    fn runs_with_another_mean_frame_size_are_not_compared() {
        let [full, some, half] = real_runs();
        let b = baseline_of([&full; 5]).unwrap().unwrap();
        let s = b.setup();
        let judge = |a: &Analysis| gate(a, &cx(&s, Some(&b), None));
        assert_eq!(judge(&full).verdict, Verdict::Pass);
        assert_eq!(judge(&full).not_comparable, None);
        // One cut to 7.5 Mbit/s halfway, and the frames a forced keyframe then brings (#218): no
        // frame is shrunken, but the run sends far less.
        let mut t = sized(include_str!("../tests/data/shrunken-990.csv"));
        let n = t.host.len();
        for h in &mut t.host[n / 2..] {
            (h.bitrate_kbps, h.encoded_bytes) = (7_500, 2_991);
        }
        let cut = analyze(&t, 0);
        assert_eq!(cut.sizes.shrunken, 0.0);
        // Nothing but shrunken frames: a share of 0 as well.
        t.host.iter_mut().for_each(|h| h.encoded_bytes = 480);
        let all = analyze(&t, 0);
        assert_eq!(all.sizes.shrunken, 0.0);
        for a in [&some, &half, &cut, &all] {
            let g = judge(a);
            assert_eq!(g.verdict, Verdict::Incomplete, "{:?}", a.sizes);
            let why = g.not_comparable.unwrap();
            assert!(why.contains("the baseline's 149"), "{why}");
            let refused = baseline_of([&full, &full, &full, &full, a]).unwrap_err();
            assert_eq!(refused.len(), 1, "{refused:?}");
            assert!(refused[0].starts_with("r9: not comparable: "));
        }
        for (factor, verdict) in [
            (1.09, Verdict::Pass),
            (0.91, Verdict::Pass),
            (1.11, Verdict::Incomplete),
            (0.89, Verdict::Incomplete),
        ] {
            let mut a = full.clone();
            a.sizes.mean_bytes *= factor;
            assert_eq!(judge(&a).verdict, verdict, "{factor}");
        }
    }

    #[test]
    fn the_slo_cap_counts_in_a_run_that_is_not_comparable() {
        let [full, mut a, _] = real_runs();
        let b = baseline_of([&full; 5]).unwrap().unwrap();
        let s = b.setup();
        let judge = |a: &Analysis, confirm: Option<&[String]>| {
            let g = gate(a, &cx(&s, Some(&b), confirm));
            (g.verdict, g.failed)
        };
        let (cap, stage) = (["cap:p99".to_string()], ["decode".to_string()]);
        // Under the cap it neither passes nor excuses a first failure.
        assert_eq!(judge(&a, None), (Verdict::Incomplete, vec![]));
        assert_eq!(judge(&a, Some(&cap)).0, Verdict::Incomplete);
        // `total` is past its threshold too, but only the cap is named.
        set(&mut a, "total", pct(20.0, 90.0));
        assert_eq!(judge(&a, None), (Verdict::Unconfirmed, cap.to_vec()));
        assert_eq!(judge(&a, Some(&cap)).0, Verdict::Fail);
        assert_eq!(judge(&a, Some(&stage)).0, Verdict::Incomplete);
        // Dropped records can hide the tail: such a run judges nothing.
        a.drops.host = Some(1);
        assert_eq!(judge(&a, None).0, Verdict::Incomplete);
    }

    #[test]
    fn a_first_failure_is_confirmed_only_by_the_same_stage_or_cap() {
        let b = baseline();
        let s = b.setup();
        let slow = analyze(&counted(1_100), 0);
        let fine = analyze(&counted(200), 0);
        let first = gate(&slow, &cx(&s, Some(&b), None));
        assert_eq!(first.verdict, Verdict::Unconfirmed);
        let named = first.failed.clone();
        assert_eq!(
            gate(&slow, &cx(&s, Some(&b), Some(&named))).verdict,
            Verdict::Fail
        );
        assert_eq!(
            gate(&fine, &cx(&s, Some(&b), Some(&named))).verdict,
            Verdict::Flaky
        );
        let mut other = fine.clone();
        set(&mut other, "decode", pct(4.0, 9.0));
        let g = gate(&other, &cx(&s, Some(&b), Some(&named)));
        assert_eq!(
            (g.verdict, g.failed.clone()),
            (Verdict::Flaky, vec!["decode".to_string()])
        );
        let cap = ["cap:p99".to_string()];
        let mut over = fine.clone();
        set(&mut over, "total", pct(20.0, 90.0));
        assert_eq!(
            gate(&over, &cx(&s, Some(&b), Some(&cap))).verdict,
            Verdict::Fail
        );
    }

    #[test]
    fn a_changed_key_makes_the_baseline_stale_and_a_changed_information_field_does_not() {
        let b = baseline();
        let a = analyze(&counted(200), 0);
        let mut s = b.setup();
        s.info.insert("gpu_driver".into(), "32.0.101.6000".into());
        let g = gate(&a, &cx(&s, Some(&b), None));
        assert_eq!(
            (g.verdict, g.info_changed.clone()),
            (Verdict::Pass, vec!["gpu_driver".to_string()])
        );
        s.keys.insert("android_version".into(), "17".into());
        let g = gate(&a, &cx(&s, Some(&b), None));
        assert_eq!(
            (g.verdict, g.stale.clone()),
            (Verdict::StaleBaseline, vec!["android_version".to_string()])
        );
        s.keys.clear();
        assert_eq!(
            gate(&a, &cx(&s, Some(&b), None)).stale,
            ["android_version"],
            "a key gone is a change"
        );
    }

    #[test]
    fn a_changed_band_is_stale_before_a_short_frame_rate_but_no_counter_is_incomplete() {
        let b = baseline();
        let mut s = b.setup();
        s.keys.insert("wifi_band".into(), "6 GHz".into());
        let mut slow = baseline();
        slow.fps = 1000.0; // this run's ~100 fps is far under 98 % of it
        let a = analyze(&counted(200), 0);
        let g = gate(&a, &cx(&s, Some(&slow), None));
        assert_eq!(g.verdict, Verdict::StaleBaseline, "{g:?}");
        assert!(!g.incomplete.is_empty(), "the shortfall is still reported");
        let mut t = counted(200);
        t.host_drops = None;
        let g = gate(&analyze(&t, 0), &cx(&s, Some(&b), None));
        assert_eq!(g.verdict, Verdict::Incomplete, "{g:?}");
    }

    #[test]
    fn noisy_and_other_patterns_never_gate() {
        let s = Setup::default();
        let mut t = counted(0);
        t.host_drops = Some(9);
        let a = analyze(&t, 0);
        let noisy = Context {
            valid: false,
            ..cx(&s, None, None)
        };
        assert_eq!(gate(&a, &noisy).verdict, Verdict::Noisy);
        for pattern in ["scripted", "gpu-noise"] {
            let other = Context {
                pattern,
                ..cx(&s, None, None)
            };
            assert_eq!(gate(&a, &other).verdict, Verdict::OtherPattern);
        }
    }

    #[test]
    fn a_five_run_baseline_round_trips_through_the_file_and_the_gate() {
        let b = baseline();
        assert_eq!(
            (b.commit.as_str(), b.runs.len(), b.r_base_us),
            ("abc1234", 5, 400)
        );
        let total = b.stage("total").unwrap();
        assert!(
            (total.p50 - (11.3 + 0.2)).abs() < 1e-9 && total.n == 1000,
            "{total:?}"
        );
        assert!((b.fps - 100.1).abs() < 0.01, "{}", b.fps);
        assert_eq!(b.runs[0].guards.len(), 2);
        let mut file = BaselineFile::parse(include_str!("../../../bench/baseline.json")).unwrap();
        assert_eq!((file.usb.is_none(), file.wifi.is_none()), (true, true));
        file.set(Transport::Wifi, b.clone());
        let back = BaselineFile::parse(&serde_json::to_string_pretty(&file).unwrap()).unwrap();
        assert_eq!(back.get(Transport::Wifi), Some(&b));
        assert_eq!(
            back.get(Transport::Usb),
            None,
            "the other transport is untouched"
        );
        let s = b.setup();
        let g = gate(
            &analyze(&counted(200), 0),
            &cx(&s, back.get(Transport::Wifi), None),
        );
        assert_eq!(g.verdict, Verdict::Pass);
        assert!(
            BaselineFile::parse(r#"{"schema":1,"usb":null,"wifi":null}"#)
                .unwrap_err()
                .contains("schema 2")
        );
        // A stage missing in one of the five runs is null.
        let a: Vec<Analysis> = (0..5)
            .map(|k| {
                let mut a = analyze(&counted(k * 100), 0);
                if k == 3 {
                    set(&mut a, "present", None);
                }
                a
            })
            .collect();
        let i = info("abc1234");
        let g2 = [guard(true), guard(true)];
        let runs: Vec<_> = a
            .iter()
            .map(|a| BaselineRun {
                name: "r",
                info: &i,
                analysis: a,
                guards: &g2,
            })
            .collect();
        let b = baseline_from(&runs).unwrap().unwrap();
        assert_eq!((b.stage("present"), b.stages["present"]), (None, None));
    }

    #[test]
    fn a_baseline_refuses_noisy_dropping_mixed_or_dirty_runs() {
        let ok = analyze(&counted(0), 0);
        let mut dropping = counted(0);
        dropping.client_drops.insert(0, 4);
        let dropping = analyze(&dropping, 0);
        let mut uncounted = counted(0);
        uncounted.host_drops = None;
        let uncounted = analyze(&uncounted, 0);
        let (good, bad) = ([guard(true), guard(true)], [guard(true), guard(false)]);
        let clean = info("abc1234");
        let other = info("def5678");
        let dirty = info("abc1234-dirty");
        let pattern = |p: &str| RunInfo {
            pattern: p.into(),
            ..info("abc1234")
        };
        let (scripted, noise) = (pattern("scripted"), pattern("gpu-noise"));
        let mut keyed = info("abc1234");
        keyed.setup.keys.insert("wifi_band".into(), "5 GHz".into());
        let run = |info, analysis, guards| BaselineRun {
            name: "r9",
            info,
            analysis,
            guards,
        };
        let refused = |last: BaselineRun| {
            let mut v: Vec<BaselineRun> = (0..4).map(|_| run(&clean, &ok, &good)).collect();
            v.push(last);
            baseline_from(&v).unwrap_err().join("\n")
        };
        assert!(refused(run(&clean, &ok, &bad)).contains("r9: NOISY"));
        assert!(refused(run(&clean, &dropping, &good)).contains("r9: 4 telemetry records dropped"));
        assert!(refused(run(&clean, &uncounted, &good)).contains("r9: no telemetry drop counter"));
        assert!(
            refused(run(&other, &ok, &good)).contains("commit def5678, the first run's is abc1234")
        );
        assert!(refused(run(&dirty, &ok, &good)).contains("uncommitted changes"));
        assert!(refused(run(&scripted, &ok, &good)).contains("pattern scripted"));
        assert!(refused(run(&noise, &ok, &good)).contains("pattern gpu-noise"));
        assert!(refused(run(&keyed, &ok, &good)).contains("setup keys differ"));
        let four: Vec<_> = (0..4).map(|_| run(&clean, &ok, &good)).collect();
        assert_eq!(
            baseline_from(&four),
            Ok(None),
            "four good runs: nothing yet"
        );
        let six: Vec<_> = (0..6).map(|_| run(&clean, &ok, &good)).collect();
        assert!(baseline_from(&six).unwrap_err()[0].contains("5 runs make a baseline, not 6"));
        assert!(baseline_from(&[]).is_err());
    }

    proptest! {
        #[test]
        fn percentiles_are_ordered_and_taken_from_the_input(v in prop::collection::vec(-1e6f64..1e6, 1..300)) {
            let mut w = v.clone();
            let p = percentiles(&mut w).unwrap();
            prop_assert!(p.p50 <= p.p95 && p.p95 <= p.p99 && p.p99 <= p.max);
            for x in [p.p50, p.p95, p.p99, p.max] {
                prop_assert!(v.contains(&x));
            }
            // Nearest rank: at least p % of the values are at or below the p-th percentile.
            let at_or_below = |x: f64| v.iter().filter(|y| **y <= x).count() * 100;
            prop_assert!(at_or_below(p.p99) >= 99 * v.len());
            prop_assert!(at_or_below(p.p50) >= 50 * v.len());
        }

        #[test]
        fn the_threshold_is_never_below_any_of_its_three_terms(
            stage in prop::sample::select(STAGES.to_vec()),
            p99 in 0.0f64..500.0, spread in 0.0f64..100.0, rb in 0u64..100_000, rr in 0u64..100_000,
        ) {
            let t = threshold(stage, &base(p99, spread), rb, rr);
            let floor = if clock_aligned(stage) { 1.0f64.max((rb + rr + 50) as f64 / 1000.0) } else { 0.25 };
            for term in [0.10 * p99, floor, 2.0 * spread] {
                prop_assert!(t >= term, "{} < {}", t, term);
            }
            prop_assert!([0.10 * p99, floor, 2.0 * spread].contains(&t), "T is one of its terms");
        }

        #[test]
        fn analysis_never_panics_on_arbitrary_records(
            frames in prop::collection::vec((0u32..3, 0u32..50, any::<u64>(), any::<u64>(), any::<bool>()), 0..60),
            samples in prop::collection::vec((0u32..3, any::<u64>(), any::<i64>(), any::<u64>()), 0..30),
            reports in prop::collection::vec((0u32..3, any::<u64>()), 0..20),
            start_us in any::<u64>(),
            seconds in any::<f64>(),
        ) {
            let mut t = Telemetry::default();
            for (session, frame_id, a, b, keyframe) in frames {
                let mut h = host(session, frame_id, a / 2);
                h.keyframe = keyframe;
                h.send_us = b;
                t.client.push(ClientFrame { rendered_us: b, ..client(&h, 0) });
                t.host.push(h);
            }
            for (session, client_us, offset_us, rtt_us) in samples {
                t.clock.push(ClockSample { session, client_us, offset_us, rtt_us });
            }
            for (session, host_us) in reports {
                t.link.push(LinkReport { session, ..link(host_us) });
            }
            let a = analyze(&t, 1_000);
            prop_assert_eq!(a.host_frames, t.host.len());
            let _ = scripted(&t, 1_000, None);
            let motion = Motion { session: 1, start_us, seconds, refresh_hz: 120, cpu_percent: 0.0 };
            let s = scripted(&t, 1_000, Some(&motion));
            prop_assert!(s.moving.frames + s.still.frames <= t.host.iter().filter(|h| h.session == 1).count());
        }
    }
}
