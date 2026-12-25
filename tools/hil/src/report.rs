//! The Markdown summary posted to the milestone's tracking issue. It holds numbers and short
//! labels only: no paths, addresses, serial numbers or names.

use crate::analyze::{
    Analysis, BASELINE_RUNS, Check, ENCODER_SWAP_US, EPISODE_FRAMES, EPISODE_GAP_US, Gate,
    MOTION_START_US, Pct, QUIC_BUDGET_MS, QuicOverhead, SCRIPT_PHASE_US, SILENCE_US, SLOW_MS,
    Scripted, TRAIL_US, Transport, TransportBaseline, Verdict, budget_p50_ms, expected_repeats,
    threshold,
};
use crate::parse::{Guard, Motion, Setup};
use crate::probe::{self, Probe};
use std::collections::BTreeMap;
use std::fmt::Write;

/// What the run was, as given on the command line.
pub struct Run<'a> {
    pub transport: Transport,
    pub date: &'a str,
    pub commit: &'a str,
    pub device: &'a str,
    pub pattern: &'a str,
    pub setup: &'a Setup,
    pub motion: Option<&'a Motion>,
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

/// A setup value (a build number, a fingerprint, a GPU name), reduced the same way.
fn value(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._:-/()+,;".contains(*c))
        .take(100)
        .collect();
    if s.trim().is_empty() { "?".into() } else { s }
}

