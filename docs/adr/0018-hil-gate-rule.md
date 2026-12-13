# ADR-0018: The HIL performance gate rule

Status: Proposed — decision needed (owner, at M1 approval) · 2026-12-13. On acceptance it amends ADR-0012 (the gate bullet only; the SLOs, the validity rule and the camera method stand) and ARCHITECTURE §4 and §11. ADR-0012 is not edited before then.

## Context

ADR-0012 says HIL runs "gate merges: a p99 regression above 10 % or 1 ms on any stage fails". M1-11 built the harness (PR #50, PR #65) and wrote that rule into code literally. The record shows why it cannot stand before the first baseline is merged (M1.md row M1-11: "ADR-0012 gate-rule ADR before the first baseline"):

1. **"10 % or 1 ms" is ambiguous, and the literal reading is the strict one.** `tools/hil/src/analyze.rs::regressed` fails when the p99 grows by more than 1 ms *or* by more than 10 % (test `regression_rule_is_ten_percent_or_one_ms`). So the effective limit is min(10 %, 1 ms). PR #50 (body, "Gate reading") and its round-1 review (recorded on issue #25) both flag it: sub-millisecond stages (`send`, `client_queue`, about 0.1 ms) fail on 10 µs. The same reading is strict at the top too: every stage whose p99 is above 10 ms is held to 1 ms. On QSV, encode alone is 8–19 ms p50–p95 (ARCHITECTURE §7); total is 20–80 ms by the SLOs. That makes 1 ms 1.25–5 % of the value. If "whichever is larger" was meant, that is a different rule, and it needs this ADR (issue #25, PR #50 follow-ups).
2. **A single 60 s run gives a noisy p99.** `run-hil.ps1` measures `-Seconds 60` by default, after a 2 s warm-up. At the nominal 120 fps that is about 7 200 frames per stage. The nearest-rank p99 (`analyze::percentiles`) is then the 73rd slowest frame, so it rests on 72 tail frames (36 if the stream runs at 60 fps, as the M0-6 Apollo baseline did). Even with independent frames, the number of frames above the true p99 is Binomial(7 200, 0.01): 72 ± 8.4 frames. A run's p99 therefore lands anywhere between the true p98.8 and p99.2 (95 % of runs). But frames are not independent. A 100 ms Wi-Fi stall delays about 12 consecutive frames at 120 fps, so the whole tail can be just 6 such events. A Poisson count of 6 has a standard deviation of 2.4, about 40 %. One stall more or less moves p99 from "inside a stall" to "outside it".
3. **Two stages have cliffs.** `present` includes the vsync wait (§4: 4.2 ms on average at 120 Hz). A frame that misses its vsync waits one more refresh, 8.3 ms. When the share of missed vsyncs crosses 1 %, the p99 of `present` and `total` jumps by about 8.3 ms, with no code change at all.
4. **The clock-aligned stages carry a per-session offset.** `transport` and `total` put client times on the host clock through a fit whose error is up to min RTT / 2 (ARCHITECTURE §11; `ClockSummary::min_rtt_us`). That error is constant within a session but differs between sessions. Two runs can therefore differ by up to (min RTT₁ + min RTT₂) / 2 without any change. On USB that is under 0.5 ms per session. On Wi-Fi the first run gives the real figure. For example, a min RTT of 3 ms would allow 1.5 ms on its own, more than the 1 ms limit.
5. **Per-stage gating multiplies false alarms.** `analyze::gate` gates 8 stages and fails the run if any one fails. If each stage has a false-alarm chance α per run, the run's chance is up to 1 − (1 − α)⁸: 7.7 % at α = 1 %, 15 % at 2 %, 34 % at 5 %. The issue #25 review suggested basing the rule on the spread of 2–3 valid runs, with an absolute noise floor.
6. **The baseline is a single run and says little about its conditions.** `-UpdateBaseline` writes one run's n/p50/p95/p99 per stage. `bench/baseline.json` (schema 1) keeps only `run: {date, commit}`. The idle-guard readings (idle minutes, CPU %, AC, free RAM), the min RTT, the frame rate and the run length are in the posted summary but not in the baseline. A later reader cannot tell whether a new run is comparable. Comparing one noisy run with another noisy run doubles the variance of the difference.
7. **Every run needs the owner.** The app does not reconnect to a paired PC without a Pair tap, so unattended nightly runs are not possible yet (issue #25, PR #50 follow-ups). Each extra run costs an owner tap and an idle window (≥ 10 min without input). That limits how many repeat runs a rule can ask for.
8. **Telemetry drops can bias the tail.** The engine's telemetry writer drops records when its channel is full and counts them only in memory (issue #25, PR #65 adversarial review). Drops happen under load, which is when the tail frames happen. So p99 can read low without any sign in the JSONL.

What stays as it is, in every option below:
- Only `gpu-bars` runs gate or write the baseline. `scripted` runs report per phase and are `OtherPattern` (PR #65). Still phases change what the stages contain.
- A run is valid only when every idle-guard check says `bench_ok`. Otherwise it is NOISY: it is never gated and never becomes a baseline (ADR-0012).
- `null` baseline values never gate. A stage that the baseline has and the run lacks fails.

## Options

The 8 stages are the ones in `analyze::STAGES`: capture, encode, send, transport, client_queue, decode, present, total. "Host-only" means capture, encode and send. "Client-only" means client_queue, decode and present. "Clock-aligned" means transport and total. Δ is run p99 − baseline p99, in ms.

### Option 1 — "Whichever is larger" (the minimal fix)

- **Rule:** a stage fails when Δ > max(10 % × baseline p99, 1 ms). The same rule applies to all 8 stages, and only p99 gates.
- **Samples:** one valid run of 60 s (≈ 7 200 frames at 120 fps). No minimum count, and no repeat.
- **Baseline:** one valid run (`-UpdateBaseline`), as today. It is refreshed when someone chooses to.
- **Noisy:** unchanged.
- **False alarms:** sub-ms stages almost never fail, because they now need +1 ms, about 10× their value. Stages under 10 ms need +1 ms. Stages above 10 ms need +10 %: 1.2–1.9 ms on encode, 2–8 ms on total. Still uncovered: the vsync cliff (8.3 ms) is larger than the limit for any `present`/`total` p99 below 83 ms. The clock offset on Wi-Fi can be close to 1 ms. Single run against single run, the 8-stage multiplication stays. A realistic guess is still one false FAIL every few runs, but it cannot be counted until the first runs exist.
- **Misses:** a sub-ms stage can grow 10× (send 0.1 → 1.0 ms) without failing its own row. Any stage below 10 ms can grow by up to 1 ms. A 40 ms USB total p99 can grow by 4 ms, which is 10 % of the USB p99 SLO.
- **Code:** one line in `analyze::regressed`, its test, and the gate wording in ARCHITECTURE §4/§11 and `tools/hil/README.md`.

### Option 2 — Noise-aware threshold, three-run baseline, confirm before failing

- **Rule:** a stage fails when Δ > T, with T = max(10 % × baseline p99, F, 2 × S). Δ must exceed **all three** terms:
  - F, the absolute floor: 0.25 ms for host-only and client-only stages. For clock-aligned stages it is max(1 ms, (largest min RTT of the three baseline runs + run min RTT) / 2), which bounds the difference of two sessions' clock-alignment errors (§11).
  - S, the noise: the spread (max − min) of the three baseline runs' p99 for that stage.
  - The 2 × S term puts the limit at about 2.4 standard deviations of a run-to-run difference, if the noise is normal. The expected range of 3 samples is 1.7 σ, and a difference of two runs has σ√2.
- **Percentiles:** only p99 gates. p50 and p95 are reported, as today.
- **Samples:** gate runs last 120 s (the default `-Seconds` goes from 60 to 120): about 14 400 frames at 120 fps, so the p99 rests on 144 tail frames. A stage with fewer than 3 000 frames after the warm-up does not pass. The run is INCOMPLETE (rerun), not PASS, so dropped frames cannot hide a regression.
- **Confirmation:** the first FAIL is UNCONFIRMED. The owner reruns the same build once (one more Pair tap). The run fails only if the same stage fails in both runs. Otherwise the verdict is FLAKY: it is reported on the PR and does not block. A rerun that comes out NOISY confirms nothing, and the PR's HIL evidence stays pending, as today's deferrals do.
- **Baseline:** three valid `gpu-bars` runs of 120 s on the same commit and transport, back to back in one idle window (3 Pair taps). For each stage the baseline stores the median p99 of the three runs and their spread S, plus n, p50 and p95. Per run it stores: date, commit, seconds, frame rate, min RTT, and the idle-guard readings (idle minutes, CPU %, AC, free RAM). If one of the three runs is NOISY, the set starts again.
- **Refresh:** before each milestone tag. Also in the same PR whenever a change moves a stage on purpose (the PR says so, and the reviewer checks the new numbers). Also after any change to the setup: GPU driver, Windows feature update, tablet firmware, router or Wi-Fi band.
- **False alarms (model, to be checked on the first baseline):** per stage, about 1–2 % from the 2 × S term alone. The 10 % and the floor terms lower it further. Across 8 stages that is ≤ 8–15 % of runs needing a rerun. After confirmation on the same stage, roughly 8 × (2 %)² ≈ 0.3 % of runs fail falsely. The vsync cliff and burst counts show up in S, because three runs see them. The clock offset is covered by F.
- **Misses:** the limit is max(10 %, F, 2 × S). Examples: `send` at 0.1 ms catches +0.25 ms (3.5×) but not +0.2 ms. A 30 ms USB total catches +3 ms, if S is small. On Wi-Fi, S may be large: a total spread of 5 ms gives T = 10 ms. That is the honest price, because a noisy link cannot gate finely. USB, with a small min RTT and few stalls, becomes the sharp gate.
- **Code:** see Consequences.

### Option 3 — Same-session A/B with a confidence interval

- **Rule:** no stored baseline decides the verdict. For each hot-path PR, the main build (A) and the PR build (B) run alternately, A B A B: 4 runs of 120 s in one idle window, with 4 Pair taps and two builds. Each run is cut into 5 s blocks (≈ 600 frames). A block bootstrap (10 000 resamples) gives the 95 % confidence interval of Δp99 = p99(B) − p99(A) per stage. A stage fails when the interval's lower bound is above max(10 % × p99(A), F), with F as in Option 2.
- **Samples:** ≥ 3 000 frames per stage per build, else INCOMPLETE.
- **Baseline:** `bench/baseline.json` stays as a record of each milestone (trend and README numbers) and does not gate.
- **Noisy:** if any of the 4 runs is NOISY, the comparison is NOISY.
- **False alarms:** by construction well under 2.5 % per stage, since the interval must clear the margin and not just zero. Drift (router, firmware, thermal, Windows updates) cancels out, because A and B are measured together.
- **Misses:** it detects Δ above the margin once the interval is narrow. With only 2 sessions per build, the per-session clock offset and Wi-Fi conditions widen the interval, so Wi-Fi again gates coarsely.
- **Code:** the most work. The driver needs a worktree build of main and A/B orchestration. `vetro-hil` needs multi-run input, block bootstrap and a new report. The owner's time per hot-path PR doubles, until unattended runs exist.

## Recommendation (the decision, if accepted)

**Option 2.**
- It removes the ambiguity.
- Its floors come from what the system can resolve: the clock error of §11, and sub-ms changes that no user sees against a 20 ms SLO.
- It measures the noise instead of guessing it.
- Confirmation brings the 8-stage multiplication down to a rerun, not a blocked PR.
- The owner pays 3 taps once per baseline, plus 1 tap only when a run fails.
- The code change stays inside `tools/hil`.

Option 1 is a one-line fix, but it keeps the single-run noise, the vsync cliff and the Wi-Fi clock offset. It would still fail on noise and miss sub-ms regressions.

Option 3 is the most rigorous. It is the natural next step once the app reconnects by itself and nightly runs need no tap: then A/B costs no owner time. A later ADR can adopt it then.

## Consequences

If Option 2 is accepted:
- **`tools/hil/src/analyze.rs`:**
  - `regressed` takes the baseline stage (median p99, spread), the run's `Pct` and the floor.
  - New constants: `MIN_GATE_FRAMES = 3_000` and the 0.25 ms floor. The clock-aligned floor is computed from `ClockSummary::min_rtt_us` of the run and the baseline.
  - `gate` gains `Verdict::Unconfirmed`, `Flaky` and `Incomplete`.
  - `updated_baseline` builds a stage from three `Analysis` values.
  - The test `regression_rule_is_ten_percent_or_one_ms` is replaced by a rule-table test.
  - New property test: T is never below any of its three terms.
  - New tests for confirmation and for the three-run baseline round trip.
- **`tools/hil/src/main.rs`:**
  - `--write-baseline` accepts three telemetry/guard sets.
  - New `--confirm <failing-stages.json>`. The first FAIL writes that file next to the summary.
  - Exit codes: 1 confirmed fail, a new code for UNCONFIRMED or INCOMPLETE (rerun), 0 otherwise.
- **`tools/hil/run-hil.ps1`:**
  - `-Seconds` defaults to 120.
  - `-UpdateBaseline` runs three sessions, with one Pair tap each.
  - New `-Confirm`.
  - An Italian message after an UNCONFIRMED result asks for one rerun.
- **`bench/baseline.json`:**
  - Schema 2, with per-stage `p99_spread` and per-run conditions.
  - The schema-1 file (all `null`) is replaced, never migrated.
- **Docs:** ARCHITECTURE §4 (last sentence) and §11 (Gate bullet); `tools/hil/README.md` (Gate, exit codes, baseline schema); `docs/it/GUIDA.md` §9 (three taps for the baseline, one rerun after a first failure); ADR-0012 status "Gate rule amended by ADR-0018"; the M1 status row (by the lead).
- **Follow-up, not part of the rule:** once the telemetry drop counter exists (issue #25), a run with any dropped record is INCOMPLETE. Until then, the engine log's drop count is checked by hand when the engine stops cleanly.
- **Owner cost:** one 3-run baseline session per milestone, before the M1 tag, about 3 × (2 min + reconnect) after the idle wait. One extra run only after a first failure.
- **Not changed:** the validity rule, the gpu-bars-only gate, the SLOs and the camera G2G method of ADR-0012.

If Option 1 is accepted: only the `regressed` line, its test and the gate wording change. If Option 3 is accepted: the code list above, plus the A/B driver and the bootstrap, and the GUIDA explains the 4-run session for each hot-path PR.

## Open questions

1. Which option (owner, at M1 approval)?
2. The 0.25 ms and 1 ms floors are judgement calls. The lead proposes to check them against the first baseline's spreads and, if they are clearly wrong, to fix them in the PR that merges that baseline, with this ADR updated before acceptance.
3. If the first Wi-Fi baseline shows a total-p99 spread above 20 %, should Wi-Fi be report-only and USB the only gate?
4. Should `total` p99 also fail against an absolute budget derived from the SLOs (USB 40 ms, Wi-Fi 80 ms), whatever the baseline? This ADR does not propose it.

## Alternatives

Options 1 and 3 above. Also considered and dropped:
- Gating on `total` only and reporting the other stages: one comparison instead of 8, but a regression in a small stage disappears inside total's noise, and the gate no longer says where the cost went.
- Gating on p95 instead of p99: steadier, but the SLOs are p99, and a gate that does not watch the tail misses stalls.

## Per il proprietario

Oggi il controllo delle prestazioni dice "fallisce se una fase peggiora più del 10 % o di 1 ms". Il programma lo legge nel modo più severo: le fasi piccolissime (0,1 ms) falliscono per 10 microsecondi di rumore. Inoltre una sola prova da un minuto è troppo ballerina per giudicare il caso peggiore (p99): basta un piccolo blocco del Wi-Fi in più o in meno. Le scelte sono tre:
1. Correggere solo la frase ("vale il più grande dei due"): costa poco, ma resta rumorosa.
2. Misurare la base di confronto con 3 prove di fila, così il programma vede quanto "balla" ogni fase, e ripetere una volta la prova prima di dire che qualcosa è peggiorato.
3. Ogni volta mettere a confronto la versione vecchia e quella nuova, alternandole (4 prove e 4 tocchi su "Pair" per ogni modifica).

La 2 ti costa 3 tocchi su "Pair" una volta per tappa, più un tocco in più solo quando una prova va male. La 3 diventerà conveniente quando il tablet si ricollegherà da solo.

**Domanda:** scegli l'opzione 2 (base di confronto da 3 prove e una ripetizione prima di dichiarare un peggioramento)? **Risposta consigliata: sì, opzione 2.**
