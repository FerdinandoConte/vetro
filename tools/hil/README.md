# HIL harness (`tools/hil/`)

One hardware-in-the-loop run: the real engine on this PC streams the GPU test pattern to the real
tablet, and the run's telemetry becomes per-stage p50/p95/p99, a performance gate against
[`bench/baseline.json`](../../bench/baseline.json) and a Markdown summary posted to the milestone's
tracking issue. Rules: [ARCHITECTURE §11](../../ARCHITECTURE.md#11-telemetry-and-measurement),
[ADR-0012](../../docs/adr/0012-latency-slo-measurement.md).

- `run-hil.ps1`: the driver (build, install, wait for an idle PC, benches, engine session, post).
- `vetro-hil` (this crate): reads the files and writes the summary. Unit- and property-tested,
  no device needed: `cargo test -p vetro-hil`.

## How to run

From the repository root, on the latest `main`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File tools\hil\run-hil.ps1 -Transport wifi -Issue 14
```

| Parameter | Meaning |
|---|---|
| `-Transport usb\|wifi` | Which link the tablet uses; picks the baseline and the §4 budgets. Required. |
| `-Issue <n>` | Tracking issue to comment on (M1: 14). Required unless `-NoPost`. |
| `-NoPost` | Write the summary locally only. |
| `-Seconds <n>` | Measured time after the tablet connects (default 60; the first 2 s are warm-up). |
| `-Pattern gpu-bars\|scripted\|desktop` | Engine test pattern (default `gpu-bars`, always moving). `scripted`: moving 10 s, then still 10 s (no frames, as a still desktop), repeated from the session's first frame; adds the per-phase section. Use it with `-Seconds 120` (six motion starts). `desktop` (M1-9): no pattern, the engine creates the virtual monitor and streams its real desktop, so frames come only while something on it moves (play a video or drag a window there); never gated. |
| `-WaitIdleMinutes <n>` | How long to wait for `bench_ok` before measuring anyway as NOISY (default 30). |
| `-Bind <ip:port>` | Engine address. Wi-Fi: optional. USB: must be the tethering adapter's IPv4; left out, the driver finds it and uses port 47800. |
| `-SkipBuild` | Use the binaries already in `target/`. |
| `-UpdateBaseline` | Write this run's percentiles into `bench/baseline.json` (valid `gpu-bars` runs only); merge by PR. |
| `-SelfTest` | Check the toolchain and USB tethering logic, then print what a run would pick on this PC. No tablet, no build; CI runs it. |

Exit code: 0 done (gate passed, noisy, or no baseline yet), 10 performance gate failed,
2 wrong parameters (1 if PowerShell rejects one itself), 3 setup, device or run problem (the
message, in Italian, says what to do).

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
   install fails once: `adb uninstall dev.vetro.app` (this forgets the tablet's pairings).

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
   field; it is valid 5 minutes). Leave the tablet on the stream until the command ends.

Close any running `vetro-engine` (or the tray's engine) first: the run starts its own on port
47800 and the tray pipe.

Unattended nightly runs are not possible yet: the engine remembers pairings since M1-12 part A,
but the app does not reconnect to a paired PC without a tap, so every run needs the Pair tap.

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

Client times are put on the host clock offline: a line through the low-RTT clock samples, so drift
is corrected; its error is at most min RTT / 2. The summary also reports:
- **clock sync**: drift (ppm) and the error of the client's live estimate (minimum-RTT sample of
  the last 8, up to 8 s old) against the fit, versus the < 0.5 ms USB target;
- **queueing**: transport minus its fastest frame, an upper bound of the host send-queue delay;
- **keyframes** (after the warm-up, so not the opening IDR): per minute, bitrate changes per minute (each one an IDR on QSV), keyframe size,
  transport of keyframes versus other frames;
- **rate control**: cap, settled bitrate (median of the second half) against the cap and against
  the highest rate the client reported receiving, cuts, loss;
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
- **ADR-0006 exit check**: `loopback_bench` (`crates/vetro-transport/examples`) runs QUIC and then
  raw UDP with the same fragments on the PC and, cross-compiled, on the tablet; the sum of the two
  p99 differences must be ≤ 1 ms. Each loopback pays send and receive on one device, so the sum
  over-counts the real path: over the limit means a cross-device probe comes before the exit plan.

**Gate** (ADR-0012): a stage fails when its p99 is worse than the baseline's by more than 10 % or by
more than 1 ms; a stage with a baseline that has no value in this run fails too. Stages whose
baseline is `null` are not gated. A run where either idle-guard check (before the benches, after
the session) is not `bench_ok` is **NOISY**: the summary says so, nothing is gated, exit code 0.
Both checks run `idle-guard.ps1 -CpuSeconds 5`: CPU load is the mean of 5 one-second readings. The
end check first waits for the engine to exit and settles 5 s, then takes the mean over 5 s, so the
engine's teardown cannot mark a quiet run NOISY (#115). With no CPU reading at all the guard prints
`cpu_load_pct` -1 and `bench_ok` false. The
summary's commit gets `-dirty` only when a tracked file is changed; untracked files do not count.

## Files

Each run writes `bench/hil/raw/<time>/` (git-ignored): `guard-start.json`, `guard-end.json`,
`bench-pc.txt`, `bench-tablet.txt`, `telemetry.jsonl`, `engine.log`, `summary.md`, and `rustc.txt`
(`rustc -vV` of the toolchain that built the run; not written with `-SkipBuild`). The pairing
code is passed to adb in memory and is never written. The summary holds numbers, the tablet model
and the commit only.

`bench/baseline.json`, schema 1:

```json
{
  "schema": 1,
  "usb":  { "run": { "date": "…", "commit": "…" }, "stages": { "encode": { "n": 7000, "p50": 3.1, "p95": 4.0, "p99": 4.6 }, "decode": null } },
  "wifi": { "run": null, "stages": { "encode": null } }
}
```

Times are ms. `null` means unmeasured and never gates.

## Limits

- The engine is killed at the end (no stop command before the tray IPC, M1-12); its writer flushes
  every 10 ms and a cut last line is skipped.
- USB tethering needs the tethering adapter on the Private profile (M1-14). The adapter is
  recognised by its driver's name (RNDIS, UsbNcm); a tablet whose driver is named otherwise needs
  adding to `$TetherDriver`.
- `total` stops at `OnFrameRendered`; glass-to-glass stays the camera method of §11.
