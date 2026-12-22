//! The cross-device probe of the ADR-0006 exit check: `loopback_bench probe`
//! (`crates/vetro-transport/examples/probe`) sends the same frames over QUIC and over raw UDP from
//! the PC to the tablet, in blocks A B B A. Here its lines become the difference, how sure it is,
//! and the verdict.

use crate::analyze::{Pct, QUIC_BUDGET_MS, fit_clock, percentiles};
use crate::parse::{self, MAX_LINE_BYTES};
use serde::Deserialize;

/// Above this the percentiles of the two transports no longer cover comparable frames: a p99 is
/// decided by 1 % of them.
pub const MAX_LOSS_DIFFERENCE: f64 = 0.01;
/// Bounds on what a file may claim.
const MAX_PAIRS: usize = 1000;
const MAX_BLOCK: usize = 100_000;

#[derive(Deserialize)]
struct Header {
    frames_per_block: usize,
    pairs: usize,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Quic,
    Udp,
}

/// `id` counts per transport; `sent_us` is the PC's clock, `recv_us` the tablet's.
#[derive(Deserialize)]
struct Frame {
    mode: Mode,
    id: usize,
    sent_us: u64,
    recv_us: u64,
}

#[derive(Deserialize)]
#[serde(tag = "bench", rename_all = "kebab-case")]
enum Line {
    ProbeRun(Header),
    ProbeFrame(Frame),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The whole interval of the p99 difference is within the ADR-0006 limit.
    Pass,
    /// The whole interval is over it.
    Over,
    /// The limit lies inside the interval.
    Unclear,
    /// The two transports lost too different a share of their frames.
    Loss,
    /// No usable output, or too few pairs for an interval.
    Incomplete,
}

/// One transport, all blocks together.
#[derive(Debug, Clone, PartialEq)]
pub struct Side {
    pub sent: usize,
    pub received: usize,
    /// ms from "frame handed to the transport" to "frame complete on the tablet".
    pub time: Option<Pct>,
}

impl Side {
    pub fn loss(&self) -> f64 {
        1.0 - self.received as f64 / self.sent.max(1) as f64
    }
}

/// QUIC − UDP over the block pairs, ms: the median pair and its interval (at least 95 %).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Difference {
    pub median: f64,
    pub low: f64,
    pub high: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub quic: Side,
    pub udp: Side,
    /// After the warm-up pair.
    pub pairs: usize,
    /// Pairs with frames on both sides.
    pub compared: usize,
    /// p50, p95 and p99.
    pub difference: [Option<Difference>; 3],
    /// Pairs whose p99 difference is over the limit.
    pub pairs_over: usize,
    pub check: Check,
}

/// The k-th smallest and k-th largest of n values enclose their median with at least 95 %
/// confidence, whatever the distribution (sign test); `None` below six values. n ≤ [`MAX_PAIRS`].
fn interval_rank(n: usize) -> Option<usize> {
    let mut p = 0.5f64.powi(n as i32); // P(k of n coin tosses are heads), from k = 0
    let (mut tail, mut k) = (0.0, 0);
    while k < n && tail + p <= 0.025 {
        tail += p;
        k += 1;
        p *= (n - k + 1) as f64 / k as f64;
    }
    (k > 0).then_some(k)
}

fn difference(mut v: Vec<f64>) -> Option<Difference> {
    let n = v.len();
    let k = interval_rank(n)?;
    v.sort_by(f64::total_cmp);
    Some(Difference {
        median: v[(n - 1) / 2].midpoint(v[n / 2]),
        low: v[k - 1],
        high: v[n - k],
    })
}