fn entries(m: &BTreeMap<String, String>) -> String {
    if m.is_empty() {
        return "–".into();
    }
    m.iter()
        .map(|(k, v)| format!("{} {}", label(k), value(v)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn names(v: &[String]) -> String {
    v.iter().map(|s| label(s)).collect::<Vec<_>>().join(", ")
}

fn transport_name(t: Transport) -> &'static str {
    match t {
        Transport::Usb => "USB",
        Transport::Wifi => "Wi-Fi",
    }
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
    g: &Gate,
    quic: &QuicOverhead,
) -> String {
    let mut m = String::new();
    let transport = transport_name(run.transport);
    let verdict = g.verdict;
    let valid = verdict != Verdict::Noisy;
    let apart = g.not_comparable.as_deref().filter(|w| w.is_empty());
    let gated = apart.is_none()
        && matches!(
            verdict,
            Verdict::Pass
                | Verdict::Fail
                | Verdict::Unconfirmed
                | Verdict::Flaky
                | Verdict::NoBaseline
        );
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
            Verdict::Pass => "PASS (SLO cap and every stage within its threshold T)".into(),
            Verdict::Fail => format!(
                "FAIL, confirmed by the rerun: {} (blocks the PR)",
                names(&g.failed)
            ),
            Verdict::Unconfirmed => format!(
                "FIRST FAILURE, rerun needed: {} (run-hil.ps1 -Confirm, same commit)",
                names(&g.failed)
            ),
            Verdict::Flaky => format!(
                "FLAKY: the rerun did not fail the same way ({}); reported, does not block",
                if g.failed.is_empty() {
                    "it passes".into()
                } else {
                    format!("now: {}", names(&g.failed))
                }
            ),
            Verdict::Noisy =>
                "not gated (noisy run: ADR-0012 needs idle ≥ 10 min, AC power, CPU < 20 %)".into(),
            Verdict::NoBaseline =>
                "SLO cap passed; stages not gated (no five-run baseline for this transport yet)"
                    .into(),
            Verdict::OtherPattern =>
                "not gated (only gpu-bars runs are compared with the baseline)".into(),
            Verdict::UngatedTransport => "not gated (USB runs gate after M1-14, ADR-0018)".into(),
            Verdict::Incomplete => {
                let why = g.incomplete.iter().map(String::as_str).chain(apart);
                format!(
                    "INCOMPLETE, rerun needed: {}",
                    why.collect::<Vec<_>>().join("; ")
                )
            }
            Verdict::StaleBaseline => format!(
                "STALE BASELINE, not gated: {} changed since the baseline; refresh it",
                names(&g.stale)
            ),
        }
    );
    if let (Some(why), Verdict::Fail | Verdict::Unconfirmed) = (apart, verdict) {
        let _ = writeln!(m, "Only the SLO cap was judged. The stages are {why}\n");
    }
    for (i, g) in guards.iter().enumerate() {
        let _ = writeln!(
            m,
            "- Check {}: idle {:.1} min, {}, CPU {:.0} %, free RAM {:.1} GB → {}",
            i + 1,
            g.idle_minutes,
            if g.on_ac { "AC" } else { "battery" },
            g.cpu_load_pct,
            g.free_ram_gb,
            if g.policy.bench_ok { "ok" } else { "noisy" }
        );
    }
    let _ = writeln!(
        m,
        "- Device {} · pattern {} · {:.0} s · host frames {} · client records {} (matched {}) · skipped lines {}",
        label(run.device),
        label(run.pattern),
        a.seconds,
        a.host_frames,
        a.client_frames,
        a.matched,
        a.skipped_lines
    );
    let pct = |n: usize, of: usize| {
        if of > 0 {
            format!("{:.1} %", 100.0 * n as f64 / of as f64)
        } else {
            "–".into()
        }
    };
    let drops = |x: Option<u64>| x.map_or("no counter".into(), |n| n.to_string());
    let _ = writeln!(
        m,
        "- Completeness (after warm-up, ADR-0018 needs 98 %): host {} fps{}, client records {} of host frames · telemetry drops: engine {}, app {}",
        a.fps.map_or("–".into(), |f| format!("{f:.1}")),
        g.fps_base
            .map_or(String::new(), |b| format!(" (baseline {b:.1})")),
        pct(a.measured_matched, a.measured_host),
        drops(a.drops.host),
        drops(a.drops.client),
    );
    let _ = writeln!(
        m,
        "- Setup keys: {} · information: {}{}",
        entries(&run.setup.keys),
        entries(&run.setup.info),
        if g.info_changed.is_empty() {
            String::new()
        } else {
            format!(" · changed since baseline: {}", names(&g.info_changed))
        }
    );
    let cap = |i: usize| {
        let c = &g.caps[i];
        format!(
            "{} {} ms (cap {:.0}){}",
            &c.name[4..],
            f2(c.value),
            c.cap_ms,
            if c.over { " **OVER**" } else { "" }
        )
    };
    let _ = writeln!(
        m,
        "- SLO cap on total (check A, ADR-0012 SLOs; total is a lower bound of glass-to-glass): {} · {}",
        cap(0),
        cap(1)
    );
    let total = a.stages.iter().find(|(n, _)| *n == "total");
    let total = total.and_then(|(_, p)| *p);
    let _ = writeln!(
        m,
        "- P-frame size (after warm-up): mean {:.1} KB, normal {:.1} KB, shrunken {:.1} % (under a fifth of what is normal at that bitrate, #218){}{}\n",
        a.sizes.mean_bytes / 1000.0,
        a.sizes.normal_bytes / 1000.0,
        100.0 * a.sizes.shrunken,
        // Nothing in the telemetry tells a shrunken frame from one with little to send.
        if run.pattern == "desktop" {
            "; a desktop also sends small frames when little changes"
        } else {
            ""
        },
        if a.sizes.shrunken > 1.0 {
            format!(
                "\n- Total over the full-size frames only: p50 {} / p99 {} ms, over all frames p50 {} / p99 {} ms",
                f2(a.total_full.map(|p| p.p50)),
                f2(a.total_full.map(|p| p.p99)),
                f2(total.map(|p| p.p50)),
                f2(total.map(|p| p.p99)),
            )
        } else {
            String::new()
        }
    );

    let _ = writeln!(
        m,
        "| Stage (ms) | n | p50 | p95 | p99 | budget p50 (§4) | baseline p99 | S | T | gate |\n|---|---|---|---|---|---|---|---|---|---|"
    );
    for ((name, p), row) in a.stages.iter().zip(&g.rows) {
        let budget = budget_p50_ms(run.transport, name);
        let over = matches!((p, budget), (Some(p), Some(b)) if p.p50 > b);
        let gate = match (row.base, row.run_p99, gated) {
            (None, ..) => "–",
            (Some(_), None, true) => "MISSING",
            (Some(_), None, false) => "missing (not gated)",
            (.., true) if row.regressed => "REGRESSED",
            (.., false) if row.regressed => "worse (not gated)",
            _ => "ok",
        };
        let _ = writeln!(
            m,
            "| {name} | {} | {} | {} | {} | {}{} | {} | {} | {} | {gate} |",
            p.map_or(0, |p| p.n),
            f2(p.map(|p| p.p50)),
            f2(p.map(|p| p.p95)),
            f2(p.map(|p| p.p99)),
            f2(budget),
            if over { " (over)" } else { "" },
            f2(row.base.map(|b| b.p99)),
            f2(row.base.map(|b| b.p99_spread)),
            f2(row.threshold),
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
                "- {} samples, min RTT {} µs, largest per session {} µs (each session's offline alignment is within its min RTT + 25 µs, worst case)\n- drift {} ppm\n- live estimate error p50 {} / p99 {} / max {} µs (target < {CLOCK_TARGET_US:.0} µs on USB, §11){}\n",
                c.samples,
                c.min_rtt_us,
                c.max_min_rtt_us,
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

    let transport = a.stages.iter().find(|(n, _)| *n == "transport");
    let transport = transport.and_then(|(_, p)| *p);
    let left_out = transport.map_or("–".into(), |p| {
        let kept = a.transport_outside.map_or(0, |o| o.n);
        format!("{:.1} %", 100.0 * (p.n - kept) as f64 / p.n as f64)
    });
    let _ = writeln!(
        m,
        "### Transport episodes\n\nAt least {EPISODE_FRAMES} frames over {SLOW_MS} ms, each sent at most {} ms after the previous one (#154).\n\n- Transport p99: all frames {} ms, without episodes {} ms ({left_out} of the frames left out)\n- Episodes: {}{}\n",
        EPISODE_GAP_US / 1000,
        f2(transport.map(|p| p.p99)),
        f2(a.transport_outside.map(|p| p.p99)),
        a.episodes.len(),
        a.episodes
            .iter()
            .map(|e| format!(
                "\n  - session {}, at {:.1} s: {:.1} s, {} slow frames, peak {:.0} ms",
                e.session, e.start_s, e.seconds, e.slow_frames, e.peak_ms
            ))
            .collect::<String>(),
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
            let mbit = |kbps: f64| format!("{:.1}", kbps / 1000.0);
            let _ = writeln!(
                m,
                "- Reports that were not app-limited (over half of the bitrate was sent, so rate control could act on them): {} of {} ({})\n- Video sent {} Mbit/s against a bitrate of {} Mbit/s ({}), means over time\n- Bitrate over time: mean {} of the cap, lowest {} Mbit/s, under half of the cap for {:.1} of {:.1} s ({})\n- Cuts:{}\n",
                r.busy_reports,
                r.reports,
                ratio(r.busy_reports as f64, r.reports as f64),
                mbit(r.sent_kbps),
                mbit(r.mean_kbps),
                ratio(r.sent_kbps, r.mean_kbps),
                ratio(r.mean_kbps, f64::from(r.cap_kbps)),
                mbit(f64::from(r.lowest_kbps)),
                r.under_half_s,
                r.seconds,
                ratio(r.under_half_s, r.seconds),
                if r.cut_list.is_empty() {
                    " none".into()
                } else {
                    r.cut_list
                        .iter()
                        .map(|c| {
                            format!(
                                "\n  - session {}, at {:.1} s: {} to {} Mbit/s",
                                c.session,
                                c.at_s,
                                mbit(f64::from(c.from_kbps)),
                                mbit(f64::from(c.to_kbps))
                            )
                        })
                        .collect::<String>()
                },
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
            "### {} (moving {secs} s, still {secs} s, after warm-up)\n\n| Stage (ms) | moving n | moving p50 | moving p99 | still n | still p50 | still p99 |\n|---|---|---|---|---|---|---|",
            match run.motion {
                Some(_) => "Automatic motion on the real desktop",
                None => "Scripted pattern",
            }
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
                "- {name}: {:.0} s, {} frames ({:.1} fps), keyframes {:.1}/min, bitrate changes {:.1}/min",
                p.seconds,
                p.frames,
                p.per_minute(p.frames) / 60.0,
                p.per_minute(p.keyframes),
                p.per_minute(p.bitrate_changes),
            );
        }
        let _ = writeln!(
            m,
            "- Still→moving transitions {}, bitrate cuts within {} s after one {} (false overuse at motion start; frames up to {} ms later count, a replacement encoder's lag)\n\n{}\n",
            s.motion_starts,
            MOTION_START_US / 1_000_000,
            s.motion_start_cuts,
            ENCODER_SWAP_US / 1000,
            match run.motion {
                Some(m) => format!(
                    "The motion was automatic: the harness moved a window of its own on the virtual monitor ({} Hz), nobody dragged one. Moving it took {:.2} % of one logical processor, without the work of the Windows desktop compositor. The window stands still in a still phase.\n\n**Expected while still: {} frames**, one per still phase, because the engine repeats the last picture once, {} ms after it, in case the last datagram was lost. They are counted above, not subtracted. More than that is a forced keyframe or something else that changed on that monitor (the taskbar clock, for example), each with a repeat of its own.",
                    m.refresh_hz,
                    m.cpu_percent,
                    expected_repeats(m),
                    TRAIL_US / 1000,
                ),
                None => "A still phase sends no frames (as a still desktop), so its stages hold forced keyframes only and its bitrate changes are zero by construction: a decision taken while still shows on the next moving frame.".into(),
            },
        );
    }

    let _ = writeln!(
        m,
        "### ADR-0006 exit check (QUIC vs raw UDP)\n\nLoopback on each device:\n"
    );
    for (os, d) in &quic.per_os {
        let _ = writeln!(m, "- {}: QUIC p99 − UDP p99 = {d:.2} ms", label(os));
    }
    let decided = quic
        .probe
        .as_ref()
        .is_some_and(|p| matches!(p.check, probe::Check::Pass | probe::Check::Over));
    let _ = writeln!(
        m,
        "- **{}** (sum {} ms, limit {QUIC_BUDGET_MS:.0} ms; conservative, each loopback pays send and receive on one device)",
        match quic.check {
            _ if decided => "For information: the cross-device probe below decides",
            Check::Pass => "PASS",
            Check::Fail =>
                "OVER LIMIT: run a cross-device probe (PC send, tablet receive: run-hil.ps1 -TransportProbe 120) before the ADR-0006 exit plan",
            Check::Incomplete => "INCOMPLETE: PC or tablet bench missing",
        },
        f2(quic.total_ms)
    );
    if let Some(p) = &quic.probe {
        cross_device(&mut m, p);
    }
    m
}

fn cross_device(m: &mut String, p: &Probe) {
    let _ = writeln!(
        m,
        "\nCross-device probe (the PC sends, the tablet receives, blocks A B B A), ms from frame sent to frame complete:\n\n| | p50 | p95 | p99 | Frames | Lost |\n|---|---|---|---|---|---|"
    );
    for (name, s) in [("QUIC", &p.quic), ("raw UDP", &p.udp)] {
        let _ = writeln!(
            m,
            "| {name} | {} | {} | {} | {} | {:.2} % |",
            f2(s.time.map(|t| t.p50)),
            f2(s.time.map(|t| t.p95)),
            f2(s.time.map(|t| t.p99)),
            s.sent,
            s.loss() * 100.0
        );
    }
    let all = |of: fn(Pct) -> f64| f2(p.quic.time.zip(p.udp.time).map(|(q, u)| of(q) - of(u)));
    let _ = writeln!(
        m,
        "| QUIC − UDP, all frames together | {} | {} | {} | | |",
        all(|t| t.p50),
        all(|t| t.p95),
        all(|t| t.p99)
    );
    let pairs = p.difference.map(|d| {
        d.map_or("–".into(), |d| {
            format!("{:.2} [{:.2}, {:.2}]", d.median, d.low, d.high)
        })
    });
    let _ = writeln!(
        m,
        "| QUIC − UDP, median block pair [95 % interval] | {} | | |\n\n- {} of {} block pairs compared; the p99 difference is over {QUIC_BUDGET_MS:.0} ms against QUIC in {} and against raw UDP in {}\n- **{}** (median pair at p99, limit {QUIC_BUDGET_MS:.0} ms)",
        pairs.join(" | "),
        p.compared,
        p.pairs,
        p.pairs_over,
        p.pairs_under,
        match p.check {
            probe::Check::Pass => "PASS: QUIC stays",
            probe::Check::Over => "OVER LIMIT: QUIC costs more than ADR-0006 allows on this link",
            probe::Check::Unclear =>
                "NOT DECIDED: the limit is inside the interval; repeat with a longer probe",
            probe::Check::Stalls =>
                "NOT DECIDED: the median pair is within the limit, but the pairs over it are against QUIC more often than chance explains (sign test, 5 %): QUIC may stall on its own",
            probe::Check::Short =>
                "NOT DECIDED: within the limit so far, but fewer than 20 pairs cannot show stalls of QUIC alone; repeat with -TransportProbe 120",
            probe::Check::Incomplete =>
                "INCOMPLETE: the probe failed, could not send everything, had a pair without frames, or was too short (six pairs at least)",
        }
    );
}

/// The summary of a new baseline: per stage the medians, n and spread S, against the previous
/// baseline. A stage whose p99 rose by more than the previous T needs the owner's approval in
/// the PR (ADR-0018 Refresh), so the baseline cannot ratchet up unseen.
pub fn baseline_summary(
    t: Transport,
    b: &TransportBaseline,
    old: Option<&TransportBaseline>,
) -> String {
    let mut m = String::new();
    let _ = writeln!(
        m,
        "## HIL baseline · {} · `{}` · {BASELINE_RUNS} runs\n\n- Host frame rate {:.1} fps (median) · R_base {} µs (largest per-session min RTT)\n- Setup keys: {} · information (first run): {}\n",
        transport_name(t),
        label(&b.commit),
        b.fps,
        b.r_base_us,
        b.runs
            .first()
            .map_or("–".into(), |r| entries(&r.setup.keys)),
        b.runs
            .first()
            .map_or("–".into(), |r| entries(&r.setup.info)),
    );
    let _ = writeln!(
        m,
        "| Stage (ms) | n | p50 | p95 | p99 | S | previous p99 | previous T | change |\n|---|---|---|---|---|---|---|---|---|"
    );
    let mut raised = Vec::new();
    for name in crate::analyze::STAGES {
        let new = b.stage(name);
        let prev = old.and_then(|o| o.stage(name));
        let prev_t = prev
            .zip(old)
            .map(|(p, o)| threshold(name, &p, o.r_base_us, b.r_base_us));
        let change = match (new, prev, prev_t) {
            (Some(n), Some(p), Some(t)) if crate::analyze::regressed(p.p99, n.p99, t) => {
                raised.push(name);
                "**RAISED by more than T**"
            }
            (Some(_), Some(_), _) => "within T",
            (None, Some(_), _) => "**now null**",
            (Some(_), None, _) => "new",
            (None, None, _) => "–",
        };
        let _ = writeln!(
            m,
            "| {name} | {} | {} | {} | {} | {} | {} | {} | {change} |",
            new.map_or(0, |s| s.n),
            f2(new.map(|s| s.p50)),
            f2(new.map(|s| s.p95)),
            f2(new.map(|s| s.p99)),
            f2(new.map(|s| s.p99_spread)),
            f2(prev.map(|s| s.p99)),
            f2(prev_t),
        );
    }
    let _ = writeln!(m);
    for r in &b.runs {
        let _ = writeln!(
            m,
            "- Run {}: {:.0} s, {:.1} fps, largest min RTT {} µs, idle {} min, CPU {} %",
            label(&r.date),
            r.seconds,
            r.fps,
            r.max_min_rtt_us,
            r.guards
                .iter()
                .map(|g| format!("{:.0}", g.idle_minutes))
                .collect::<Vec<_>>()
                .join("/"),
            r.guards
                .iter()
                .map(|g| format!("{:.0}", g.cpu_load_pct))
                .collect::<Vec<_>>()
                .join("/"),
        );
    }
    if b.stages.values().any(Option::is_none) {
        let _ = writeln!(
            m,
            "\n`null` stages were missing in at least one run and are never gated: the baseline PR says why."
        );
    }
    if !raised.is_empty() {
        let _ = writeln!(
            m,
            "\n**Owner approval needed in the PR:** {} rose by more than the previous threshold (ADR-0018, a deliberate slowdown).",
            raised.join(", ")
        );
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyze::tests::base;
    use crate::analyze::{
        BaseRun, BaseStage, CapRow, Cut, Drops, Episode, FrameSizes, GateRow, Keyframes, Phase,
        Rate, Silence, quic_overhead,
    };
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
            measured_host: 10,
            measured_matched: 9,
            fps: Some(119.84),
            drops: Drops {
                host: Some(0),
                client: None,
            },
            skipped_lines: 1,
            seconds: 60.0,
            clock: None,
            queueing: Some(p),
            episodes: vec![Episode {
                session: 1,
                start_s: 37.8,
                seconds: 2.3,
                slow_frames: 127,
                peak_ms: 53.2,
            }],
            transport_outside: Some(p),
            sizes: FrameSizes {
                mean_bytes: 9_354.0,
                normal_bytes: 14_969.0,
                shrunken: 0.0,
            },
            total_full: Some(p),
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
            free_ram_gb: 5.5,
            policy: Policy { bench_ok },
        }
    }

    fn gate(verdict: Verdict) -> Gate {
        Gate {
            verdict,
            rows: vec![
                GateRow {
                    stage: "capture",
                    base: Some(base(1.0, 0.2)),
                    run_p99: Some(3.0),
                    threshold: Some(0.4),
                    regressed: true,
                },
                GateRow {
                    stage: "transport",
                    base: None,
                    run_p99: None,
                    threshold: None,
                    regressed: false,
                },
            ],
            caps: vec![
                CapRow {
                    name: "cap:p50",
                    cap_ms: 20.0,
                    value: Some(12.5),
                    over: false,
                },
                CapRow {
                    name: "cap:p99",
                    cap_ms: 40.0,
                    value: Some(41.0),
                    over: true,
                },
            ],
            incomplete: vec!["no telemetry drop counter".into()],
            not_comparable: None,
            stale: vec!["android_version".into()],
            info_changed: vec!["gpu_driver".into()],
            failed: vec!["cap:p99".into(), "capture".into()],
            fps_base: Some(120.0),
        }
    }

    fn setup() -> Setup {
        Setup {
            keys: BTreeMap::from([("windows_build".into(), "10.0.26300".into())]),
            info: BTreeMap::from([(
                "gpu_driver".into(),
                "Intel(R) Iris(R) Xe Graphics 31.0.101.5592|x".into(),
            )]),
        }
    }

    fn run(setup: &Setup) -> Run<'_> {
        Run {
            transport: Transport::Usb,
            date: "2026-12-01",
            commit: "abc1234",
            device: "SM-X906B",
            pattern: "gpu-bars",
            setup,
            motion: None,
        }
    }

    #[test]
    fn a_stage_missing_from_the_run_is_flagged_and_microseconds_are_whole() {
        let mut g = gate(Verdict::Unconfirmed);
        g.rows[1].base = Some(base(1.0, 0.2));
        g.rows[1].regressed = true;
        let s = setup();
        let md = |g: &Gate| render(&run(&s), &[], &analysis(), None, g, &quic_overhead(&[]));
        assert!(md(&g).contains("| MISSING |"));
        g.verdict = Verdict::Noisy;
        assert!(md(&g).contains("| missing (not gated) |"));
        assert_eq!((usec(Some(12.4)), usec(None)), ("12".into(), "–".into()));
    }

    fn md(verdict: Verdict, guards: &[Guard]) -> String {
        let s = setup();
        render(
            &run(&s),
            guards,
            &analysis(),
            None,
            &gate(verdict),
            &quic_overhead(&[]),
        )
    }

    #[test]
    fn a_failing_valid_run_shows_the_regression_threshold_and_cap() {
        let md = md(Verdict::Fail, &[guard(true)]);
        assert!(
            md.starts_with("## HIL run 2026-12-01 · USB · `abc1234` · VALID\n"),
            "{md}"
        );
        assert!(
            md.contains("**Gate: FAIL, confirmed by the rerun: cap:p99, capture"),
            "{md}"
        );
        assert!(
            md.contains(
                "| capture | 10 | 2.00 | 2.00 | 3.00 | 1.50 (over) | 1.00 | 0.20 | 0.40 | REGRESSED |"
            ),
            "{md}"
        );
        assert!(
            md.contains("| transport | 0 | – | – | – | 1.50 | – | – | – | – |"),
            "{md}"
        );
        assert!(
            md.contains("p50 12.50 ms (cap 20) · p99 41.00 ms (cap 40) **OVER**"),
            "{md}"
        );
        assert!(md.contains("host 119.8 fps (baseline 120.0), client records 90.0 % of host frames · telemetry drops: engine 0, app no counter"), "{md}");
        assert!(md.contains("CPU 4 %, free RAM 5.5 GB → ok"), "{md}");
        assert!(
            md.contains("- Transport p99: all frames – ms, without episodes 3.00 ms (– of the frames left out)\n- Episodes: 1\n  - session 1, at 37.8 s: 2.3 s, 127 slow frames, peak 53 ms"),
            "{md}"
        );
        assert!(
            md.contains("Setup keys: windows_build 10.0.26300 · information: gpu_driver Intel(R) Iris(R) Xe Graphics 31.0.101.5592x · changed since baseline: gpu_driver"),
            "{md}"
        );
        assert!(md.contains("No clock samples"));
        assert!(md.contains("8.5/min"));
        assert!(md.contains("INCOMPLETE: PC or tablet bench missing"));
    }

    #[test]
    fn shrunken_frames_come_with_the_total_of_the_full_size_ones() {
        let s = setup();
        let md = |pattern, shrunken| {
            let mut a = analysis();
            a.stages.push(("total", a.transport_outside));
            a.sizes.shrunken = shrunken;
            a.total_full = a.total_full.map(|p| Pct { p99: 3.5, ..p });
            let r = Run { pattern, ..run(&s) };
            let g = gate(Verdict::Noisy);
            render(&r, &[], &a, None, &g, &quic_overhead(&[]))
        };
        let none = md("gpu-bars", 0.0);
        assert!(
            none.contains(
                "- P-frame size (after warm-up): mean 9.4 KB, normal 15.0 KB, shrunken 0.0 % ("
            ) && !none.contains("full-size frames only"),
            "{none}"
        );
        let some = md("gpu-bars", 0.384);
        assert!(
            some.contains("shrunken 38.4 % (")
                && some.contains("#218)\n- Total over the full-size frames only: p50 1.00 / p99 3.50 ms, over all frames p50 1.00 / p99 3.00 ms\n\n| Stage"),
            "{some}"
        );
        assert!(!some.contains("a desktop also") && md("desktop", 0.1).contains("a desktop also"));
    }

    #[test]
    fn a_run_that_is_not_comparable_says_what_was_judged() {
        let s = setup();
        let md = |verdict| {
            let mut g = gate(verdict);
            g.incomplete.clear();
            g.not_comparable = Some("not comparable: the mean".into());
            g.failed = vec!["cap:p99".into()];
            render(&run(&s), &[], &analysis(), None, &g, &quic_overhead(&[]))
        };
        let short = md(Verdict::Incomplete);
        assert!(
            short.contains("**Gate: INCOMPLETE, rerun needed: not comparable: the mean**")
                && !short.contains("Only the SLO cap"),
            "{short}"
        );
        for v in [Verdict::Unconfirmed, Verdict::Fail] {
            let md = md(v);
            assert!(
                md.contains(
                    "\nOnly the SLO cap was judged. The stages are not comparable: the mean\n"
                ) && md.contains("worse (not gated)")
                    && !md.contains("REGRESSED"),
                "{md}"
            );
        }
    }

    #[test]
    fn the_p99_without_episodes_comes_with_the_share_left_out() {
        let s = setup();
        let line = |outside: Option<usize>| {
            let mut a = analysis();
            let p = |n, p99| Pct {
                n,
                p50: 5.0,
                p95: 8.0,
                p99,
                max: 60.0,
            };
            a.stages[1].1 = Some(p(1000, 31.74));
            a.transport_outside = outside.map(|n| p(n, 9.65));
            let g = gate(Verdict::Noisy);
            let md = render(&run(&s), &[], &a, None, &g, &quic_overhead(&[]));
            let l = md.lines().find(|l| l.starts_with("- Transport p99"));
            l.unwrap().to_owned()
        };
        assert_eq!(
            line(Some(982)),
            "- Transport p99: all frames 31.74 ms, without episodes 9.65 ms (1.8 % of the frames left out)"
        );
        assert_eq!(
            line(None),
            "- Transport p99: all frames 31.74 ms, without episodes – ms (100.0 % of the frames left out)"
        );
    }

    #[test]
    fn rate_control_lists_the_cuts_and_the_reports_it_could_act_on() {
        let s = setup();
        let mut a = analysis();
        let mut md = |rate: Rate| {
            a.rate = Some(rate);
            render(
                &run(&s),
                &[],
                &a,
                None,
                &gate(Verdict::Noisy),
                &quic_overhead(&[]),
            )
        };
        let cut = |at_s, from_kbps, to_kbps| Cut {
            session: 1,
            at_s,
            from_kbps,
            to_kbps,
        };
        let r = Rate {
            cap_kbps: 50_000,
            settled_kbps: 25_000.0,
            cuts: 2,
            received_max_kbps: None,
            mean_loss_permille: None,
            frames_lost: 0,
            cut_list: vec![cut(4.02, 50_000, 25_000), cut(5.5, 25_000, 21_300)],
            mean_kbps: 40_000.0,
            lowest_kbps: 21_300,
            under_half_s: 30.0,
            seconds: 120.0,
            sent_kbps: 38_000.0,
            reports: 1200,
            busy_reports: 900,
        };
        let text = md(r.clone());
        for want in [
            "could act on them): 900 of 1200 (75 %)\n",
            "- Video sent 38.0 Mbit/s against a bitrate of 40.0 Mbit/s (95 %), means over time\n",
            "mean 80 % of the cap, lowest 21.3 Mbit/s, under half of the cap for 30.0 of 120.0 s (25 %)\n",
            "- Cuts:\n  - session 1, at 4.0 s: 50.0 to 25.0 Mbit/s\n  - session 1, at 5.5 s: 25.0 to 21.3 Mbit/s\n",
        ] {
            assert!(text.contains(want), "{want} in {text}");
        }
        let text = md(Rate {
            cut_list: Vec::new(),
            reports: 0,
            busy_reports: 0,
            ..r
        });
        assert!(text.contains("0 of 0 (–)") && text.contains("- Cuts: none\n"));
    }

    #[test]
    fn every_rerun_verdict_says_what_to_do() {
        for (v, want) in [
            (
                Verdict::Unconfirmed,
                "**Gate: FIRST FAILURE, rerun needed: cap:p99, capture (run-hil.ps1 -Confirm",
            ),
            (
                Verdict::Flaky,
                "**Gate: FLAKY: the rerun did not fail the same way (now: cap:p99, capture)",
            ),
            (
                Verdict::Incomplete,
                "**Gate: INCOMPLETE, rerun needed: no telemetry drop counter**",
            ),
            (
                Verdict::StaleBaseline,
                "**Gate: STALE BASELINE, not gated: android_version changed",
            ),
            (
                Verdict::UngatedTransport,
                "**Gate: not gated (USB runs gate after M1-14",
            ),
            (
                Verdict::NoBaseline,
                "**Gate: SLO cap passed; stages not gated",
            ),
        ] {
            let md = md(v, &[guard(true)]);
            assert!(md.contains(want), "{v:?}: {md}");
        }
        let md = md(Verdict::StaleBaseline, &[guard(true)]);
        assert!(
            md.contains("worse (not gated)") && !md.contains("REGRESSED"),
            "{md}"
        );
    }

    #[test]
    fn a_noisy_run_says_so_and_is_not_gated() {
        let md = md(Verdict::Noisy, &[guard(true), guard(false)]);
        assert!(md.contains("· NOISY\n"));
        assert!(md.contains("**Gate: not gated (noisy run"));
        assert!(md.contains("Check 2: idle 12.0 min, AC, CPU 4 %, free RAM 5.5 GB → noisy"));
        assert!(md.contains("| 0.40 | worse (not gated) |"), "{md}");
        assert!(!md.contains("REGRESSED"));
    }

    #[test]
    fn silence_is_always_reported_and_phases_only_for_the_scripted_pattern() {
        let a = analysis();
        let phase = |seconds, keyframes| Phase {
            seconds,
            frames: 3 * keyframes,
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
        let st = setup();
        let g = gate(Verdict::OtherPattern);
        let md = render(&run(&st), &[], &a, Some(&s), &g, &q);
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
            md.contains("- Moving: 30 s, 9 frames (0.3 fps), keyframes 6.0/min, bitrate changes 12.0/min\n- Still: 20 s, 0 frames (0.0 fps), keyframes 0.0/min, bitrate changes 18.0/min\n"),
            "{md}"
        );
        assert!(md.contains("transitions 2, bitrate cuts within 1 s after one 1 "));
        assert!(md.contains("### Scripted pattern (moving 10 s") && !md.contains("automatic"));
        let motion = Motion {
            session: 0,
            start_us: 0,
            seconds: 50.0,
            refresh_hz: 120,
            cpu_percent: 0.42,
        };
        let desktop = Run {
            pattern: "desktop",
            motion: Some(&motion),
            ..run(&st)
        };
        let md = render(&desktop, &[], &a, Some(&s), &g, &q);
        assert!(md.contains("### Automatic motion on the real desktop (moving 10 s, still 10 s"));
        assert!(
            md.contains("The motion was automatic")
                && md.contains("(120 Hz)")
                && md.contains("0.42 %"),
            "{md}"
        );
        assert!(md.contains("- Still: 20 s, 0 frames (0.0 fps)") && !md.contains("Scripted"));
        assert!(
            md.contains("**Expected while still: 2 frames**, one per still phase")
                && md.contains("once, 100 ms after it"),
            "{md}"
        );
        let plain = render(&run(&st), &[], &a, None, &gate(Verdict::Noisy), &q);
        assert!(plain.contains("### Feedback silence") && !plain.contains("Scripted"));
    }

    #[test]
    fn the_cross_device_probe_decides_only_with_a_verdict() {
        let a = analysis();
        let g = gate(Verdict::Pass);
        let side = |p99| probe::Side {
            sent: 6240,
            received: 6235,
            time: Some(Pct {
                n: 6235,
                p50: 5.0,
                p95: 7.0,
                p99,
                max: 90.0,
            }),
        };
        let d = |median| {
            Some(probe::Difference {
                median,
                low: median - 0.25,
                high: median + 0.25,
            })
        };
        let mut q = quic_overhead(&[]);
        q.check = Check::Fail;
        q.total_ms = Some(1.42);
        let st = setup();
        let md = render(&run(&st), &[], &a, None, &g, &q);
        assert!(md.contains("OVER LIMIT: run a cross-device probe"), "{md}");
        assert!(!md.contains("Cross-device probe"), "{md}");

        let mut with = |check, difference| {
            q.probe = Some(Probe {
                quic: side(12.5),
                udp: side(11.0),
                pairs: 26,
                compared: 26,
                difference,
                pairs_over: 4,
                pairs_under: 2,
                check,
            });
            render(&run(&st), &[], &a, None, &g, &q)
        };
        let md = with(probe::Check::Pass, [d(0.25), d(0.25), d(0.5)]);
        assert!(
            md.contains("| QUIC | 5.00 | 7.00 | 12.50 | 6240 | 0.08 % |")
                && md.contains("all frames together | 0.00 | 0.00 | 1.50 |")
                && md.contains("| 0.25 [0.00, 0.50] | 0.25 [0.00, 0.50] | 0.50 [0.25, 0.75] |")
                && md.contains("is over 1 ms against QUIC in 4 and against raw UDP in 2\n")
                && md.contains("- **PASS: QUIC stays**")
                && md.contains(
                    "- **For information: the cross-device probe below decides** (sum 1.42 ms"
                ),
            "{md}"
        );
        assert!(with(probe::Check::Over, [d(2.0); 3]).contains("- **OVER LIMIT: QUIC costs"));
        assert!(
            with(probe::Check::Stalls, [d(0.5); 3]).contains("- **NOT DECIDED: the median pair")
        );
        // Without a verdict the loopback check keeps its own.
        let md = with(probe::Check::Incomplete, [None; 3]);
        assert!(
            md.contains("OVER LIMIT: run a cross-device probe")
                && md.contains("- **INCOMPLETE: the probe failed"),
            "{md}"
        );
    }

    #[test]
    fn a_baseline_summary_flags_a_rise_past_the_previous_threshold() {
        let tb = |encode: Option<BaseStage>, decode: Option<BaseStage>| TransportBaseline {
            commit: "abc1234".into(),
            fps: 119.9,
            r_base_us: 2_000,
            stages: BTreeMap::from([("encode".into(), encode), ("decode".into(), decode)]),
            runs: vec![BaseRun {
                date: "2026-12-21 03:00".into(),
                commit: "abc1234".into(),
                seconds: 120.0,
                fps: 119.9,
                max_min_rtt_us: 2_000,
                mean_p_bytes: 14_947.0,
                guards: vec![guard(true), guard(true)],
                setup: setup(),
            }],
        };
        let old = tb(Some(base(10.0, 0.5)), Some(base(6.0, 0.1)));
        // encode: T = max(1.0, 0.25, 1.0) = 1.0; +1.5 is past it. decode: +0.2 is within 0.6.
        let new = tb(Some(base(11.5, 0.4)), Some(base(6.2, 0.1)));
        let md = baseline_summary(Transport::Wifi, &new, Some(&old));
        assert!(
            md.starts_with("## HIL baseline · Wi-Fi · `abc1234` · 5 runs\n"),
            "{md}"
        );
        assert!(
            md.contains("| encode | 14000 | 11.50 | 11.50 | 11.50 | 0.40 | 10.00 | 1.00 | **RAISED by more than T** |"),
            "{md}"
        );
        assert!(
            md.contains("| decode | 14000 | 6.20 | 6.20 | 6.20 | 0.10 | 6.00 | 0.60 | within T |"),
            "{md}"
        );
        assert!(
            md.contains("| capture | 0 | – | – | – | – | – | – | – |"),
            "{md}"
        );
        assert!(
            md.contains("**Owner approval needed in the PR:** encode"),
            "{md}"
        );
        assert!(md.contains("- Run 2026-12-21 03:00: 120 s, 119.9 fps, largest min RTT 2000 µs, idle 12/12 min, CPU 4/4 %"), "{md}");
        let first = baseline_summary(Transport::Wifi, &tb(Some(base(1.0, 0.0)), None), None);
        assert!(
            first.contains("| encode | 14000 | 1.00 | 1.00 | 1.00 | 0.00 | – | – | new |"),
            "{first}"
        );
        assert!(
            first.contains("`null` stages") && !first.contains("Owner approval"),
            "{first}"
        );
    }

    #[test]
    fn labels_cannot_inject_markdown() {
        assert_eq!(label("SM-X906B"), "SM-X906B");
        assert_eq!(label("a|b`c<d>[e](f)\n"), "abcdef");
        assert_eq!(label("|||"), "?");
        assert_eq!(label(&"x".repeat(100)).len(), 40);
        assert_eq!(value("a/b (c)|`[d]"), "a/b (c)d");
    }
}
