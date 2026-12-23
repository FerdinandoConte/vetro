# Latency floors per stage (#131, goal 1)

The owner asked for "100× faster". This page compares each stage with its physical or hardware floor, so the remaining room is a number, not a hope. Every figure links to a measurement. "Not measured" means not measured. The few estimates are labelled **estimate** and say what they rest on.

Reference setup (ARCHITECTURE §4): Galaxy Book2 Pro 360 (i7-1260P, Iris Xe) → Galaxy Tab S8 Ultra (Snapdragon 8 Gen 1), 2960 × 1848 at 120 Hz, HEVC, `gpu-bars` pattern.

## Short answer

- **100× end to end is impossible.** Today total p50 is 18.0 ms on USB and 19.4–20.8 ms on Wi-Fi. 100× would be 0.18–0.21 ms. That is less than one frame interval at 120 Hz (8.33 ms) and less than the hardware encoder alone, which spends 7–8 ms per frame waiting for the GPU's fixed-function unit (R9 below).
- **The software stages are already at about 1 % of the total.** On USB at p50, send, client_queue and present add up to 0.12–0.20 ms [H-USB] (Wi-Fi `present` is not measured in H-WIFI-Q), and the CPU work of fragmenting and reassembling is 2–5 µs per 100 KB frame without loss. Making all of it infinitely fast would save about 1 % of the total (0.7–1.1 % of 18.0 ms). This leaves out transport, whose software share is not measured.
- **Reachable totals.** If you add up the per-stage floors below, the result is about **14–16.5 ms p50 on USB** and **15–17.5 ms p50 on Wi-Fi**: 1.1–1.4× better than today. The low ends (14 and 15 ms, and so 1.4×) are an **estimate**: they use the decode floor of 5.5 ms, which comes from a throughput spec, not from a per-frame latency measurement. With today's measured decode the floors are 16.5 and 17.5 ms (1.1×). These sums use the encoder's normal p50; in the 4 fast runs (*encode* row) it was about 1.6 ms lower. The large lever is the **p99 tail**. Encode p99 − p50 is 20–22 ms of the 22–25 ms gap between total p99 and p50 on USB. Subtracting that excess from total p99 gives roughly 20–23 ms instead of 40–43 ms, about 2×. Percentiles do not subtract exactly, so this is arithmetic on measured numbers, not a measurement. That tail is in the encoder; what was tried on it, and the one change that shortens it in a bench, is in [`attempts.md`](attempts.md).
- Glass-to-glass adds the tablet's vsync wait (4.2 ms on average at 120 Hz) and scan-out. HIL does not see them (ARCHITECTURE §17 R12).

## Evidence used

