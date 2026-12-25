# ADR-0018: The HIL performance gate rule

Status: Accepted · 2026-12-19 (owner: Option 2; proposed 2026-12-13) · Amends ADR-0012 (the gate bullet only; the SLOs, the validity rule and the camera method stand) and ARCHITECTURE §4 and §11. ADR-0012's status line says so. Completeness amended by [ADR-0026](0026-same-encoder-state.md) (proposed): runs in different encoder states are not compared. ARCHITECTURE §4 and §11 change in the PR that implements the rule (see Consequences).

## Context

ADR-0012 says HIL runs "gate merges: a p99 regression above 10 % or 1 ms on any stage fails". M1-11 built the harness (PR #50, PR #65) and wrote that rule into code literally. The record shows why it cannot stand before the first baseline is merged (M1.md row M1-11: "ADR-0012 gate-rule ADR before the first baseline"):

1. **"10 % or 1 ms" is ambiguous, and the literal reading is the strict one.** `tools/hil/src/analyze.rs::regressed` fails when the p99 grows by more than 1 ms *or* by more than 10 % (test `regression_rule_is_ten_percent_or_one_ms`). So the effective limit is min(10 %, 1 ms). PR #50 (body, "Gate reading") and its round-1 review (recorded on issue #25) both flag it: sub-millisecond stages (`send`, `client_queue`, about 0.1 ms) fail on 10 µs. The same reading is strict at the top too: every stage whose p99 is above 10 ms is held to 1 ms. On QSV, encode alone is 8–19 ms p50–p95 (ARCHITECTURE §7); total is 20–80 ms by the SLOs. That makes 1 ms 1.25–5 % of the value. If "whichever is larger" was meant, that is a different rule, and it needs this ADR (issue #25, PR #50 follow-ups).
2. **A single 60 s run gives a noisy p99.** `run-hil.ps1` measures `-Seconds 60` by default, after a 2 s warm-up. At the nominal 120 fps that is about 7 200 frames per stage. The nearest-rank p99 (`analyze::percentiles`) is then the 73rd slowest frame, so it rests on 72 tail frames (36 if the stream runs at 60 fps, as the M0-6 Apollo baseline did). Even with independent frames, the number of frames above the true p99 is Binomial(7 200, 0.01): 72 ± 8.4 frames. A run's p99 therefore lands anywhere between the true p98.8 and p99.2 (95 % of runs). But frames are not independent. A 100 ms Wi-Fi stall delays about 12 consecutive frames at 120 fps, so the whole tail can be just 6 such events. A Poisson count of 6 has a standard deviation of 2.4, about 40 %. One stall more or less moves p99 from "inside a stall" to "outside it".
3. **Two stages have cliffs.** `present` includes the vsync wait (§4: 4.2 ms on average at 120 Hz). A frame that misses its vsync waits one more refresh, 8.3 ms. When the share of missed vsyncs crosses 1 %, the p99 of `present` and `total` jumps by about 8.3 ms, with no code change at all.
4. **The clock-aligned stages carry a per-session offset.** `transport` and `total` put client times on the host clock through a line fitted to the clock samples whose RTT is at most 2 × min RTT + 50 µs (`analyze::fit_clock`). Each kept sample's offset error is at most its RTT / 2, so the fit's worst-case error is about min RTT + 25 µs. ARCHITECTURE §11 and the summary say "within min RTT / 2", which is an approximation of the typical case. The error is constant within a session but differs between sessions, so two runs can differ by up to the sum of their two worst cases without any change. `ClockSummary::min_rtt_us` is the minimum across a run's sessions, not the worst session. On USB a session's min RTT is under 1 ms (§11). On Wi-Fi the first run gives the real figure. For example, a min RTT of 3 ms allows up to about 6 ms between two runs, far more than the 1 ms limit.
5. **Per-stage gating multiplies false alarms.** `analyze::gate` gates 8 stages and fails the run if any one fails. If each stage has a false-alarm chance α per run, the run's chance is up to 1 − (1 − α)⁸: 7.7 % at α = 1 %, 15 % at 2 %, 34 % at 5 %. The issue #25 review suggested basing the rule on the spread of 2–3 valid runs, with an absolute noise floor.
6. **The baseline is a single run and says little about its conditions.** `-UpdateBaseline` writes one run's n/p50/p95/p99 per stage. `bench/baseline.json` (schema 1) keeps only `run: {date, commit}`. The posted summary also has the idle-guard readings (idle minutes, AC, CPU %), the min RTT and the run length, but the baseline does not. Free RAM is in idle-guard's output but is not read (`parse::Guard`), and the frame rate is in neither. A later reader cannot tell whether a new run is comparable. Comparing one noisy run with another noisy run doubles the variance of the difference.
7. **Every run needs the owner.** The app does not reconnect to a paired PC without a Pair tap, so unattended nightly runs are not possible yet (issue #25, PR #50 follow-ups). Each extra run costs an owner tap and an idle window (≥ 10 min without input). That limits how many repeat runs a rule can ask for. The baseline is per transport (`usb`, `wifi`), and USB runs also need the tethering adapter on the Private profile (M1-14) and `-Bind <ip>:47800`.
8. **Telemetry drops can bias the tail, undetected.** The engine's telemetry writer drops records when its channel is full and counts them only in memory (issue #25, PR #65 adversarial review). The count is logged only on a clean stop (`vetro-engine` `lib.rs`, after `wait_idle`), but `run-hil.ps1` kills the engine (`Stop-Engine`), so the count never appears. Drops happen under load, which is when the tail frames happen. So p99 can read low with no sign in the JSONL or the log.

What stays as it is, in every option below (and in the accepted one):
- Only `gpu-bars` runs gate or write the baseline. `scripted` runs report per phase and are `OtherPattern` (PR #65). Still phases change what the stages contain.
- A run is valid only when every idle-guard check says `bench_ok`. Otherwise it is NOISY: it is never gated and never becomes a baseline (ADR-0012).
- `null` baseline values never gate. A stage that the baseline has and the run lacks fails.

## Options

Option 2 was chosen on 2026-12-19. Options 1 and 3 are kept as rejected alternatives.

The 8 stages are the ones in `analyze::STAGES`: capture, encode, send, transport, client_queue, decode, present, total. "Host-only" means capture, encode and send. "Client-only" means client_queue, decode and present. "Clock-aligned" means transport and total. Δ is run p99 − baseline p99, in ms.

### Option 1 — "Whichever is larger" (the minimal fix) — rejected

- **Why rejected:** it is a one-line fix, but it keeps the single-run noise, the vsync cliff and the Wi-Fi clock offset, and has no SLO cap. It would still fail on noise and miss sub-ms regressions.

- **Rule:** a stage fails when Δ > max(10 % × baseline p99, 1 ms). The same rule applies to all 8 stages, and only p99 gates.
- **Samples:** one valid run of 60 s (≈ 7 200 frames at 120 fps). No minimum count, and no repeat.
- **Baseline:** one valid run (`-UpdateBaseline`), as today. It is refreshed when someone chooses to.
- **Noisy:** unchanged.
- **False alarms:** sub-ms stages almost never fail, because they now need +1 ms, about 10× their value. Stages under 10 ms need +1 ms. Stages above 10 ms need +10 %: 1.2–1.9 ms on encode, 2–8 ms on total. Still uncovered: the vsync cliff (8.3 ms) is larger than the limit for any `present`/`total` p99 below 83 ms, and the Wi-Fi clock offset can exceed the limit on its own. Single run against single run, the 8-stage multiplication stays. The rate cannot be counted until the first runs exist, but nothing in this rule bounds it.
- **Misses:** a sub-ms stage can grow 10× (send 0.1 → 1.0 ms) without failing its own row. Any stage below 10 ms can grow by up to 1 ms. A 40 ms USB total p99 can grow by 4 ms, which is 10 % of the USB p99 SLO.
- **Code:** one line in `analyze::regressed`, its test, and the gate wording in ARCHITECTURE §4/§11 and `tools/hil/README.md`.

### Option 2 — SLO cap, noise-aware threshold from a five-run baseline, one confirming rerun — CHOSEN (owner, 2026-12-19)

A run fails when either of two checks fails.

**Check A, the SLO cap (absolute, no baseline):**
- On a `gpu-bars` run, `total` fails when its p99 is above 40 ms (USB) or 80 ms (Wi-Fi), or its p50 is above 20 ms (USB) or 30 ms (Wi-Fi). These are ADR-0012's glass-to-glass SLOs, and the check applies whatever the baseline says.
- `total` runs from capture to `OnFrameRendered`. It leaves out DWM composition before capture and the tablet panel's scan-out and response after it. So `total` is a lower bound on glass-to-glass: passing the cap is necessary, not sufficient, and the camera check of ADR-0012 stays the truth.
- If the first baseline already breaks the cap, that is an M1 exit-criteria failure for the owner at M1 approval, not a gate setting. Until the SLO holds, every run fails the cap, and CLAUDE.md's "performance gate failing twice" contact rule applies.

**Check B, the relative rule (per stage, against the baseline):**
- A stage fails when Δ > T, with T = max(10 % × baseline p99, F, 2 × S). Δ must exceed **all three** terms:
  - F, the absolute floor:
    - 0.25 ms for host-only and client-only stages;
    - for clock-aligned stages, max(1 ms, R_base + R_run + 50 µs). R is the largest per-session min RTT of the run; for R_base, the largest over the baseline runs. This is the worst case of point 4: each session's offset error is at most its min RTT + 25 µs.
  - S, the noise: the spread (max − min) of the five baseline runs' p99 for that stage.
- Only p99 gates in check B. p50 and p95 are reported, as today.

**Completeness (instead of a fixed frame count):**
- A run that is not complete is INCOMPLETE. It neither passes nor fails: the owner reruns it.
- **Host frames:** the host frame rate after the warm-up must be ≥ 98 % of the baseline's frame rate. So a change that drops frames cannot hide a regression, and a run that lost frames is not compared.
- **Client records:** matched client records ≥ 98 % of host frames.
- **Stages:** each gated stage's n ≥ 98 % of the frames it can have: host frames for host-only stages, matched frames for the others.
- **Telemetry drops:** the telemetry drop count must be 0. This needs the drop counter in the JSONL (issue #25), and that counter is a **precondition of the first baseline**. Until it exists, runs are reported, nothing is written to the baseline, and nothing is gated. Without it, the drop bias of point 8 would stay undetected.

**Run length:** gate runs last 120 s: `-Seconds` goes from 60 to 120, about 14 400 frames at 120 fps. The p99 then rests on 144 tail frames.

**Confirmation (per PR head commit):**
- A first failure of check A or B on a commit is UNCONFIRMED. The owner reruns that commit once (one more Pair tap).
- The rerun has to be valid (not NOISY) and complete. A NOISY or INCOMPLETE rerun does not count, and the owner repeats it.
- Outcome of the first valid, complete rerun:
  - **FAIL:** the same stage (or the same cap) fails again. It blocks the PR.
  - **FLAKY:** the rerun passes, or fails only a different stage. It is reported on the PR and does not block. There are no further reruns on that commit.
- A new push to the PR starts the confirmation again.

**Baseline:**
- **Runs:** five valid, complete `gpu-bars` runs of 120 s on the same commit and transport, back to back in one idle window (5 Pair taps per transport). If one run is NOISY or INCOMPLETE, it is repeated. Runs are never mixed across commits.
- **Per stage:**
  - p50, p95 and p99 are each the median over the five runs;
  - n is the smallest of the five;
  - S is the spread of the five p99s.
  - A stage missing in any of the five runs is `null` (never gated), and the baseline PR says why.
- **Per transport:** the frame rate (median of the five) and R_base.
- **Per run:** date, commit, seconds, frame rate, the largest per-session min RTT, the idle-guard readings (idle minutes, CPU %, AC, free RAM), and the setup, in two groups:
  - **Keys** (a change makes the baseline stale): the Windows build without UBR (major.minor.build, which changes only with a feature update), the tablet's Android version (`ro.build.version.release`), and on Wi-Fi the band (2.4/5/6 GHz).
  - **Information only** (shown, never makes the baseline stale): the Windows UBR, the GPU driver version, the tablet's `ro.build.fingerprint`, and on Wi-Fi the channel. These change about monthly (cumulative updates, drivers through Windows Update, Android security patches) or by themselves (auto-channel, DFS), so keying on them would turn "once per milestone" into about once a month.
  - No serial number or address is stored.

**Refresh:**
- **Each milestone:** the baseline is refreshed before the milestone is tagged.
- **Setup change:** `run-hil.ps1` records the same setup fields on every run. When a key differs from the baseline, the verdict is STALE BASELINE: reported, not gated, and a refresh is needed. When only an information field differs, the summary lists it ("changed since baseline") and the run is gated as usual. If such a run gives a confirmed FAIL, the lead first reruns main's commit once against the same baseline.
  - **Main fails the same way** when that rerun is valid and complete and fails every stage (and the cap, if the cap was named) that the PR's confirmed FAIL named. Then the setup moved (most likely the GPU driver, which encode depends on). A new baseline is measured on main's commit (five runs, like any baseline), and the PR is gated again against it under the normal rules, confirmation included. The PR is not blamed for the setup change, but it is never excused: it still has to pass against the new baseline.
  - **Otherwise** (main passes, fails only some of those stages, or the rerun is NOISY or INCOMPLETE and no valid, complete rerun of main follows), the PR's confirmed FAIL stands.
  - The extra main run, and the refresh when main does fail the same way, cost owner taps only when this happens.
- **A deliberate slowdown:** a PR that moves a stage on purpose carries the refreshed baseline. If that refresh raises any stage's p99 by more than its T, the owner approves it in the PR. Without this rule the baseline could ratchet up one refresh at a time. The SLO cap (check A) bounds that ratchet on `total` in any case.

**Transports:**
- M1 gates Wi-Fi only, until M1-14 lands the USB network profile; USB runs before then are reported, not gated.
- After M1-14, both transports gate. Each needs its own five-run baseline, and USB runs need the Private profile and `-Bind`.

**False alarms of check B.** Model: each stage's run p99 is normal with the same σ in every run and independent across runs and stages; only the 2 × S term counts (the 10 % and floor terms can only lower the rate). The base is the median of the baseline runs, and a rerun is compared with the same baseline, so the two attempts are not independent. Monte Carlo, 300 000 trials per cell, per stage / per run of 8 stages:

| Baseline | Threshold | First false fail (rerun needed) | Confirmed false fail (PR blocked) |
|---|---|---|---|
| 3 runs | 2 × S | 4.2 % / 29 % | 1.2 % / 9.3 % |
| 3 runs | 3 × S | 1.9 % / 14 % | 0.53 % / 4.2 % |
| 3 runs | 4 × S | 1.1 % / 8.5 % | 0.31 % / 2.4 % |
| **5 runs** | **2 × S** | **0.57 % / 4.5 %** | **0.08 % / 0.6 %** |
| 5 runs | 3 × S | 0.14 % / 1.1 % | 0.02 % / 0.1 % |

- **The rule picks five runs and 2 × S.** About 1 run in 22 needs a rerun, and about 1 in 170 blocks a PR falsely. That holds under this model; at 2 × S it is also finer than three runs at 4 × S: the mean range of five normal samples is 2.33 σ, so 2 × S ≈ 4.7 σ, against 6.8 σ.
- **Reality is worse than the model.** Stalls make the noise heavy-tailed (point 2), and the vsync cliff is two-valued (point 3), so the real rate is higher. Five baseline runs see a cliff only if they happen to straddle the 1 % missed-vsync share. Otherwise S misses it, and a run that crosses it fails check B. That is a real change in what the user sees, and the confirming rerun tells drift from noise.
- **Check A** can flap only when `total` sits right at an SLO, and the confirming rerun covers that too.

**Misses:**
- T = max(10 %, F, 2 × S). Examples: `send` at 0.1 ms catches +0.25 ms (3.5×) but not +0.2 ms. A 30 ms USB total catches +3 ms, if S is small.
- On Wi-Fi, S and F may both be large: a total spread of 5 ms gives T = 10 ms, and a 3 ms min RTT gives F ≈ 6 ms on the clock-aligned stages. A noisy link cannot gate finely. Check A still stops anything that breaks the SLO, and USB, with a small min RTT and few stalls, becomes the sharp gate after M1-14.

### Option 3 — Same-session A/B with a confidence interval — rejected for now

- **Why rejected:** the owner's time per hot-path PR doubles (4 Pair taps and two builds) while every run still needs a tap. It becomes the natural next step once the app reconnects by itself and nightly runs need no tap. A later ADR can adopt it then.

- **Rule:** no stored baseline decides the verdict. For each hot-path PR, the main build (A) and the PR build (B) run alternately, A B A B: 4 runs of 120 s in one idle window, with 4 Pair taps and two builds. Each run is cut into 5 s blocks (≈ 600 frames). A block bootstrap (10 000 resamples) estimates the 95 % confidence interval of Δp99 = p99(B) − p99(A) per stage. A stage fails when the interval's lower bound is above max(10 % × p99(A), F), with F as in Option 2. Option 2's SLO cap can be added unchanged.
- **Samples:** Option 2's completeness ratios, per build.
- **Baseline:** `bench/baseline.json` stays as a record of each milestone (trend and README numbers) and does not gate.
- **Noisy:** if any of the 4 runs is NOISY, the comparison is NOISY.
- **False alarms (an estimate, not a bound):** the blocks resample variation within a session. With only 2 sessions per build, the variation between sessions (clock offset, Wi-Fi conditions, thermal state) is barely sampled, so the interval is too narrow and the real rate is above its nominal 2.5 % per stage. The margin (10 %, F) lowers it. Drift (router, firmware, Windows updates) cancels out, because A and B are measured together.
- **Misses:** it detects Δ above the margin once the interval is narrow. On Wi-Fi the margin F is again large.
- **Code:** the most work. The driver needs a worktree build of main and A/B orchestration. `vetro-hil` needs multi-run input, block bootstrap and a new report. The owner's time per hot-path PR doubles, until unattended runs exist.

## Decision

**Option 2**, accepted by the owner on 2026-12-19. Why:
- It removes the ambiguity.
- The SLO cap keeps any baseline, or any ratchet of baselines, from hiding a regression past the SLO.
- Its floors come from what the system can resolve: the worst-case clock error, and sub-ms changes that no user sees against a 20 ms SLO.
- It measures the noise instead of guessing it.
- With five baseline runs and one confirming rerun, the model gives 4.5 % of runs needing a rerun and 0.6 % blocking falsely; the real rate is higher with stalls.
- The owner pays 5 taps per gated transport per milestone (Wi-Fi only in M1), plus 1 tap only when a run fails. Extra refreshes come only with a Windows feature update, a new Android version or a Wi-Fi band change, or when a confirmed FAIL turns out to be a driver update.
- The code change stays inside `tools/hil`, plus the telemetry drop counter it needs as a precondition.

Its costs:
- gate runs take 2 minutes instead of 1;
- Wi-Fi gates coarsely;
- baselines cost 5 taps per transport.

Option 3 is the most rigorous about drift. Once the app reconnects by itself and nightly runs need no tap, A/B costs no owner time, and a later ADR can adopt it.

**Provisional values.** The 0.25 ms floor and the 98 % completeness ratio are judgement calls and stay provisional until the first baseline exists. They can be recalibrated once, in the PR that merges that first baseline: the recalibration is recorded as an amendment line in this ADR's Status, with the owner's sign-off in that PR. Any other change to the rule, or a second change to these two values, needs an amending ADR.

## Consequences

With Option 2 accepted:
- **Precondition, `vetro-engine` (core-engineer, telemetry format change):** a periodic drop-counter line in the JSONL, read by `vetro-hil`. Until it exists there is no baseline and no gate (issue #25).
- **`tools/hil/src/analyze.rs`:**
  - `regressed` takes the baseline stage (median p99, spread), the run's `Pct` and the floor.
  - New constants: the 0.25 ms floor, the 50 µs clock term, the 98 % completeness ratio, and the SLO caps per transport.
  - `ClockSummary` gains the largest per-session min RTT.
  - `gate` gains the cap check, completeness, and `Verdict::Unconfirmed`, `Flaky`, `Incomplete` and `StaleBaseline`.
  - `updated_baseline` builds a stage from five `Analysis` values.
  - The test `regression_rule_is_ten_percent_or_one_ms` is replaced by a rule-table test.
  - New property test: T is never below any of its three terms.
  - New tests for the cap, completeness, confirmation, a stale key against a changed information field, and the five-run baseline round trip.
- **`tools/hil/src/parse.rs`:** `Guard` reads `free_ram_gb`, and a setup record is parsed.
- **`tools/hil/src/main.rs`:**
  - `--write-baseline` accepts five telemetry/guard/setup sets.
  - New `--confirm <failing.json>`. The first failure writes that file (commit, failing stages or cap) next to the summary.
  - Exit codes: 0 pass, flaky, noisy or no baseline; 1 confirmed fail; 2 usage or input error; **new 3 "rerun needed"** (UNCONFIRMED, INCOMPLETE, STALE BASELINE).
- **`tools/hil/src/report.rs`:**
  - The clock line says "within min RTT + 25 µs (worst case)" instead of "min RTT / 2".
  - It shows the frame rate, the completeness ratios, the drop count and the setup fields.
- **`tools/hil/run-hil.ps1`:**
  - `-Seconds` defaults to 120.
  - It records the setup fields, reading them only: keys (Windows major.minor.build, `adb shell getprop ro.build.version.release`, Wi-Fi band) and information (UBR, GPU driver, `ro.build.fingerprint`, Wi-Fi channel).
  - `-UpdateBaseline` runs five sessions, with one Pair tap each.
  - New `-Confirm`.
  - It maps vetro-hil's exit 3 to a **new exit 11 "rerun needed"** (exit 3 already means a setup problem), with an Italian message asking for one rerun.
- **`bench/baseline.json`:**
  - Schema 2: per-stage `p99_spread`, a per-transport frame rate and R_base, and per-run conditions and setup (keys and information fields kept apart).
  - The schema-1 file (all `null`) is replaced, never migrated.
- **Docs:**
  - ARCHITECTURE §4 (last sentence) and §11 (the Gate bullet, and the clock bound now worded as an approximation);
  - `tools/hil/README.md` (Gate, exit codes, baseline schema);
  - `docs/it/GUIDA.md` §9: five taps for a baseline, one rerun after a first failure, Wi-Fi only until M1-14;
  - ADR-0012's status line: "Gate rule amended by ADR-0018" (done with the acceptance);
  - the M1 status row (by the lead).
- **Owner cost:**
  - one five-run baseline session per gated transport per milestone: about 5 × (2 min + reconnect) after the idle wait; in M1, Wi-Fi only;
  - an extra five-run session only after a Windows feature update, a new Android version, a Wi-Fi band change, or a confirmed FAIL that main reproduces (for example after a GPU driver update): monthly updates alone do not force one;
  - one extra run only after a first failure.
- **Not changed:** the validity rule, the gpu-bars-only gate, the SLOs and the camera G2G method of ADR-0012.

## Open questions

Settled: which option (the owner chose Option 2 on 2026-12-19), and the handling of the 0.25 ms floor and the 98 % ratio (provisional, see Decision). One question stays open:

1. If the first Wi-Fi baseline shows a total-p99 spread above 20 %, should Wi-Fi check B be report-only, keeping only the SLO cap on Wi-Fi, with USB as the only fine gate after M1-14? The owner decides this, through an amending ADR. Consequence to weigh: USB does not gate until M1-14, so if Wi-Fi check B became report-only during M1, M1 would have no relative gate at all, only the SLO cap.

## Alternatives

Options 1 and 3 above (rejected, reasons in their sections). Also considered and dropped:
- Three baseline runs at 3 × S or 4 × S: two fewer taps, but more false blocks (4.2 % and 2.4 % of runs in the table) and a coarser limit (5.1 σ and 6.8 σ, against 4.7 σ).
- Gating on `total` only and reporting the other stages: one comparison instead of 8, but a regression in a small stage disappears inside total's noise, and the gate no longer says where the cost went.
- Gating on p95 instead of p99: steadier, but the SLOs are p99, and a gate that does not watch the tail misses stalls.

## Per il proprietario

Fino a oggi il controllo delle prestazioni dice "fallisce se una fase peggiora più del 10 % o di 1 ms". Il programma guarda il tempo che 99 immagini su 100 non superano, e legge la regola nel modo più severo: le fasi piccolissime (0,1 ms) falliscono per 10 microsecondi di rumore. Inoltre una sola prova da un minuto è troppo ballerina: basta un piccolo blocco del Wi-Fi in più o in meno.

Le scelte erano tre:
1. Correggere solo la frase ("vale il più grande dei due"): costa poco, ma resta rumorosa.
2. Fissare un limite che non si supera mai (i tempi promessi: 40 ms via cavo, 80 ms via Wi-Fi). Poi misurare la base di confronto con 5 prove di fila, così il programma vede quanto "balla" ogni fase, e ripetere una volta la prova prima di dire che qualcosa è peggiorato.
3. A ogni modifica mettere a confronto la versione vecchia e quella nuova, alternandole: 4 prove e 4 tocchi su "Pair" ogni volta.

Con la 2, secondo il calcolo, circa una prova su 22 va ripetuta (in pratica un po' di più, fino a circa una su 10) e circa una su 170 blocca una modifica per sbaglio. I suoi costi:
- ogni prova dura 2 minuti invece di 1;
- sul Wi-Fi il controllo è grossolano: vede solo peggioramenti grandi, ma il limite fisso resta;
- la base di confronto costa 5 tocchi su "Pair" per ogni collegamento, una volta per tappa (in M1 solo Wi-Fi), più un tocco solo quando una prova va male. Va rifatta anche dopo un grande aggiornamento di Windows o di Android, o se cambi la banda del Wi-Fi; gli aggiornamenti mensili non bastano a rifarla.

La 3 diventerà conveniente quando il tablet si ricollegherà da solo.

**Decisione presa (19 dicembre 2026):** hai scelto l'opzione 2. Questa regola varrà quando sarà pronta nel programma (oggi il programma usa ancora la regola vecchia). La regola: limiti fissi sul totale, 40/80 ms nel caso peggiore su 100 e 20/30 ms nel valore mediano (via cavo/via Wi-Fi), base di confronto da 5 prove, una ripetizione prima di dichiarare un peggioramento. Le opzioni 1 e 3 restano scritte qui sopra come alternative scartate (la 3 si potrà riprendere quando il tablet si ricollegherà da solo).

**Cosa resta da fare, e non tocca a te adesso:** prima di misurare la base di confronto serve il contatore dei dati persi nel file delle misure (lo scrive un agente). Ti chiederò i 5 tocchi su "Pair" quando sarà il momento, con il Wi-Fi di casa.
