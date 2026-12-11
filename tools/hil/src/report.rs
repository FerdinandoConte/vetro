//! The Markdown summary posted to the milestone's tracking issue. It holds numbers and short
//! labels only: no paths, addresses, serial numbers or names.

use crate::analyze::{
    Analysis, Check, ENCODER_SWAP_US, GateRow, MOTION_START_US, Pct, QUIC_BUDGET_MS, QuicOverhead,
    SCRIPT_PHASE_US, SILENCE_US, Scripted, Transport, Verdict, budget_p50_ms,
};
use crate::parse::Guard;
use std::fmt::Write;

/// What the run was, as given on the command line.
pub struct Run<'a> {
    pub transport: Transport,
    pub date: &'a str,
    pub commit: &'a str,
    pub device: &'a str,
    pub pattern: &'a str,
}

/// Short free text from the command line, reduced to characters that cannot break the Markdown.
pub fn label(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._:-".contains(*c))
        .take(40)
        .collect();
    if s.trim().is_empty() { "?".into() } else { s }
}

fn f2(x: Option<f64>) -> String {
    x.map_or("–".into(), |x| format!("{x:.2}"))
}

fn usec(x: Option<f64>) -> String {
    x.map_or("–".into(), |x| format!("{x:.0}"))
}

const CLOCK_TARGET_US: f64 = 500.0;