/// `pairs[i]` holds the frame times (ms) of pair i, QUIC then UDP. Within a pair the two blocks are
/// neighbours, so a slow change of the link or a wrong clock offset is in both and cancels; a
/// Wi-Fi episode spoils the few pairs it falls in, which the median ignores.
fn compare(pairs: &[[Vec<f64>; 2]], frames_per_block: usize) -> Probe {
    let side = |m: usize| {
        let mut all: Vec<f64> = pairs.iter().flat_map(|p| p[m].iter().copied()).collect();
        Side {
            sent: pairs.len() * frames_per_block,
            received: all.len(),
            time: percentiles(&mut all),
        }
    };
    let (quic, udp) = (side(0), side(1));
    let at = |v: &[f64]| percentiles(&mut v.to_vec()).map(|p| [p.p50, p.p95, p.p99]);
    let deltas: Vec<[f64; 3]> = pairs
        .iter()
        .filter_map(|[q, u]| {
            let (q, u) = (at(q)?, at(u)?);
            Some([0, 1, 2].map(|i| q[i] - u[i]))
        })
        .collect();
    let difference = [0, 1, 2].map(|i| difference(deltas.iter().map(|d| d[i]).collect()));
    let check = match difference[2] {
        None => Check::Incomplete,
        Some(_) if (quic.loss() - udp.loss()).abs() > MAX_LOSS_DIFFERENCE => Check::Loss,
        Some(d) if d.high <= QUIC_BUDGET_MS => Check::Pass,
        Some(d) if d.low > QUIC_BUDGET_MS => Check::Over,
        Some(_) => Check::Unclear,
    };
    Probe {
        quic,
        udp,
        pairs: pairs.len(),
        compared: deltas.len(),
        difference,
        pairs_over: deltas.iter().filter(|d| d[2] > QUIC_BUDGET_MS).count(),
        check,
    }
}

