//! From parsed files to the numbers of the summary: per-stage percentiles (ARCHITECTURE section
//! 4), clock alignment, the extra measurements M1-11 owes, and the performance gate (ADR-0012).

use crate::parse::{Bench, ClockSample, Guard, HostFrame, Telemetry};
use serde_json::{Value, json};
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

/// The offline clock alignment of one session: a line through the low-RTT samples, so drift is
/// corrected. Its own error is at most `min_rtt_us / 2` (path asymmetry, as for any NTP-style
/// estimate).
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    /// In [`STAGES`] order, ms.
    pub stages: Vec<(&'static str, Option<Pct>)>,
    pub host_frames: usize,
    pub client_frames: usize,
    /// Host frames with a client record.
    pub matched: usize,
    pub skipped_lines: usize,
    pub seconds: f64,
    pub clock: Option<ClockSummary>,
    /// Transport minus its fastest frame (ms): queueing anywhere on the path, so an upper bound
    /// of the host send-queue delay (ARCHITECTURE section 9).
    pub queueing: Option<Pct>,
    pub keyframes: Keyframes,
    pub rate: Option<Rate>,
}

fn ms(from_us: f64, to_us: f64) -> f64 {
    (to_us - from_us) / 1000.0
}

/// Frames captured in the first `warmup_us` of each session (connection, first IDR, first rate
/// decisions) are left out of the stage percentiles.
pub fn analyze(t: &Telemetry, warmup_us: u64) -> Analysis {
    let mut sessions: BTreeMap<u32, Vec<&HostFrame>> = BTreeMap::new();
    for h in &t.host {
        sessions.entry(h.session).or_default().push(h);
    }
    for frames in sessions.values_mut() {
        frames.sort_by_key(|h| h.capture_us);
    }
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
    let (mut keyframes, mut changes) = (0, 0);
    let (mut key_bytes, mut other_bytes) = (Vec::new(), Vec::new());
    for (session, frames) in &sessions {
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
            let Some(c) = c else { continue };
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
                if h.keyframe {
                    t_key.push(transport);
                } else {
                    t_other.push(transport);
                }
                if c.rendered_us > 0 {
                    v[TOTAL].push(ms(us(h.capture_us), host(c.rendered_us)));
                }
            }
        }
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
        skipped_lines: t.skipped,
        seconds,
        clock: clock_summary(&fits),
        queueing: percentiles(&mut queue),
        keyframes,
        rate: rate(t, &sessions),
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
    let cuts = all
        .windows(2)
        .filter(|w| w[0].session == w[1].session && w[1].bitrate_kbps < w[0].bitrate_kbps)
        .count();
    let n = t.link.len();
    Some(Rate {
        cap_kbps,
        settled_kbps: median(&mut late)?,
        cuts,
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
    }
}

/// ADR-0012: valid only when every idle-guard check of the run said `bench_ok`.
pub fn valid(guards: &[Guard]) -> bool {
    !guards.is_empty() && guards.iter().all(|g| g.policy.bench_ok)
}

