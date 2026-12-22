# Speed-up attempts (#131, goal 1)

**Status: provisional, work in progress.** Every number below was taken while the owner was using the PC or shortly after, with `bench_ok: false` from `tools/idle-guard.ps1`, at below-normal priority: all are **noisy** and must be repeated on the idle PC before any is quoted as final. Speed-ups are per stage, never end to end.

Machine: Galaxy Book2 Pro 360 (i7-1260P, Iris Xe), on AC, 2026-12-21/22. "Before" is the code on `main`. FEC figures are medians of 7 repetitions with hot caches, 1178-byte shards (`cargo run --release -p vetro-protocol --example fec_attempts`). A cell without a spread means that it still has to be recorded.

## 1. FEC recovery

| Hypothesis | Change | Shape | Before | After | Verdict |
|---|---|---|---|---|---|
| The decoder spends its time on a 65 536-point transform that depends only on the loss pattern | same transform over only the positions in use | 85+9, 1 / 8 missing | 257.6 / 245.6 µs | 63.5 / 72.9 µs | kept for many losses |
| One or two lost shards need no transform | direct sum over the received shards | 85+9, 1 / 2 missing | 257.6 / 247.7 µs | 7.4 / 13.7 µs | kept |
| A few lost shards: re-encode, then solve on the parity | syndrome method | 85+9, 5 / 8 missing | 251.6 / 245.6 µs | 18.6 / 22.0 µs | kept |
| the same, 1 MB frame | methods chosen by loss count | 849+85, 1 / 5 / 42 / 85 missing | 2122 / 2044 / 2440 / 1947 µs | 173 / 512 / 1417 / 1742 µs | kept |
| the same, largest frame | methods chosen by loss count | 6866+255, 1 / 85 / 255 missing | 28 040 / 20 215 / 21 345 µs | 2761 / 6999 / 23 010 µs | kept; no gain at 255 |
| A GF(2⁸) Cauchy code is faster | new code, **changes the wire format** | 85+9, 1 / 8 missing | 257.6 / 245.6 µs | 4.1 / 18.2 µs | dropped: little better than the wire-compatible methods, and above 256 shards its interleaved blocks failed to recover a loss of 85 of 849 that today's code recovers |

The kept methods (`vetro_protocol::fec`) produce the same parity and recover the same bytes as `reed-solomon-simd`: every loss pattern of every shape up to 10 shards, and by proptest above that. They are **not used by the reassembler yet**: that change waits for PR #82, which edits the same file. The method thresholds changed after these runs and have not been measured.

## 2. FEC encode

| Hypothesis | Change | Shape | Before | After | Verdict |
|---|---|---|---|---|---|
| Working one block at a time keeps the data in cache | streamed encoder, same bytes | 85+9 / 849+85 / 6866+255 | 17.8 / 533 / 6484 µs | 16.4 / 486 / 6064 µs | provisional: 6–9 %, may be noise |
| GFNI instructions double the speed | streamed encoder with GFNI | 85+9 | 17.8 µs | 9.0 µs | dropped: saves under 10 µs, needs `unsafe`, x86 only |

## 3. Copies and send order

| Hypothesis | Change | Before | After | Verdict |
|---|---|---|---|---|
| Writing datagrams straight into the send buffer saves a copy | one copy into a zeroed `BytesMut` (`copy_bench`, 7 repetitions) | 100 KB: 7.1 µs (7.1–7.8); 1 MB: 150.5 µs (146.3–167.4) | 6.3 µs (6.2–7.3); 93.6 µs (89.2–123.6) | bench only: under 1 µs at 100 KB; not adopted |
| Data can leave while the parity is computed | `Fragmenter::data`, then `Fragmenter::parity` | not measured | not measured | open. In the code; `VETRO_PARITY_FIRST` restores the old order for the A/B and must go before merge |

## 4. Encode tail

This is the largest real lever: HIL encode p99 is 20–34 ms against a p50 of about 7 ms. All of it was measured with `encode_tail` (branch `m1/131-encode-tail`): the encoder alone with the `gpu-bars` pattern, 2960 × 1848 at 120 Hz, variants taking turns inside one run. No administrator rights are needed for any reading: GPU clock from `D3DKMTQueryAdapterInfo`, package power from Windows' energy meter (RAPL), idle states from the *Processor Information* counters.

With the PC idle the bench reproduces what HIL shows (2026-12-22 05:57–05:59, CPU 2 %): p50 6.6–7.7 ms, p99 24–28 ms, 6–12 % of frames over 12 ms, 107–116 fps. The iGPU clock reads 0 (parked) on most frames and averages 130–320 MHz of 1400. Reading the clock changes nothing (`no-clock` below).

### One change at a time

4 turns of 12 s each, 06:00–06:08, idle-guard `bench_ok: true` at the start. Median of the turns (lowest–highest):