| Ref | What | Where |
|---|---|---|
| H-USB | Five valid USB HIL runs, `d66165c`, 2026-12-21, quiet PC | [#14 lead comment](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7907778640), run 90 in full: [#14](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7907360057), runs 92–95 in full: [#14](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7922271673) |
| H-WIFI | Wi-Fi HIL before/after, main `d66165c` and #124, 2026-12-21, quiet PC, 5 GHz | [#124 lead comment](https://github.com/FerdinandoConte/vetro/pull/124#issuecomment-7909585493) |
| H-WIFI-Q | Wi-Fi HIL runs with the queueing breakdown, 2026-12-20 | [16:03](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7888981504), [18:02](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7890814364) |
| R9 | `encode_bench`, encoder alone, wall time vs CPU time inside the call (on battery: noisy) | [PR #41](https://github.com/FerdinandoConte/vetro/pull/41), ARCHITECTURE §17 R9 |
| CAP | DDA capture live on the virtual monitor (PC not idle) | ARCHITECTURE §5.2 *Timing*, M1-9 status row |
| FB | `fec_bench`, 12 runs of main `c460e66` and 12 of PR #151, 2026-12-22, PC idle (`bench_ok: true` in 21 of the 24) | this page, below |
| TAIL | `encode_tail`, encoder alone, 12 turns with and 12 without the keep-awake thread, 2026-12-22, PC idle | [`attempts.md`](attempts.md), section 4 |
| LB | `loopback_bench`, 2400 frames × 52 000 B, `1ef0a4f`, same conditions (**noisy**) | this page, below |
| SETUP | `loopback_bench` setup line (added in this PR), five runs of 120 frames (CPU up to 93 %: **noisy**) | this page, below |
| ALLOC | `crates/vetro-protocol/tests/steady_state_alloc.rs` (added in this PR) | `cargo test -p vetro-protocol --test steady_state_alloc` |

HIL `total` runs from capture to the client's release of the frame to the display surface. It is a lower bound of glass-to-glass (§6.2 *Render time*).

## Per stage

| Stage | Today p50 / p99 (ms) | Floor and why | Gap; what software can still win |
|---|---|---|---|
| capture | HIL 0.00 / 0.00 (`gpu-bars` paints on the GPU, so no DDA runs and this stage is empty by construction). Real desktop: 0.39 / 0.65 [CAP] | A GPU blit of 5.5 Mpx BGRA → NV12 plus one copy. The DWM composition wait comes before it and is excluded (§4). No separate floor measurement exists | ≤ 0.4 ms in all at p50. The blit is GPU time, not CPU work in our code. No software lever measured |
| encode | USB 6.83–7.14 / 26.6–28.9 [H-USB]; Wi-Fi 5.5–6.8 / 21–27 [H-WIFI-Q] | VDENC hardware. The encoder alone at native size runs at most 108 fps back to back, wall p50 7.96 ms; the CPU time inside the call is 0.05–0.25 ms per frame (1 % of the wall time) [R9]. At 1280 × 720 it takes 2.2 ms, so time scales with pixels | **p50: the floor is not known.** Removing every CPU cycle of ours would save ≤ 0.25 ms. But 4 of the saved HIL runs had a p50 of 5.1–5.3 ms with the same settings ([#131](https://github.com/FerdinandoConte/vetro/issues/131#issuecomment-7937442120)), about 1.6 ms below normal, so the hardware can be faster than it usually is. What puts it in that state is not known. **p99:** the tail is 3.8–4.7× p50. `encode_bench` back to back with no engine around it still shows p99 22.6 ms [R9], so most of the tail is not our code. One thread that keeps the CPU awake lowers the encoder-only p99 from 20.4 to 9.1 ms with the same p50 [TAIL] (PR #150, off by default, +3.9 W); HIL over Wi-Fi: 19.8–20.2 → 9.3–9.7 ms ([6 runs](https://github.com/FerdinandoConte/vetro/pull/150#issuecomment-7940015404)) |
| send | USB 0.03–0.11 / 0.58–0.73 [H-USB]; Wi-Fi 0.03 / 0.48–0.49 [H-WIFI-Q] | CPU: fragmenting 100 KB with no parity takes 1.9–3.4 µs, about one memcpy [FB]. With 10 % parity: 16–25 µs at 100 KB and 0.29–0.37 ms at 1 MB (Reed–Solomon encode) [FB] | p50: 0.03–0.11 ms above the CPU floor, at most 0.6 % of the total. The p99 of 0.5–0.7 ms comes from the session loop's scheduling and from FEC encode of large frames. The loop is #130's file, so it is left alone here |
| transport | USB 2.45–2.66 / 4.98–5.77 [H-USB]; Wi-Fi 5.07–5.88 / 10.5–12.4 [H-WIFI] | USB: the fastest frame of run 90 took about 0.97 ms (transport p50 2.66 − queueing p50 1.69) [H-USB, run 90]. Wi-Fi: the fastest frame took 1.9–2.2 ms (4.78 − 2.61, 5.08 − 3.20) [H-WIFI-Q]; PC → access point → tablet is two radio hops. The QUIC stack's own CPU cost on the PC, against raw UDP with the same fragments: +0.16 to +0.23 ms p50 [LB]; on the tablet QUIC is not slower (HIL ADR-0006 check: −1.94 / −2.14 ms) | USB: 1.7 ms p50 and 4.0 ms p99 above the fastest frame. These figures are independent of the clock offset (same session, same offset). Wi-Fi: 2.6–3.2 ms p50. How much of it is software (wake-ups on either side, quinn) and how much is link batching (USB NCM/RNDIS aggregation, Wi-Fi channel access) **is not measured**. Splitting it needs a cross-device probe or a profile (see *What is needed*). At most 2.7× (USB) or 2.6× (Wi-Fi) if all of it were software. Replacing QUIC would win ≤ 0.23 ms |
| client_queue | 0.00 / 0.00–0.01 [H-USB, H-WIFI-Q] | 0 | None |
| decode | USB 8.00–8.06 / 11.7–12.9 [H-USB]; Wi-Fi 7.2–7.4 / 11.1–12.2 [H-WIFI-Q] | Hardware decoder (`c2.qti.hevc.decoder`). The only floor available is a throughput spec: "4K HDR up to 120 fps" playback, about 1.0 Gpx/s, or about 5.5 ms per 5.5 Mpx frame. That is a throughput figure, so as a per-frame latency floor it is an **estimate**, not a bound. It is a third-party listing ([Android Authority](https://androidauthority.com/qualcomm-snapdragon-8-gen-1-3063350)); Qualcomm's [product brief](https://www.qualcomm.com/documents/snapdragon-8-gen-1-mobile-platform-product-brief) states capture rates only. **Not measured on the device in isolation** | ≤ 1.5× (**estimate**, against the throughput figure). Every low-latency key is already set (§6.2 *Decoder input*). No further software lever is known |
| present | USB 0.09 / 0.85–1.07 [H-USB]; Wi-Fi not measured (n = 0 in H-WIFI-Q) | The measured part is a hand-off to the release thread. The vsync wait (avg 4.2 ms) is **not measured** (R12) | None in the measured part |
| FEC recovery (client, per recovered frame) | On the PC, `fec_bench`, 12 runs, idle: 22 µs per 100 KB frame at 5 % loss and 41 µs at 16.7 %; 0.51 and 1.49 ms per 1 MB frame. Before #131's `vetro_protocol::fec`: 198, 201 µs, 1.00 and 1.66 ms. With no loss: 3 µs and 0.07 ms | The library's decoder transformed all 65 536 field elements on every decode. The new one works over the positions of the frame only, with the same code on the wire | Up to 8.9× per recovered frame, no change for frames without loss. Rare today (loss before FEC 0.0 ‰ in every HIL run linked above), so no effect on HIL percentiles is expected. Not measured on the tablet |
| engine startup | **Not measured.** The part we know: `warm_up_fec` 4.9–6.0 ms, once per process [FB, main] | – | Measure first (see *What is needed*) |
| session setup | Loopback, PC: two identities 0.95–2.1 ms; bind + QUIC/TLS handshake + `Hello` exchange 10.1–18.3 ms [SETUP]. Virtual monitor creation and encoder open: **not measured** | Network: TLS 1.3 needs 1 RTT, `Hello` needs one more. That is about 4–6 ms on the real links (min RTT 2.0–3.0 ms [H-USB, H-WIFI-Q]). On loopback the RTT is about 0, so the 10–18 ms is CPU and scheduling | Up to about 10× on loopback, but the time is not split into parts yet and it is paid once per connection, not per frame. A profile comes first |

### Allocation on the hot path

ARCHITECTURE §10 says that steady-state fragmenting and reassembly allocate nothing. `steady_state_fragmenting_and_reassembly_allocate_nothing` now checks this with a counting global allocator. After 8 warm-up frames per case, 20 frames each of: 100 KB without parity, with 10 % parity unused, with 10 % parity and 5 % loss (Reed–Solomon recovery), and 1 MB with 25 % parity and 16.7 % loss make **0 allocations**. The test fails when one allocation per frame is inserted (checked by hand: "50 allocations in 50 frames" with the earlier frame count). The host's `send_frame` (`BytesMut` reuse) and the client's quinn path are not covered: they need a live connection.

## Raw bench output (i7-1260P)

`fec_bench`, 2026-12-22 07:38–07:41, PC idle, CPU 0–29 %, 12 runs each in A B B A order, 500 frames per run. µs per frame, median (lowest–highest). Fragmenting is the same code in both and is shown for main; the reassembler is main's and PR #151's:

| frame | fec | loss | fragment | reassemble, main | reassemble, PR #151 |
|---|---|---|---|---|---|
| 100 000 B | 0 % | 0 % | 2.1 (1.9–3.4) | 3.0 (2.8–4.4) | 2.9 (2.7–4.5) |
| 100 000 B | 10 % | 0 % | 19.8 (16.7–25.1) | 3.4 (2.9–5.0) | 3.2 (2.8–8.1) |
| 100 000 B | 10 % | 5 % | 16.4 (15.7–23.2) | 198.2 (187.7–220.8) | 22.2 (19.3–37.2) |
| 100 000 B | 25 % | 16.7 % | 20.3 (19.5–24.0) | 201.3 (194.2–223.6) | 41.4 (36.3–52.1) |
| 1 000 000 B | 0 % | 0 % | 48.1 (45.0–65.0) | 68.4 (52.4–101.6) | 69.7 (51.2–93.1) |
| 1 000 000 B | 10 % | 0 % | 312.8 (288.6–354.8) | 66.8 (59.3–85.6) | 63.5 (53.4–89.3) |
| 1 000 000 B | 10 % | 5 % | 314.9 (288.6–365.1) | 1004.5 (880.6–1124.5) | 506.2 (481.2–579.2) |
| 1 000 000 B | 25 % | 16.7 % | 407.8 (376.2–464.4) | 1660.5 (1512.5–1829.0) | 1489.1 (1395.5–1743.8) |

`warm_up_fec` on main: 4964 µs (4853–5992). With `cold` (2026-12-21, noisy) the first recovery took 12 076 µs, because the tables are built on the frame path (#77).

`loopback_bench`, 2026-12-21, `1ef0a4f`, owner active (**noisy**):

`loopback_bench 2400 52000 {0,10}` (µs, send_frame called → frame complete):

| fec | mode | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| 0 % | quic | 455 | 1596 | 4917 | 28691 |
| 0 % | udp | 297 | 1609 | 4931 | 99437 |
| 10 % | quic | 552 | 3327 | 7126 | 20830 |
| 10 % | udp | 322 | 1402 | 5479 | 23177 |

The p99 values are the busy machine (UDP's are the same size), so only the p50 difference is read here.

Setup line, five runs: identities 1430 / 1079 / 973 / 947 / 2119 µs; bind + handshake + hello 17 437 / 15 051 / 10 130 / 12 614 / 18 296 µs.

Rerun the `loopback_bench` ones when `tools/idle-guard.ps1` says `bench_ok`, and replace the tables with those numbers:

```text
cargo run --release -p vetro-protocol --example fec_bench
cargo run --release -p vetro-protocol --example fec_bench -- cold
cargo run --release -p vetro-transport --features test-util --example loopback_bench -- 2400 52000 0
cargo run --release -p vetro-transport --features test-util --example loopback_bench -- 2400 52000 10
```

## Candidates checked and not changed

The attempts with their numbers are in [`attempts.md`](attempts.md). In short:

- **Second copy in `send_frame`**: removing it saves 0.2 µs per 100 KB frame.
- **Sending data fragments before the parity is computed:** built and measured with `loopback_bench`: no gain at 52 KB, 2 % at 400 KB with overlapping ranges.
- **client_queue:** already 0.00–0.01 ms.
- **Allocations:** none in steady state (ALLOC above).
- **Startup:** not measured end to end. `warm_up_fec` runs once per process. Moving the client's warm-up off the `Configure` path would win at most its own 4.9–6.0 ms (PC figure), once per app process. That is not worth a change before the whole setup has been measured.

## What is needed next (lead / owner)

1. **Encode p99** (largest lever, about 2× on total p99): the owner's decision on the default of PR #150. On Wi-Fi the slow stretches of #154 then set total p99.
2. **Transport queueing (USB 1.7 ms, Wi-Fi 2.6–3.2 ms p50 above the fastest frame):** a profile of the PC send side and of the tablet receive side. Neither `cargo flamegraph` nor `xperf` is installed. `wpr` is part of Windows but needs administrator rights for CPU sampling. Installing a profiler is the owner's step, for example `cargo install flamegraph` (it uses DTrace or `blondie` on Windows, and needs an elevated shell to sample).
3. **Session setup and engine startup:** time the engine from process start to "listening" and from `Configure` to first frame sent (the virtual monitor and encoder open). This needs the engine running, which this task did not do.
4. **FEC recovery on the tablet:** the PC figures above are measured; the tablet's CPU is not. That needs `fec_bench` cross-compiled and run with adb (HIL session).