/// ADR-0012 / ARCHITECTURE section 4: a p99 that worsens by more than 10 % or by more than 1 ms
/// fails (either one is enough).
pub fn regressed(base_p99: f64, run_p99: f64) -> bool {
    // 1 ns of slack, so float rounding never turns "exactly at the limit" into a failure.
    const EPS: f64 = 1e-6;
    let d = run_p99 - base_p99;
    d > 1.0 + EPS || d > 0.10 * base_p99 + EPS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    /// Not valid (idle/AC/CPU): never gates.
    Noisy,
    /// No stage has a measured baseline yet: nothing to gate.
    NoBaseline,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GateRow {
    pub stage: &'static str,
    pub base_p99: Option<f64>,
    pub run_p99: Option<f64>,
    /// Gated stages only: a baseline exists and this run is worse, or has no value at all.
    pub regressed: bool,
}

pub fn baseline_p99(baseline: &Value, t: Transport, stage: &str) -> Option<f64> {
    baseline[t.key()]["stages"][stage]["p99"].as_f64()
}

pub fn gate(
    valid: bool,
    stages: &[(&'static str, Option<Pct>)],
    baseline: &Value,
    t: Transport,
) -> (Verdict, Vec<GateRow>) {
    let rows: Vec<GateRow> = stages
        .iter()
        .map(|(stage, p)| {
            let base_p99 = baseline_p99(baseline, t, stage);
            let run_p99 = p.map(|p| p.p99);
            let regressed = match (base_p99, run_p99) {
                (Some(b), Some(r)) => regressed(b, r),
                // A stage that was measured before and is missing now must not pass silently.
                (Some(_), None) => true,
                (None, _) => false,
            };
            GateRow {
                stage,
                base_p99,
                run_p99,
                regressed,
            }
        })
        .collect();
    let verdict = if !valid {
        Verdict::Noisy
    } else if rows.iter().all(|r| r.base_p99.is_none()) {
        Verdict::NoBaseline
    } else if rows.iter().any(|r| r.regressed) {
        Verdict::Fail
    } else {
        Verdict::Pass
    };
    (verdict, rows)
}

/// `baseline` with this run's percentiles as the new values for `t`.
pub fn updated_baseline(
    mut baseline: Value,
    t: Transport,
    stages: &[(&'static str, Option<Pct>)],
    date: &str,
    commit: &str,
) -> Value {
    let round = |x: f64| (x * 1000.0).round() / 1000.0;
    let entries: serde_json::Map<String, Value> = stages
        .iter()
        .map(|(name, p)| {
            let v = p.map_or(Value::Null, |p| {
                json!({ "n": p.n, "p50": round(p.p50), "p95": round(p.p95), "p99": round(p.p99) })
            });
            ((*name).to_string(), v)
        })
        .collect();
    baseline[t.key()] = json!({ "run": { "date": date, "commit": commit }, "stages": entries });
    baseline
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::{ClientFrame, LinkReport, Policy};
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
            policy: Policy { bench_ok },
        }
    }

    #[test]
    fn a_run_is_valid_only_if_every_check_was_bench_ok() {
        assert!(valid(&[guard(true), guard(true)]));
        assert!(!valid(&[guard(true), guard(false)]));
        assert!(!valid(&[]));
    }

    #[test]
    fn regression_rule_is_ten_percent_or_one_ms() {
        assert!(!regressed(20.0, 21.0), "+1 ms exactly and 5 %");
        assert!(regressed(20.0, 21.01), "over 1 ms");
        assert!(!regressed(2.0, 2.2), "+10 % exactly");
        assert!(regressed(2.0, 2.21), "over 10 %");
        assert!(!regressed(2.0, 1.0), "faster");
    }

    fn pct(p99: f64) -> Option<Pct> {
        Some(Pct {
            n: 100,
            p50: p99,
            p95: p99,
            p99,
            max: p99,
        })
    }

    #[test]
    fn gate_verdicts() {
        let base: Value = serde_json::from_str(
            r#"{"schema":1,"usb":{"run":null,"stages":{"encode":{"p99":4.0},"decode":null}},"wifi":{"run":null,"stages":{}}}"#,
        )
        .unwrap();
        let ok = [("encode", pct(4.2)), ("decode", pct(9.0))];
        assert_eq!(gate(true, &ok, &base, Transport::Usb).0, Verdict::Pass);
        let bad = [("encode", pct(4.5)), ("decode", pct(9.0))];
        let (v, rows) = gate(true, &bad, &base, Transport::Usb);
        assert_eq!(v, Verdict::Fail);
        assert!(rows[0].regressed && !rows[1].regressed);
        assert_eq!(
            gate(false, &bad, &base, Transport::Usb).0,
            Verdict::Noisy,
            "noisy never gates"
        );
        assert_eq!(
            gate(true, &bad, &base, Transport::Wifi).0,
            Verdict::NoBaseline
        );
        let missing = [("encode", None), ("decode", pct(9.0))];
        assert_eq!(gate(true, &missing, &base, Transport::Usb).0, Verdict::Fail);
    }

    #[test]
    fn baseline_update_round_trips_through_the_gate() {
        let base: Value =
            serde_json::from_str(include_str!("../../../bench/baseline.json")).unwrap();
        assert_eq!(base["schema"], 1);
        let stages = [("encode", pct(4.0)), ("decode", None)];
        assert_eq!(
            gate(true, &stages, &base, Transport::Usb).0,
            Verdict::NoBaseline
        );
        let new = updated_baseline(base, Transport::Usb, &stages, "2026-12-01", "abc1234");
        assert_eq!(new["usb"]["run"]["commit"], "abc1234");
        assert_eq!(new["usb"]["stages"]["decode"], Value::Null);
        assert_eq!(gate(true, &stages, &new, Transport::Usb).0, Verdict::Pass);
        assert_eq!(
            new["wifi"]["run"],
            Value::Null,
            "the other transport is untouched"
        );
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
        fn analysis_never_panics_on_arbitrary_records(
            frames in prop::collection::vec((0u32..3, 0u32..50, any::<u64>(), any::<u64>(), any::<bool>()), 0..60),
            samples in prop::collection::vec((0u32..3, any::<u64>(), any::<i64>(), any::<u64>()), 0..30),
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
            let a = analyze(&t, 1_000);
            prop_assert_eq!(a.host_frames, t.host.len());
        }
    }
}