| Variant | fps | p50 ms | p99 ms | over 12 ms | iGPU MHz | Verdict |
|---|---|---|---|---|---|---|
| base | 112.0 | 7.2 | 26.8 (25.1–28.4) | 9.6 % (8.3–12.3) | 276 | |
| no-clock (control) | 112.8 | 7.1 | 28.9 (24.9–30.4) | 9.9 % (8.1–12.1) | – | |
| process power throttling off | 110.1 | 7.4 | 32.3 (25.5–33.3) | 10.3 % (6.1–11.7) | 196 | dropped |
| GPU thread priority 7 | 113.4 | 7.2 | 23.8 (20.1–30.2) | 8.6 % (3.4–12.0) | 270 | dropped |
| MMCSS on the encode thread | 111.4 | 7.2 | 26.8 (21.1–29.6) | 11.1 % (4.8–12.7) | 179 | no effect here (the engine has it already) |
| a small GPU copy every ms | 112.5 | 6.6 | 28.3 (13.9–29.7) | 9.2 % (1.4–12.3) | 664 | dropped: clock doubled, tail the same |
| a CPU wake-up every 0.5 ms | 111.3 | 6.4 | 28.7 (23.7–31.0) | 11.5 % (7.5–11.9) | 179 | dropped |
| **one CPU thread spinning** | 118.9 | 6.8 | 18.3 (14.2–19.4) | 7.0 % (1.5–7.6) | 367 | followed up below |
| `low_power=0` | 78.1 | 12.0 | 25.8 (23.3–25.8) | 50.8 % (30.6–60.3) | 1322 | **rejected**: cannot reach 120 fps |
| `async_depth=2` | – | – | – | – | – | **rejected**: the encoder holds one frame back (the first call returns no packet), so every frame arrives one interval (8.3 ms) later, more than a normal encode takes |

The lowest p99 of the GPU priority and GPU copy rows come from turns in which other programs held the CPU at about 20 %. Outside load has the same effect as the spinning thread. That is a likely source of HIL's rare "fast state", but it was not checked in HIL.

### Which kind of spinning

6 rounds of 10 s turns, base and spin in ABBA order (12 turns each), 06:26–06:34, below-normal priority. These are the 3 rounds in which the base turns had CPU ≤ 5 %; over all 6 rounds the order is the same. Median (lowest–highest):

| Variant | turns | fps | p50 ms | p99 ms | over 12 ms | package W | time in deepest idle state |
|---|---|---|---|---|---|---|---|
| base | 6 | 115.8 | 7.4 | 20.4 (19.9–21.6) | 10.2 % (9.5–10.7) | 13.2 | 96.1 % |
| spin | 6 | 119.1 | 6.8 | 16.4 (15.8–19.1) | 7.2 % (3.9–10.3) | 23.5 | 87.2 % |
| spin, EcoQoS | 3 | 120.0 | 7.1 | 9.4 (8.3–9.5) | 0.1 % (0.0–0.1) | 17.8 | 90.9 % |
| **`vetro_encode::awake`** (EcoQoS, as built) | 3 | 120.0 | 7.1 | **10.1** (9.7–10.5) | **0.1 %** (0.0–0.2) | 18.8 | 89.8 % |
| spin pinned to the efficiency cores | 3 | 119.6 | 6.8 | 14.2 (14.1–15.3) | 1.8 % (1.5–2.0) | 18.2 | 90.6 % |
| spin, EcoQoS, pinned to the performance cores | 3 | 119.4 | 7.0 | 13.2 (13.1–13.2) | 2.6 % (2.5–3.0) | 23.8 | 87.1 % |

Cheaper forms, one clean turn each before the run was stopped (06:10–06:12, **not repeated**; base p99 25.5 and 29.4 ms, 12.8–13.8 W):

| Variant | p99 ms | over 12 ms | package W |
|---|---|---|---|
| `tpause`, EcoQoS | 8.2 | 0.1 % | 16.0 |
| `tpause`, EcoQoS, only during the encode call | 11.5 | 0.3 % | 19.2 |
| spin, EcoQoS, only during the encode call | 11.4 | 0.2 % | 20.4 |
| spin, EcoQoS, only from 4 ms into the call | 17.7 | 2.7 % | 14.2 |
| spin, only from 4 ms into the call | 19.8 | 10.0 % | 15.9 |

- **Kept:** `vetro_encode::awake`, in its own PR from `m1/131-keep-awake`. In this bench, encode p99 is 2.0× lower and p50 is unchanged. HIL has not confirmed it yet.
- **Cost:** 5.6 W of package power while frames flow, about one of the 16 logical processors. It is off on battery and on a still screen.
- **Not built:** polling for the bitstream on the encode thread. FFmpeg waits for QSV inside `avcodec_send_frame`, so that needs a patched FFmpeg. `tpause` drew less in its single turn, but it is x86-only assembly and needs a repeat first.

### What the cause is, and is not

- **Not simply "the CPU sleeps":** idle time does not rank the variants. The plain spin leaves the CPU less idle than the EcoQoS spin (87 % against 91 % in the deepest state) and has 70 times as many slow frames.
- **Not the parked GPU clock:** a frame that starts with the GPU parked is as likely to be slow as one that does not (9.9 % against 9.2 %, and 10.4 % against 10.8 %, in the two clean base turns).
- **Not Windows' 15.625 ms timer tick:** in the three HIL runs tested, slow frames sit on it no more than chance would put them (R 0.04–0.06, chance about 0.03).
- **Not established:** why EcoQoS helps more than the same thread at normal quality of service. Slow frames in the HIL recordings of 20–21 December also follow a 15.00 ms cycle (R 0.10–0.42 in nearly all runs) whose source is unknown.

## Still open

Idle-PC repeats (hot and cold caches), the send-order A/B, the reassembler change after #82, the source of the 15 ms cycle, the best total from the kept changes, and what 100× would need.

Gates so far: `cargo test --release -p vetro-protocol` passes. Clippy still fails in the two bench examples (`fec_attempts.rs`, `copy_bench.rs`). Workspace tests, `cargo deny check`, the Android build and an aarch64 run have not been done.