/// The probe's output; lines that are not its own are ignored. Without the last line (the probe
/// failed) or a clock sample the result is empty and `Incomplete`.
pub fn read(text: &str) -> Probe {
    let mut header = None;
    let mut frames = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.len() > MAX_LINE_BYTES {
            continue;
        }
        match serde_json::from_str(line) {
            Ok(Line::ProbeRun(h)) => header = Some(h),
            Ok(Line::ProbeFrame(f)) => frames.push(f),
            Err(_) => {}
        }
    }
    let header = header.filter(|h: &Header| {
        (1..=MAX_PAIRS).contains(&h.pairs) && (1..=MAX_BLOCK).contains(&h.frames_per_block)
    });
    let (Some(h), Some(clock)) = (header, fit_clock(&parse::telemetry(text).clock)) else {
        return compare(&[], 0);
    };
    let mut pairs = vec![[Vec::new(), Vec::new()]; h.pairs];
    for f in frames {
        if let Some(p) = pairs.get_mut(f.id / h.frames_per_block) {
            let recv = f.recv_us as f64 + clock.offset_at(f.recv_us);
            p[f.mode as usize].push((recv - f.sent_us as f64) / 1000.0);
        }
    }
    // The first pair is the warm-up: QUIC is still finding the datagram size.
    compare(&pairs[1..], h.frames_per_block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fmt::Write;

    /// A block of 100 frames at `base` ms whose p99 is `base + tail`.
    fn block(base: f64, tail: f64) -> Vec<f64> {
        let mut v = vec![base; 98];
        v.extend([base + tail; 2]);
        v
    }

    /// Pairs whose p99 difference is `d[i]` and whose p50 difference is 0.
    fn pairs(d: &[f64]) -> Vec<[Vec<f64>; 2]> {
        d.iter()
            .map(|d| [block(5.0, 8.0 + d), block(5.0, 8.0)])
            .collect()
    }

    #[test]
    fn the_interval_is_the_sign_test_one() {
        // Published table of the two-sided 95 % sign-test ranks.
        for (n, k) in [
            (0, None),
            (5, None),
            (6, Some(1)),
            (8, Some(1)),
            (9, Some(2)),
            (15, Some(4)),
            (20, Some(6)),
            (30, Some(10)),
        ] {
            assert_eq!(interval_rank(n), k, "{n}");
        }
        assert!(interval_rank(MAX_PAIRS).unwrap() < MAX_PAIRS / 2);
    }

    #[test]
    fn pass_when_the_whole_interval_is_within_the_limit() {
        let p = compare(&pairs(&[0.25, 0.5, 0.5, 0.75, 0.75, 1.0]), 100);
        assert_eq!(
            p.difference[2],
            Some(Difference {
                median: 0.625,
                low: 0.25,
                high: 1.0
            })
        );
        // ADR-0006 says "more than 1 ms": exactly 1 ms is still within.
        assert_eq!((p.check, p.pairs_over), (Check::Pass, 0));
        assert_eq!(p.difference[0].unwrap().median, 0.0);
    }

    #[test]
    fn over_when_the_whole_interval_is_over_the_limit() {
        let mut d = [1.25, 1.5, 1.5, 2.0, 2.0, 3.0];
        assert_eq!(compare(&pairs(&d), 100).check, Check::Over);
        d[0] = 1.0;
        assert_eq!(compare(&pairs(&d), 100).check, Check::Unclear);
    }

    #[test]
    fn unclear_when_the_limit_is_inside_the_interval() {
        let p = compare(&pairs(&[-3.0, 0.0, 0.25, 0.5, 0.5, 1.25]), 100);
        assert_eq!((p.check, p.pairs_over), (Check::Unclear, 1));
    }

    #[test]
    fn a_wifi_episode_does_not_decide() {
        // 15 pairs at +0.5 ms; an episode adds 60 ms to the QUIC blocks of three of them.
        let mut v = pairs(&[0.5; 15]);
        for p in &mut v[4..7] {
            p[0].iter_mut().for_each(|ms| *ms += 60.0);
        }
        let p = compare(&v, 100);
        assert_eq!((p.check, p.pairs_over), (Check::Pass, 3));
        // All frames together say something else, and the summary shows both.
        let all = p.quic.time.unwrap().p99 - p.udp.time.unwrap().p99;
        assert!(all > 50.0, "{all}");
    }

    #[test]
    fn stalls_that_only_quic_has_withhold_the_pass() {
        let with = |quic: usize, udp: usize| {
            let mut d = vec![0.5; 26 - quic - udp];
            d.extend(vec![30.0; quic]);
            d.extend(vec![-30.0; udp]);
            compare(&pairs(&d), 100).check
        };
        assert_ne!(with(7, 0), Check::Pass);
        assert_ne!(with(5, 0), Check::Pass, "1 chance in 32");
        // Stalls that hit both alike are the link's, and four pairs can be chance (1 in 16).
        assert_eq!(with(7, 7), Check::Pass);
        assert_eq!(with(4, 0), Check::Pass);
    }

    #[test]
    fn a_connection_that_dies_never_passes() {
        let text = output(10);
        // Both receivers stop with the QUIC connection, so nothing arrives from some pair on.
        let until = |pairs: usize, text: &str| -> String {
            text.lines()
                .filter(|l| match serde_json::from_str(l) {
                    Ok(Line::ProbeFrame(f)) => f.id < pairs * 100,
                    _ => true,
                })
                .map(|l| format!("{l}\n"))
                .collect()
        };
        assert_eq!(read(&text).check, Check::Pass);
        assert_eq!(read(&until(8, &text)).check, Check::Incomplete);
        assert_eq!(read(&until(9, &text)).check, Check::Incomplete);
        // Every pair has frames, but some could not be sent.
        let errors = text.replace("\"send_errors\":0", "\"send_errors\":3");
        assert_eq!(read(&errors).check, Check::Incomplete);
    }

    #[test]
    fn one_episode_that_loses_frames_neither_decides_nor_blocks() {
        for (d, check) in [(0.5, Check::Pass), (2.0, Check::Over)] {
            for lossy in [0, 1] {
                let mut v = pairs(&[d; 26]);
                v[9][lossy].truncate(100 - 63);
                assert_eq!(compare(&v, 100).check, check, "{d} {lossy}");
            }
        }
    }

    #[test]
    fn a_constant_cost_is_seen() {
        // Every QUIC frame 2 ms later: the spread over each block's fastest frame would hide it.
        let v: Vec<_> = (0..8).map(|_| [block(7.0, 8.0), block(5.0, 8.0)]).collect();
        let p = compare(&v, 100);
        assert_eq!(p.check, Check::Over);
        assert!(p.difference.iter().all(|d| d.unwrap().median == 2.0));
    }

    #[test]
    fn too_few_pairs_or_uneven_loss_give_no_verdict() {
        assert_eq!(compare(&pairs(&[0.0; 5]), 100).check, Check::Incomplete);
        let mut v = pairs(&[0.0; 7]);
        v[0][1].clear();
        let p = compare(&v, 100);
        assert_eq!((p.pairs, p.compared, p.check), (7, 6, Check::Loss));
        assert_eq!((p.udp.sent, p.udp.received), (700, 600));
        assert_eq!(compare(&[], 0).check, Check::Incomplete);
    }

    /// The probe's output for `pairs` pairs of 100 frames: the tablet's clock is 7 s behind and
    /// 40 ppm slow, UDP takes 3 ms and QUIC 0.5 ms more.
    fn output(pairs: u64) -> String {
        let tablet = |pc_us: u64| (pc_us - 7_000_000) - (pc_us - 7_000_000) / 25_000;
        let mut t = String::new();
        for i in 0..pairs * 200 {
            let sent = 10_000_000 + i * 10_000;
            let (block, in_block) = (i / 100, i % 100);
            let pair = block / 2;
            let quic = (block + pair) % 2 == 0;
            let (mode, took) = if quic {
                ("quic", 3_500)
            } else {
                ("udp", 3_000)
            };
            if in_block == 0 {
                let at = tablet(sent - 5_000);
                writeln!(
                    t,
                    r#"{{"type":"clock_sample","session":0,"client_us":{at},"offset_us":{},"rtt_us":900}}"#,
                    sent - 5_000 - at
                )
                .unwrap();
            }
            writeln!(
                t,
                r#"{{"bench":"probe-frame","mode":"{mode}","id":{},"sent_us":{sent},"recv_us":{}}}"#,
                pair * 100 + in_block,
                tablet(sent + took)
            )
            .unwrap();
        }
        writeln!(
            t,
            r#"{{"bench":"probe-run","frames_per_block":100,"pairs":{pairs},"bytes":52000,"datagram":1414,"send_errors":0}}"#
        )
        .unwrap();
        t
    }

    #[test]
    fn the_output_gives_times_on_one_clock_without_the_warm_up_pair() {
        let text = output(10);
        let p = read(&text);
        assert_eq!((p.pairs, p.compared, p.check), (9, 9, Check::Pass));
        assert_eq!((p.quic.sent, p.quic.received), (900, 900));
        let near = |x: f64, y: f64| assert!((x - y).abs() < 0.01, "{x} {y}");
        near(p.quic.time.unwrap().p50, 3.5);
        near(p.udp.time.unwrap().p99, 3.0);
        near(p.difference[2].unwrap().median, 0.5);

        // The probe stopped half-way: no last line.
        let cut = &text[..text.len() / 2];
        assert_eq!(read(cut).check, Check::Incomplete);
        assert_eq!(
            read("Error: the listener did not start").check,
            Check::Incomplete
        );
    }

    proptest! {
        #[test]
        fn any_text_never_panics(text in "\\PC{0,400}", id in any::<usize>(), n in any::<usize>(), pairs in any::<usize>(), t in any::<u64>()) {
            read(&text);
            read(&format!(
                "{{\"type\":\"clock_sample\",\"session\":0,\"client_us\":{t},\"offset_us\":{},\"rtt_us\":{t}}}\n\
                 {{\"bench\":\"probe-frame\",\"mode\":\"udp\",\"id\":{id},\"sent_us\":{t},\"recv_us\":0}}\n\
                 {{\"bench\":\"probe-run\",\"frames_per_block\":{n},\"pairs\":{pairs}}}\n{text}",
                i64::MIN
            ));
        }
    }
}
