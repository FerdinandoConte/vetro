# HIL harness (`tools/hil/`)

One hardware-in-the-loop run: the real engine on this PC streams the GPU test pattern to the real
tablet, and the run's telemetry becomes per-stage p50/p95/p99, a performance gate against
[`bench/baseline.json`](../../bench/baseline.json) and a Markdown summary posted to the milestone's
tracking issue. Rules: [ARCHITECTURE §11](../../ARCHITECTURE.md#11-telemetry-and-measurement),
[ADR-0012](../../docs/adr/0012-latency-slo-measurement.md), gate rule
[ADR-0018](../../docs/adr/0018-hil-gate-rule.md).

- `run-hil.ps1`: the driver (build, install, wait for an idle PC, benches, engine session, post).
- `vetro-hil` (this crate): reads the files and writes the summary. Unit- and property-tested,
  no device needed: `cargo test -p vetro-hil`.
- `DeskMover.cs`: the window of `-MoveWindow`, compiled by the driver.

## How to run

From the repository root, on the latest `main`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14
```

| Parameter | Meaning |
|---|---|
| `-Transport usb\|wifi` | Which link the tablet uses; picks the baseline and the §4 budgets. Required. |
| `-Device <model>` | The tablet's model (default `SM-X906B`). No other model is ever used (see "Other Android devices"). |
| `-Issue <n>` | Tracking issue to comment on (M1: 14). Required unless `-NoPost`. |
| `-NoPost` | Write the summary locally only. |
| `-Seconds <n>` | Measured time after the tablet connects (default 120, ADR-0018; the first 2 s are warm-up). |
| `-TransportProbe <n>` | Also run the cross-device probe of ADR-0006 for about n seconds, 0 to 1200 (default 0: not run; see "Cross-device transport probe"). |
| `-Pattern gpu-bars\|scripted\|desktop` | Engine test pattern (default `gpu-bars`, always moving). `scripted`: moving 10 s, then still 10 s (no frames, as a still desktop), repeated from the session's first frame; adds the per-phase section. Use it with `-Seconds 120` (six motion starts). `desktop` (M1-9): no pattern, the engine creates the virtual monitor and streams its real desktop, so frames come only while something on it moves (add `-MoveWindow`, or play a video or drag a window there); never gated. |
| `-Pattern gpu-noise` | Like `gpu-bars`, but so detailed that the encoder needs the whole bitrate (see "A stream that fills the bitrate"). Never gated, never a baseline. |
| `-MoveWindow` | With `-Pattern desktop` only: the harness moves a window of its own on the virtual monitor, moving 10 s, then still 10 s, and the summary splits the run by phase (see "Automatic motion"). |
| `-WaitIdleMinutes <n>` | How long to wait for `bench_ok` before measuring anyway as NOISY (default 30). |
| `-Bind <ip:port>` | Engine address. Wi-Fi: optional. USB: must be the tethering adapter's IPv4; left out, the driver finds it and uses port 47800. |
| `-SkipBuild` | Use the binaries already in `target/`. |
| `-UpdateBaseline` | Measure five `gpu-bars` runs on this clean commit (one Pair tap each; a run that does not qualify is repeated, at most 8 sessions) and write `bench/baseline.json` from them; merge by PR. The benches run before the first session only. |
| `-Confirm` | Rerun the newest first failure (`bench/hil/raw/*/failing.json`) once, on the same commit. |
| `-SelfTest` | Check the toolchain, USB tethering and device choice logic, then print what a run would pick on this PC. No tablet, no build; CI runs it. |

Exit code: 0 done (gate passed or flaky, noisy, not gated, or baseline written), 10 performance
gate failed and confirmed by the rerun, 11 rerun needed (a first failure: run again with
`-Confirm`; an incomplete run or a stale baseline: the Gate line says why), 2 wrong parameters (1
if PowerShell rejects one itself), 3 setup, device or run problem (the message, in Italian, says
what to do).

## What the owner does

One time (the driver checks each and prints the missing command; it never installs anything):
1. `rustup target add aarch64-linux-android --toolchain stable-x86_64-pc-windows-msvc` (builds the
   tablet's bench and the app library). Builds use the MSVC toolchain of `rust-toolchain.toml`'s
   channel, whatever rustup's default host is, unless `RUSTUP_TOOLCHAIN` is set: rustup has no host
   field, so on a PC whose default host is gnu `stable` would be the gnu toolchain, which has no
   android target and must not build the engine (#108). The toolchain used is in `rustc.txt`.
2. `powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1` (FFmpeg for the
   GPU encoder), if `third_party\ffmpeg` is missing.
3. `gh auth login`, if `gh` is not signed in (only for posting).
4. If the tablet has an APK from CI, a local build is signed with a different debug key and the
   install fails once: `adb -s model:SM_X906B uninstall dev.vetro.app` (this forgets the tablet's pairings).

Every run (physical steps):
1. Tablet on the USB cable, USB debugging allowed for this PC (GUIDA section 14), screen on and
   unlocked, on the same Wi-Fi as the PC (network profile Private) for `-Transport wifi`. For
   `-Transport usb`, USB tethering on (tablet: Settings, search "USB tethering"): the driver stops with exit 3 when no up tethering adapter (RNDIS or UsbNcm
   driver) has an address, when `-Bind` names another address, or when the adapter's network is
   not Private (it prints the administrator command). It then binds the engine there, so the
   pairing URI and `engine.log`'s `listening on` line carry the tethering address.
2. PC on the charger. Start the command, then **do not touch the PC**: the run is valid only after
   10 minutes without input, on AC power and with CPU under 20 %. The tablet may be touched.
3. When the PC beeps three times, unlock the tablet (the driver wakes its screen) and tap **Pair** (the pairing code is already in the
   field; it is valid 5 minutes). Leave the tablet on the stream until the command ends. With
   `-UpdateBaseline` the PC beeps again for each of the five runs: one tap each.
4. After exit 11 with "Prima prova fallita", run the same command again with `-Confirm` (one more
   tap): only the same stage or cap failing again blocks the PR.

**Other Android devices** may stay attached; the run never touches them. It uses only the device whose
model is `-Device` (default `SM-X906B`, the test tablet): the whole name as `adb devices -l` shows it,
with `-` or `_`, in any case. If that model is not attached, the run stops (exit 3), also when another
device is the only one there. Two of the model stop it too (the tablet both on the cable and on wireless
debugging counts twice), unless the environment variable `ANDROID_SERIAL` names one of them; an
`ANDROID_SERIAL` that names any other device stops the run. The messages list the models, never the
serial numbers. Every adb command names the device (`-s`); the
APK build ends with its own Gradle process (`--no-daemon`) and stops no shared daemon. The driver never
stops the adb server, but adb itself replaces a running server of another version: use one
platform-tools for all the work on the PC.

Close any running `vetro-engine` (or the tray's engine) first: the run starts its own on port
47800 and the tray pipe.

**The bitrate cap you set in the tray is ignored** (`--ignore-settings`, #216): every run uses the
default cap of the build it measures. With the saved one, a low cap would give smaller, faster
frames and hide a regression or end up in the baseline, and builds that differ only in the default
would all run at the same cap. The run does not change the saved cap either: one set in the tray
during a run lasts until that run's engine stops. `engine.log` says so in its "bitrate cap:" line.
An engine started by hand for a measurement needs the flag too.

Unattended nightly runs are not possible yet: the engine remembers pairings since M1-12 part A,
but the app connects to a paired PC only after a tap. It does reconnect by itself to an engine that
was killed (#128), so the driver closes the app before each engine start: every run is a fresh
session and needs the Pair tap.

## What it measures

Stages, in ms, from the engine's JSONL (`--telemetry-out`), which also holds what the client sends
on its telemetry stream (per-frame times, clock samples, link reports):

| Stage | From → to | Clock |
|---|---|---|
| `capture` | capture → encoder submit | host |
| `encode` | submit → bitstream out | host |
| `send` | bitstream → every datagram queued in quinn | host |
| `transport` | every datagram queued → frame complete on the tablet | host + aligned client |
| `client_queue` | frame complete → decoder input (the client's tokio hot path) | client |
| `decode` | decoder input → output buffer | client |
| `present` | output buffer → rendered (`OnFrameRendered`, API 33+; on the SM-X906B that is the release to the display surface, without the vsync wait: ARCHITECTURE §6.2 *Render time*) | client |
| `total` | capture → rendered, without the display itself (not glass-to-glass) | host + aligned client |

Client times are put on the host clock offline: a line through the clock samples whose RTT is at
most 2 × min RTT + 50 µs, so drift is corrected. Each kept sample is off by at most its RTT / 2, so
a session's alignment is within its min RTT + 25 µs in the worst case (often about min RTT / 2);
the error is constant within a session and differs between sessions. The summary also reports:
- **completeness**: the host frame rate after the warm-up, the share of host frames with a client
  record, and the telemetry drop counts of the engine and the app (ADR-0018);
- **setup**: the keys (Windows major.minor.build, the tablet's Android version, the Wi-Fi band) and
  the information fields (Windows UBR, GPU driver, the tablet's build fingerprint, the Wi-Fi
  frequency), and which information fields changed since the baseline. The band and frequency are
  the tablet's, from `adb shell cmd wifi status`; only the frequency number is kept, never the
  network name or an address;
- **SLO cap**: `total`'s p50 and p99 against ADR-0012's SLOs;
- **P-frame size** after the warm-up (#218, ADR-0026): the **mean**, which decides whether a run is
  comparable; the **normal** size (p95); and the share of **shrunken** frames: under a fifth of the
  normal size, or of the bitrate's budget per frame (bitrate / frame rate) where a cut made that
  smaller. QSV sends such frames for the same moving picture after the first keyframe of some new
  encoders. Both limits come from the run itself, so they hold at any cap, and a pattern with only
  small frames has none. With `-Pattern desktop` small frames also mean that little changed. When
  the share is not 0, a second line gives `total` over the full-size frames, beside that over all
  frames. Only the mean gates; the rest explains a run;
- **clock sync**: drift (ppm) and the error of the client's live estimate (minimum-RTT sample of
  the last 8, up to 8 s old) against the fit, versus the < 0.5 ms USB target;
- **queueing**: transport minus its fastest frame, an upper bound of the host send-queue delay;
- **transport episodes** (#154): on Wi-Fi, stretches of slow transport about 66 s apart decide the
  raw p99 of a two-minute run by how many of them fall in it. An episode is at least 40 frames with
  a transport over 20 ms, each sent at most 400 ms after the previous slow one. The summary lists
  each one (start, length, slow frames, peak) and gives transport p99 for all frames and without the
  frames from 100 ms before to 100 ms after an episode. The limits fit 120 Hz and were fixed on
  2026-12-22, from earlier runs and before the A/B of #154. The second p99 is for comparing runs:
  the gate and the baseline use the raw one, and a report never quotes it alone. Episodes and both
  figures cover only frames after the warm-up that have a client record: frames that never arrived
  count nowhere here, only in the completeness. **The second p99 can hide a regression:** slow
  frames need not be dense, so one every 400 ms for 16 s takes all 16 s out, and on a link that is
  always slow nothing is left (`–`). The share of frames left out is printed beside it: compare two
  runs by the second p99 only when both shares are small, and look at the raw one first;
- **keyframes** (after the warm-up, so not the opening IDR): per minute, bitrate changes per minute (each one an IDR on QSV), keyframe size,
  transport of keyframes versus other frames;
- **rate control**: cap, settled bitrate (median of the second half) against the cap and against
  the highest rate the client reported receiving, cuts, loss; the share of the client's reports
  that were **not app-limited** (the engine sent over half of the bitrate since the report before;
  on the others rate control holds, whatever the link does), video sent against the bitrate, the
  bitrate over time (mean, lowest, time under half of the cap) and each cut with its time. The
  share is replayed from the engine's own frame records with the engine's rule; for up to about
  200 ms after a bitrate change the engine already compares with the new bitrate, the replay not yet.
  These lines cover the whole run, the warm-up included;
- **feedback silence** (every pattern): windows with no `link_feedback` line for over 500 ms
  (from 500 ms after a report to the next one, or to the session's last frame; none before the
  first report), their total time, and the keyframes and bitrate cuts captured inside them: the
  IDRs the host's silence timeout costs on QSV/AMF/MF;
- **scripted pattern** (`-Pattern scripted` only): the schedule is replayed from each session's
  first frame (the engine's zero too; it ends each moving phase up to 40 ms early, so every frame
  is filed in the phase it was captured in) (`vetro_engine::source::script_moving`, a copy here checked by a test), then per
  phase after the warm-up: n/p50/p99 of every stage, seconds, keyframes and bitrate changes per
  minute; and the still→moving transitions with the bitrate cuts on frames captured within 1 s of
  one (false overuse at motion start). Still phases send no frames, so their stages hold forced
  keyframes only and their bitrate changes per minute are zero by construction (a decision taken
  while still shows on the next moving frame). Frames up to 500 ms after a silence window or
  after the first second of a moving phase still count, because a replacement encoder's IDR
  (QSV/AMF/MF) comes about 200 ms after the decision. A scripted run is never gated and
  `-UpdateBaseline` refuses it: the baseline is gpu-bars only;
- **automatic motion** (`-MoveWindow` only): the same per-phase table and lines, on the window's own
  schedule, with the frames and the frame rate of each phase;
- **ADR-0006 exit check**: `loopback_bench` (`crates/vetro-transport/examples`) runs QUIC and then
  raw UDP with the same fragments on the PC and, cross-compiled, on the tablet; the sum of the two
  p99 differences must be ≤ 1 ms. Each loopback pays send and receive on one device, so the sum
  over-counts the real path: over the limit means the cross-device probe (`-TransportProbe`) comes
  before the exit plan. When that probe has a verdict, it is the one that counts.

**Gate** ([ADR-0018](../../docs/adr/0018-hil-gate-rule.md), in this order; the exit codes are
`vetro-hil`'s, which `run-hil.ps1` maps 1 → 10 and 3 → 11):
1. **NOISY**: either idle-guard check (before the benches, after the session) is not `bench_ok`.
   Nothing is gated, exit 0 (exit 3 with `--confirm`: a noisy rerun does not count, repeat it).
2. Only `gpu-bars` runs gate; USB runs are reported, not gated, until M1-14 (`USB_GATES`). `gpu-bars`
   sends about 14 Mbit/s: app-limited at the cap of 50 used until #184, not at 15 or 25. Do not compare
   older `gpu-bars` results directly with new ones. The cap is not a setup key: a new default cap needs
   a new baseline.
3. **INCOMPLETE** (rerun, exit 3) when a telemetry drop counter is missing (engine or app older
   than ADR-0018).
4. **STALE BASELINE** (exit 3, refresh the baseline): a setup key differs from the baseline's. It
   comes before the other completeness checks, which compare against that baseline. A changed
   information field is listed and the run is gated as usual.
5. **INCOMPLETE** (rerun, exit 3): a drop counter above 0; the host frame rate under 98 % of the
   baseline's; client records under 98 % of the host frames after the warm-up; or a gated stage (a
   stage with a baseline value, and always `total`) with values for under 98 % of the frames it can
   have (host frames for capture/encode/send, matched frames for the others). A stage with no
   value at all is not incomplete: it fails below.
   **Not comparable** (ADR-0026): the mean P-frame size differs from the baseline's by more than
   10 %. Then only check A counts: over the cap the run is UNCONFIRMED or FAIL as below, under it
   INCOMPLETE. INCOMPLETE is not a pass: the PR does not merge on it. If the rerun is not comparable
   again, run main's commit once against the same baseline. Refresh the baseline only if main is not
   comparable either; if main is, the PR changed the frame sizes and has to explain it. A wanted
   change needs a new baseline in that PR, approved by the owner.
6. **Check A**, the SLO cap: `total` p99 above 40 ms (USB) / 80 ms (Wi-Fi) or p50 above 20 / 30 ms
   fails (`cap:p99`, `cap:p50`), whatever the baseline says; a missing `total` fails both.
   **Check B**, per stage with a baseline value: Δ = run p99 − baseline p99 fails when
   Δ > T = max(10 % × baseline p99, F, 2 × S). F is 0.25 ms, and for the clock-aligned stages
   (`transport`, `total`) max(1 ms, R_base + R_run + 50 µs), R being the largest per-session min
   RTT. S is the spread of the five baseline p99s. A gated stage the run lacks fails. `null`
   baseline values never gate. The table shows S and T per stage.
7. No failure: **PASS** (exit 0), or "SLO cap passed" when there is no baseline. A first failure
   is **UNCONFIRMED** (exit 3): `vetro-hil` writes `failing.json` next to the summary (commit,
   transport, the failed stages and caps), and the owner reruns with `-Confirm`. The rerun is
   **FAIL** (exit 1, blocks the PR) when a named stage or cap fails again, else **FLAKY** (exit 0,
   reported). The rerun must be the same commit and transport; a new push starts again.

Both checks run `idle-guard.ps1 -CpuSeconds 5`: CPU load is the mean of 5 one-second readings. The
end check first waits for the engine to exit and settles 5 s, then takes the mean over 5 s, so the
engine's teardown cannot mark a quiet run NOISY (#115). With no CPU reading at all the guard prints
`cpu_load_pct` -1 and `bench_ok` false. The
summary's commit gets `-dirty` only when a tracked file is changed; untracked files do not count.

## Files

Each run writes `bench/hil/raw/<time>/` (git-ignored): `guard-start.json`, `guard-end.json`,
`bench-pc.txt` and `bench-tablet.txt` (not in a baseline's later runs), `telemetry.jsonl`,
`engine.log`, `run.json` (date, commit, transport, pattern, device model, setup), `summary.md`,
`failing.json` after a first failure, `baseline-summary.md` in the run that completed a baseline,
and `rustc.txt` (`rustc -vV` of the toolchain that built the run; not written with `-SkipBuild`).
The pairing code is passed to adb in memory and is never written. The summary holds numbers, the
tablet model, the commit and the setup fields only (no serial number or address).

`vetro-hil` reads a run folder: `vetro-hil --run <dir> [--baseline bench/baseline.json] [--confirm
<failing.json>]`. `vetro-hil --write-baseline bench/baseline.json --baseline bench/baseline.json
--run <dir>` × 5 writes the baseline. It refuses (exit 2, with every reason) a NOISY run, an
incomplete one (including drops > 0 or no drop counter), another pattern than `gpu-bars`, mixed
transports, mixed commits, a `-dirty` commit, setup keys that differ between runs, or a mean
P-frame size over 10 % away from the first run's (ADR-0026); with fewer
than five runs that all qualify it writes nothing (exit 3), which is how `-UpdateBaseline` checks
each new run. Runs from before the drop counter (all runs up to 2026-12-20) are refused, with no
override: ADR-0018 makes the counter a precondition of the first baseline. The new baseline's
summary marks each stage whose p99 rose by more than the previous T: the owner approves those in
the PR. If the second and the third run are both refused as not comparable with the first, the first
one is probably the odd one: stop and start again.

`bench/baseline.json`, schema 2 (schema 1 is refused, never migrated):

```json
{
  "schema": 2,
  "about": "…",
  "usb": null,
  "wifi": {
    "commit": "abc1234", "fps": 117.0, "r_base_us": 3368,
    "stages": {
      "encode": { "n": 13900, "p50": 6.88, "p95": 8.16, "p99": 22.3, "p99_spread": 14.85 },
      "present": null
    },
    "runs": [
      { "date": "…", "commit": "abc1234", "seconds": 122.0, "fps": 117.1, "max_min_rtt_us": 3015,
        "mean_p_bytes": 14947.5,
        "guards": [ { "idle_minutes": 22.5, "on_ac": true, "cpu_load_pct": 5.0, "free_ram_gb": 7.0, "policy": { "bench_ok": true } } ],
        "setup": { "keys": { "windows_build": "10.0.26300", "android_version": "16", "wifi_band": "5 GHz" },
                   "info": { "windows_ubr": "…", "gpu_driver": "…", "android_fingerprint": "…", "wifi_frequency_mhz": "5180" } } }
    ]
  }
}
```

Per stage: p50, p95 and p99 are each the median of the five runs, n the smallest, `p99_spread`
the spread S (max − min) of the five p99s; a stage missing in any run is `null` and never gates.
Per transport: the median frame rate and R_base (the largest per-session min RTT of the runs).
Times are ms.

## A stream that fills the bitrate (`-Pattern gpu-noise`, #184)

`gpu-bars` needs about 14 Mbit/s. Until #184 the cap was 50, so every report was app-limited and a run
could not show what rate control does with a video or a game. At a cap of 15 (today's
default) or 25 it is not app-limited: rate control can act in `gpu-bars` runs too. `gpu-noise` draws the same way, at the same size and
rate: eight pictures uploaded once, one GPU copy per frame. The copy costs the same; encoding,
sending and decoding cost more, because there is more to encode. Each picture is noise of 16 grey levels around mid-grey, fixed by
the frame number, so every run shows the same pictures and no picture helps to predict the next. On
the tablet it looks like flickering grey.

**First, without a tablet** (PC idle; it needs the hardware encoder, which CI does not have):

```powershell
$env:FFMPEG_DIR = "$PWD\third_party\ffmpeg"; $env:VETRO_BENCH_HZ = 120
cargo +stable-x86_64-pc-windows-msvc test --release -p vetro-engine --test encoded -- --ignored --nocapture bench_host_stages
```

| `gpu-noise` row, last column | Meaning |
|---|---|
| About 40 to 60 Mbit/s | The pattern fills the 50 Mbit/s that this bench asks for. Go on to the tablet. |
| Under 25 | Still app-limited: it needs more grey levels (`noise_luma`). |
| Well over 60 | The encoder cannot get down to the target: it needs fewer. |

Whether the encoder can get this pattern down to the default cap of 15 Mbit/s is not measured.

**Then two tablet runs,** `-Pattern gpu-noise` with the PC idle and with it busy, on the same commit.
Read the rate control section:

| Not app-limited | Cuts, time under half of the cap | Meaning for #184 |
|---|---|---|
| Most reports, both runs | Many more in the busy run, and `transport` about the same | The fall is real: a busy PC lowers the bitrate with no queue on the link. |
| Most reports, both runs | About the same | It does not happen on a live stream; the numbers close #184. |
| Most reports, both runs | More, and `transport` grew too | Not decided: the link may have been congested. Repeat. |
| Few in the busy run | – | Not decided: too few frames were sent (at half the frame rate, frames sized for the full rate fill only half of the bitrate), so rate control held. |

`transport` starts when the whole frame is queued for sending, so the PC's delay before that is not in it. Cuts in
the idle run are the link's own: compare the two runs, never the busy one alone.

## Automatic motion (`-Pattern desktop -MoveWindow`, #103)

Five seconds after the tablet connects, the driver opens one window on the virtual monitor and
moves it for `-Seconds`: half the monitor's width and height, 600 and 400 pixels a second, bouncing
between the edges.

- **Which monitor:** the one whose adapter has the driver's hardware id (`Root\MttVDD`), as
  `vetro-display` finds it. None, more than one, or one that copies another monitor (Duplicate): a
  message, exit 3 and no window. Before every step the window checks that this monitor is still
  under it, at the same place and size; if not, it closes and the run stops with exit 3. When
  Windows itself moves windows (a monitor that goes away), this one stays where it is. If the
  layout changes while it is open, it can show for one step (under 10 ms) at its old coordinates.
- **What it never does:** take the focus, show a taskbar button, touch another window, send input,
  change a display setting. It is above the other windows of the virtual monitor, so a maximised
  program there does not hide it.
- **When it goes away:** after `-Seconds`, when the engine exits, on Ctrl+C or an error, and with
  the driver's process if that is killed (it is a thread of it).
- **The engine:** the driver also stops it on Ctrl+C or an error during the measurement. A driver
  that is killed cannot: its engine keeps running, so end `vetro-engine.exe` in Task Manager. The
  driver stops the engine by killing it, so after any run the virtual monitor stays on until the
  next engine start removes it (ADR-0021).
- **Pace:** a high-resolution waitable timer, at 1.25 steps per refresh: the timer and the monitor
  do not run in step, and one step per refresh would leave some refreshes with nothing new. The
  summary gives the CPU cost of the thread; the work of the desktop window manager is not in it.
- **Phases:** they start at the first frame the engine wrote after the first move. The window stops
  40 ms before the end of a moving phase and starts 40 ms late (the first one on time), so none of
  its moves counts as still; the frame rate while moving reads up to 0.8 % low for it.
- **Frames while still:** expect one per still phase, six in 120 s, not 0. The engine repeats the
  last picture once, 100 ms after it, in case its last datagram was lost (ARCHITECTURE §5.2). The
  summary names the expected number and subtracts nothing. More frames are forced keyframes or
  something else that changed there, such as the taskbar clock, each with its own repeat.
- **The PC's screen must be on and unlocked:** Windows composes no desktop otherwise. No frame after
  the first move stops the run with exit 3.
- **If the window itself did not move, the run is not usable** and stops with exit 3, without a
  summary: when Windows refuses a step or leaves the window elsewhere, when there were fewer moves
  than refreshes in the moving time, and when one pause inside the moving phases was longer than 1 s
  (a starved PC; the planned still phases do not count). It would otherwise read as a slow engine or
  a still screen. The log of a good run gives the longest pause and when it began.

## Cross-device transport probe (`-TransportProbe <n>`, ADR-0006)

ADR-0006 lets the video path leave QUIC if QUIC adds more than 1 ms at p99 over raw UDP. The probe
measures that on the real link: the PC sends the frames of the loopback bench (52 kB at 120 fps, the
same fragments and datagram size) and the tablet notes when each is complete.

- **Blocks:** 2 s of one transport, then 2 s of the other, in the order A B B A. The first pair is a
  warm-up and does not count. 60 s give 12 pairs, 91 s give 20, 120 s give 26.
- **Result:** per transport p50, p95, p99 and loss over all frames; and QUIC − UDP twice, over all
  frames together and as the median of the pairs' differences with an interval that holds the true
  median with at least 95 % confidence (sign test: no assumption on the distribution, pairs taken as
  independent).
- **Verdict**, from the interval of the p99 difference: **PASS** when all of it is at most 1 ms,
  **OVER LIMIT** when all of it is above, else **NOT DECIDED** (repeat with a longer probe). Like
  every figure of a run, it counts only when the run is not NOISY.
- **Stalls of QUIC alone** can sit in pairs that the median ignores. So the pairs in which QUIC is
  more than 1 ms worse are counted against those in which raw UDP is; when chance would give QUIC
  that many with a probability of at most 5 % (one-sided exact sign test: 5 to 0, 7 to 1), PASS
  becomes NOT DECIDED. Up to 4 to 0 it stays PASS, because that can be chance (6 %; one 2.3 s Wi-Fi
  episode alone spoils at most two pairs): read the two counts, which the summary always gives.
- **Short runs never PASS:** below 20 pairs this test cannot fire (with five bad pairs the interval
  is already over the limit), so four stalls in few pairs would go unseen. Such a run can be OVER
  LIMIT; otherwise it is NOT DECIDED. Use 91 s or more, better 120.
- **Lost frames** count in their pair as frames that never arrive, slower than any other. A block
  that loses more than 1 % of its frames therefore has an infinite p99 (`inf`), and its pair is one
  bad pair like any other: one Wi-Fi episode neither decides nor blocks the verdict, whatever it
  loses, while loss in many pairs does count. When both blocks of a pair lose that much, the pair
  is taken as the worst case at both ends of the interval, and in the stall test it counts against
  the transport that lost more. The per-transport lines and "all frames
  together" cover complete frames only, with the loss beside them.
- **INCOMPLETE**, whatever the numbers: the probe failed, a frame could not be sent (QUIC died), a
  planned pair has a block without a single frame, or there are fewer than six pairs.
- **Wi-Fi episodes** (#154, about every 65 s) fall in a few pairs, which cannot move the median, but
  they can decide "all frames together".
- **Clocks:** between blocks the PC does five NTP-style exchanges with the tablet, and the same fit
  as for the stages (`fit_clock`) puts both times on one clock and removes the drift. An error that
  stays is the same for both transports and cancels in the difference; the absolute times are off by
  up to half the round trip. The spread over each block's fastest frame would need no clocks, but
  it hides a cost that every QUIC frame pays, which is part of the question.
- **Direction and firewall:** the PC's firewall lets only the engine receive, and the probe neither
  adds nor works around a rule: the tablet listens and the PC starts both flows, so all that reaches
  the PC is answers. The PC is therefore the QUIC client, the opposite of the product. After the
  handshake QUIC is symmetric (same packets, encryption and acknowledgements), and the probe sends
  with the engine's own code, congestion controller and queue, and receives with the app's code and
  buffer sizes; only who dials is swapped.
- **Security:** the listener is part of the bench program (`crates/vetro-transport/examples`), never
  of the engine or the app; the QUIC hooks it needs are behind the `test-util` feature. It carries
  test bytes only, accepts one PC by its certificate (QUIC) or by a ping that holds the certificate's
  fingerprint (UDP), and ends with the probe, or by itself when nobody comes.
- **Not like the product:** no app is open, so nothing holds the low-latency Wi-Fi lock: absolute
  times can be higher than the `transport` stage. Keep the tablet's screen on. The rest of the run
  goes on after a probe that failed.

The raw lines are in `bench-probe.txt` in the run folder, without the tablet's serial number. The tablet's address, read with
`adb shell ip`, goes only to the probe.

## Limits

- The engine is killed at the end (no stop command before the tray IPC, M1-12); its writer flushes
  every 10 ms and a cut last line is skipped. Its drop count is written at the start and after
  each 10 ms poll in which it grew; the app sends its count every 100 ms when it changed, so drops
  in the last 100 ms of a run can go unseen.
- The app's count covers its telemetry queue and its decoder-event queue. A frame record the
  app's 16 in-flight slots overwrote (a frame not rendered 16 frames later) is not counted: it
  shows as a missing client record, which completeness covers above 2 %.
- The 98 % host frame-rate rule is provisional (ADR-0018). The 2026-12-20 runs on one commit ran
  at 110–118 fps (60 s runs faster than 120 s ones), so a 120 s run can be INCOMPLETE against a
  baseline with 60 s runs; baselines use 120 s runs only. The first baseline's PR may recalibrate
  the ratio once.
- USB tethering needs the tethering adapter on the Private profile (M1-14). The adapter is
  recognised by its driver's name (RNDIS, UsbNcm); a tablet whose driver is named otherwise needs
  adding to `$TetherDriver`.
- `total` stops at `OnFrameRendered`; glass-to-glass stays the camera method of §11.