pub fn render(
    run: &Run,
    guards: &[Guard],
    a: &Analysis,
    scripted: Option<&Scripted>,
    verdict: Verdict,
    rows: &[GateRow],
    quic: &QuicOverhead,
) -> String {
    let mut m = String::new();
    let transport = match run.transport {
        Transport::Usb => "USB",
        Transport::Wifi => "Wi-Fi",
    };
    let valid = verdict != Verdict::Noisy;
    let gated = valid && verdict != Verdict::OtherPattern;
    let _ = writeln!(
        m,
        "## HIL run {} · {transport} · `{}` · {}\n",
        label(run.date),
        label(run.commit),
        if valid { "VALID" } else { "NOISY" }
    );
    let _ = writeln!(
        m,
        "**Gate: {}**\n",
        match verdict {
            Verdict::Pass => "PASS",
            Verdict::Fail => "FAIL (p99 regression above 10 % or 1 ms, or a gated stage missing)",
            Verdict::Noisy =>
                "not gated (noisy run: ADR-0012 needs idle ≥ 10 min, AC power, CPU < 20 %)",
            Verdict::NoBaseline => "not gated (no measured baseline for this transport yet)",
            Verdict::OtherPattern =>
                "not gated (only gpu-bars runs are compared with the baseline)",
        }
    );
    for (i, g) in guards.iter().enumerate() {
        let _ = writeln!(
            m,
            "- Check {}: idle {:.1} min, {}, CPU {:.0} % → {}",
            i + 1,
            g.idle_minutes,
            if g.on_ac { "AC" } else { "battery" },
            g.cpu_load_pct,
            if g.policy.bench_ok { "ok" } else { "noisy" }
        );
    }
    let _ = writeln!(
        m,
        "- Device {} · pattern {} · {:.0} s · host frames {} · client records {} (matched {}) · skipped lines {}\n",
        label(run.device),
        label(run.pattern),
        a.seconds,
        a.host_frames,
        a.client_frames,
        a.matched,
        a.skipped_lines
    );

    let _ = writeln!(
        m,
        "| Stage (ms) | n | p50 | p95 | p99 | budget p50 (§4) | baseline p99 | gate |\n|---|---|---|---|---|---|---|---|"
    );
    for ((name, p), row) in a.stages.iter().zip(rows) {
        let budget = budget_p50_ms(run.transport, name);
        let over = matches!((p, budget), (Some(p), Some(b)) if p.p50 > b);
        let gate = match (row.base_p99, row.run_p99, gated) {
            (None, ..) => "–",
            (Some(_), None, true) => "MISSING",
            (Some(_), None, false) => "missing (not gated)",
            (.., true) if row.regressed => "REGRESSED",
            (.., false) if row.regressed => "worse (not gated)",
            _ => "ok",
        };
        let _ = writeln!(
            m,
            "| {name} | {} | {} | {} | {} | {}{} | {} | {gate} |",
            p.map_or(0, |p| p.n),
            f2(p.map(|p| p.p50)),
            f2(p.map(|p| p.p95)),
            f2(p.map(|p| p.p99)),
            f2(budget),
            if over { " (over)" } else { "" },
            f2(row.base_p99),
        );
    }
    let _ = writeln!(
        m,
        "\n`send`: fragment and queue into quinn. `transport`: all datagrams queued → frame complete on the tablet. `client_queue`: frame complete → decoder input (the client's tokio loop). `total`: capture → rendered, without the display itself (not glass-to-glass).\n"
    );

    let _ = writeln!(m, "### Clock sync (client minimum-RTT filter, 8 samples)\n");
    match &a.clock {
        None => {
            let _ = writeln!(
                m,
                "No clock samples: transport and total are not measured (client older than protocol minor 1?).\n"
            );
        }
        Some(c) => {
            let err = |f: fn(&Pct) -> f64| usec(c.live_error_us.as_ref().map(f));
            let _ = writeln!(
                m,
                "- {} samples, min RTT {} µs (the offline alignment is within {} µs)\n- drift {} ppm\n- live estimate error p50 {} / p99 {} / max {} µs (target < {CLOCK_TARGET_US:.0} µs on USB, §11){}\n",
                c.samples,
                c.min_rtt_us,
                c.min_rtt_us / 2,
                c.drift_ppm
                    .map_or("– (run too short)".into(), |d| format!("{d:.1}")),
                err(|p| p.p50),
                err(|p| p.p99),
                err(|p| p.max),
                match &c.live_error_us {
                    Some(p) if p.p99 >= CLOCK_TARGET_US => " **over target**",
                    _ => "",
                }
            );
        }
    }

    let _ = writeln!(m, "### Queueing and keyframes\n");
    let q = |p: &Option<Pct>| {
        format!(
            "p50 {} / p99 {}",
            f2(p.map(|p| p.p50)),
            f2(p.map(|p| p.p99))
        )
    };
    let k = &a.keyframes;
    let _ = writeln!(
        m,
        "- Queueing delay (transport − fastest frame, upper bound of the host send-queue delay): {} ms\n- After warm-up: keyframes {} ({:.1}/min), bitrate changes {:.1}/min, keyframe/other size {}\n- Transport of keyframes {} ms, of other frames {} ms\n",
        q(&a.queueing),
        k.count,
        k.per_minute,
        k.bitrate_changes_per_minute,
        k.size_ratio.map_or("–".into(), |r| format!("{r:.1}×")),
        q(&k.transport_key),
        q(&k.transport_other),
    );

    let _ = writeln!(m, "### Rate control\n");
    match &a.rate {
        None => {
            let _ = writeln!(m, "No frames.\n");
        }
        Some(r) => {
            let ratio = |x: f64, of: f64| {
                if of > 0.0 {
                    format!("{:.0} %", 100.0 * x / of)
                } else {
                    "–".into()
                }
            };
            let _ = writeln!(
                m,
                "- Cap {} kbit/s, settled (median of the second half) {:.0} kbit/s = {} of the cap, bitrate cuts {}\n- Highest received rate {} kbit/s (settled = {} of it), mean loss before FEC {} ‰, frames lost after FEC {}\n",
                r.cap_kbps,
                r.settled_kbps,
                ratio(r.settled_kbps, f64::from(r.cap_kbps)),
                r.cuts,
                r.received_max_kbps.map_or("–".into(), |x| x.to_string()),
                r.received_max_kbps
                    .map_or("–".into(), |x| ratio(r.settled_kbps, f64::from(x))),
                r.mean_loss_permille
                    .map_or("–".into(), |x| format!("{x:.1}")),
                r.frames_lost,
            );
        }
    }

    let sl = &a.silence;
    let _ = writeln!(
        m,
        "### Feedback silence (no LinkFeedback for over {} ms)\n\n- {} windows, {:.1} s in all (from {0} ms after a report to the next one); keyframes inside {}, bitrate cuts inside {} (frames up to {} ms after a window count: a replacement encoder's lag)\n",
        SILENCE_US / 1000,
        sl.windows,
        sl.seconds,
        sl.keyframes,
        sl.cuts,
        ENCODER_SWAP_US / 1000,
    );

    if let Some(s) = scripted {
        let secs = SCRIPT_PHASE_US / 1_000_000;
        let _ = writeln!(
            m,
            "### Scripted pattern (moving {secs} s, still {secs} s, after warm-up)\n\n| Stage (ms) | moving n | moving p50 | moving p99 | still n | still p50 | still p99 |\n|---|---|---|---|---|---|---|"
        );
        for ((name, mv), (_, st)) in s.moving.stages.iter().zip(&s.still.stages) {
            let _ = writeln!(
                m,
                "| {name} | {} | {} | {} | {} | {} | {} |",
                mv.map_or(0, |p| p.n),
                f2(mv.map(|p| p.p50)),
                f2(mv.map(|p| p.p99)),
                st.map_or(0, |p| p.n),
                f2(st.map(|p| p.p50)),
                f2(st.map(|p| p.p99)),
            );
        }
        let _ = writeln!(m);
        for (name, p) in [("Moving", &s.moving), ("Still", &s.still)] {
            let _ = writeln!(
                m,
                "- {name}: {:.0} s, keyframes {:.1}/min, bitrate changes {:.1}/min",
                p.seconds,
                p.per_minute(p.keyframes),
                p.per_minute(p.bitrate_changes),
            );
        }
        let _ = writeln!(
            m,
            "- Still→moving transitions {}, bitrate cuts within {} s after one {} (false overuse at motion start; frames up to {} ms later count, a replacement encoder's lag)\n\nA still phase sends no frames (as a still desktop), so its stages hold forced keyframes only and its bitrate changes are zero by construction: a decision taken while still shows on the next moving frame.\n",
            s.motion_starts,
            MOTION_START_US / 1_000_000,
            s.motion_start_cuts,
            ENCODER_SWAP_US / 1000,
        );
    }

    let _ = writeln!(
        m,
        "### ADR-0006 exit check (QUIC vs raw UDP, loopback on each device)\n"
    );
    for (os, d) in &quic.per_os {
        let _ = writeln!(m, "- {}: QUIC p99 − UDP p99 = {d:.2} ms", label(os));
    }
    let _ = writeln!(
        m,
        "- **{}** (sum {} ms, limit {QUIC_BUDGET_MS:.0} ms; conservative, each loopback pays send and receive on one device)",
        match quic.check {
            Check::Pass => "PASS",
            Check::Fail =>
                "OVER LIMIT: run a cross-device probe (PC send, tablet receive) before the ADR-0006 exit plan",
            Check::Incomplete => "INCOMPLETE: PC or tablet bench missing",
        },
        f2(quic.total_ms)
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::{Keyframes, Phase, Silence, quic_overhead};
    use crate::parse::Policy;

    fn analysis() -> Analysis {
        let p = Pct {
            n: 10,
            p50: 1.0,
            p95: 2.0,
            p99: 3.0,
            max: 4.0,
        };
        Analysis {
            stages: vec![
                ("capture", Some(Pct { p50: 2.0, ..p })),
                ("transport", None),
            ],
            host_frames: 10,
            client_frames: 9,
            matched: 9,
            skipped_lines: 1,
            seconds: 60.0,
            clock: None,
            queueing: Some(p),
            keyframes: Keyframes {
                count: 2,
                per_minute: 2.0,
                bitrate_changes_per_minute: 8.5,
                size_ratio: Some(6.0),
                transport_key: Some(p),
                transport_other: None,
            },
            rate: None,
            silence: Silence {
                windows: 2,
                seconds: 1.19,
                keyframes: 1,
                cuts: 3,
            },
        }
    }

    fn guard(bench_ok: bool) -> Guard {
        Guard {
            idle_minutes: 12.0,
            on_ac: true,
            cpu_load_pct: 4.0,
            policy: Policy { bench_ok },
        }
    }

    fn rows() -> Vec<GateRow> {
        vec![
            GateRow {
                stage: "capture",
                base_p99: Some(1.0),
                run_p99: Some(3.0),
                regressed: true,
            },
            GateRow {
                stage: "transport",
                base_p99: None,
                run_p99: None,
                regressed: false,
            },
        ]
    }

    fn run<'a>() -> Run<'a> {
        Run {
            transport: Transport::Usb,
            date: "2026-12-01",
            commit: "abc1234",
            device: "SM-X906B",
            pattern: "gpu-bars",
        }
    }

    #[test]
    fn a_failing_valid_run_shows_the_regression_and_budget() {
        let md = render(
            &run(),
            &[guard(true)],
            &analysis(),
            None,
            Verdict::Fail,
            &rows(),
            &quic_overhead(&[]),
        );
        assert!(
            md.starts_with("## HIL run 2026-12-01 · USB · `abc1234` · VALID\n"),
            "{md}"
        );
        assert!(md.contains("**Gate: FAIL"));
        assert!(
            md.contains("| capture | 10 | 2.00 | 2.00 | 3.00 | 1.50 (over) | 1.00 | REGRESSED |"),
            "{md}"
        );
        assert!(
            md.contains("| transport | 0 | – | – | – | 1.50 | – | – |"),
            "{md}"
        );
        assert!(md.contains("No clock samples"));
        assert!(md.contains("8.5/min"));
        assert!(md.contains("INCOMPLETE"));
    }

    #[test]
    fn a_noisy_run_says_so_and_is_not_gated() {
        let md = render(
            &run(),
            &[guard(true), guard(false)],
            &analysis(),
            None,
            Verdict::Noisy,
            &rows(),
            &quic_overhead(&[]),
        );
        assert!(md.contains("· NOISY\n"));
        assert!(md.contains("**Gate: not gated (noisy run"));
        assert!(md.contains("Check 2: idle 12.0 min, AC, CPU 4 % → noisy"));
        assert!(md.contains("| 1.00 | worse (not gated) |"), "{md}");
        assert!(!md.contains("REGRESSED"));
    }

    #[test]
    fn silence_is_always_reported_and_phases_only_for_the_scripted_pattern() {
        let a = analysis();
        let phase = |seconds, keyframes| Phase {
            seconds,
            stages: a.stages.clone(),
            keyframes,
            bitrate_changes: 6,
        };
        let s = Scripted {
            moving: phase(30.0, 3),
            still: phase(20.0, 0),
            motion_starts: 2,
            motion_start_cuts: 1,
        };
        let q = quic_overhead(&[]);
        let md = render(
            &run(),
            &[],
            &a,
            Some(&s),
            Verdict::OtherPattern,
            &rows(),
            &q,
        );
        assert!(md.contains("**Gate: not gated (only gpu-bars"), "{md}");
        assert!(
            md.contains("· VALID\n")
                && md.contains("worse (not gated)")
                && !md.contains("REGRESSED")
        );
        assert!(
            md.contains("- 2 windows, 1.2 s in all (from 500 ms after a report to the next one); keyframes inside 1, bitrate cuts inside 3 (frames up to 500 ms"),
            "{md}"
        );
        assert!(
            md.contains("| capture | 10 | 2.00 | 3.00 | 10 | 2.00 | 3.00 |"),
            "{md}"
        );
        assert!(
            md.contains("- Moving: 30 s, keyframes 6.0/min, bitrate changes 12.0/min\n- Still: 20 s, keyframes 0.0/min, bitrate changes 18.0/min\n"),
            "{md}"
        );
        assert!(md.contains("transitions 2, bitrate cuts within 1 s after one 1 "));
        let plain = render(&run(), &[], &a, None, Verdict::Noisy, &rows(), &q);
        assert!(plain.contains("### Feedback silence") && !plain.contains("Scripted"));
    }

    #[test]
    fn labels_cannot_inject_markdown() {
        assert_eq!(label("SM-X906B"), "SM-X906B");
        assert_eq!(label("a|b`c<d>[e](f)\n"), "abcdef");
        assert_eq!(label("|||"), "?");
        assert_eq!(label(&"x".repeat(100)).len(), 40);
    }
}
