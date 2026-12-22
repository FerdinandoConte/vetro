# Speed-up attempts (#131, goal 1)

What was tried to make each software stage faster, with its numbers, whether it was kept or not. A speed-up here is always of **one stage**, never end to end; [the last section](#what-the-kept-changes-add-up-to) says what they add up to.

Machine: Galaxy Book2 Pro 360 (i7-1260P, Iris Xe), on AC, 2026-12-22 05:57–07:10, PC idle unless a table says otherwise (`tools/idle-guard.ps1`). Values are medians (lowest–highest). The tablet's CPU was not measured. The benches `fec_attempts` and `copy_bench`, with the rejected code and the raw output behind sections 1 to 4, are on the branch [`m1/131-fec-bench`](https://github.com/FerdinandoConte/vetro/tree/m1/131-fec-bench), which is not for merge.

| Attempt | Stage alone, before → after | Verdict |
|---|---|---|
| Rebuild lost fragments over the frame's own positions | 100 KB frame, 5 % loss: 198 → 22 µs | **kept**, PR #151 |
| Keep-awake thread during QSV encode | encode p99 20.4 → 9.1 ms, p50 unchanged, +3.9 W; HIL confirms the p99, with p50 0.2–0.3 ms worse | **kept, off by default**, PR #150 |
| Streamed FEC encoder | 100 KB: 19.4 → 17.9 µs; 1 MB: 262 → 280 µs | dropped |
| GFNI instructions for FEC encode | 100 KB: 19.4 → 9.9 µs | dropped |
| Another code (GF(2⁸)) for FEC | 100 KB, 8 missing: 20 → 27 µs | dropped |
| Send the data before computing the parity | 400 KB frame: 1.30 → 1.27 ms | dropped |
| One copy less when sending | 100 KB: 4.1 → 3.9 µs | dropped |
| Seven other encoder settings and helpers | no gain, or worse | dropped, section 4 |

## 1. FEC recovery

`fec_attempts` ([raw output](https://github.com/FerdinandoConte/vetro/blob/m1/131-fec-bench/docs/performance/raw/fec_attempts-hot-2026-12-22.txt)), 06:53, CPU 2 % at the start, `bench_ok: true`, 7 repetitions, 1178-byte shards, hot caches. "Before" is `reed-solomon-simd`'s decoder. Times in µs; "85+9" is data + parity shards.

| Hypothesis | Change | Shape, missing | Before | After | Verdict |
|---|---|---|---|---|---|
| The time goes into a 65 536-point transform that depends only on the loss pattern | the same decoder, that transform only over the positions in use | 85+9, 8 | 208.9 (195.0–214.8) | 64.3 (59.7–173.5) | kept for many losses |
| | | 849+85, 85 | 929.7 (831.1–1028.0) | 782.0 (757.1–1055.0) | kept; the ranges overlap |
| One or two lost shards need no transform | direct sum over the received shards | 26+2, 1 | 151.4 (141.6–159.3) | 2.0 (1.8–2.2) | kept |
| | | 85+9, 1 | 215.3 (199.1–230.1) | 7.0 (6.8–8.2) | kept |
| | | 849+85, 1 | 1024.6 (868.3–2167.8) | 84.9 (70.2–107.8) | kept |
| For a few more, encode again and solve on the parity | syndrome method | 85+9, 5 | 216.5 (209.9–223.5) | 21.0 (17.0–22.7) | kept |
| | | 849+85, 42 | 870.5 (814.3–1153.4) | 433.7 (404.0–465.9) | kept |
| | | 6866+255, 85 | 12 073 (11 580–12 475) | 4460 (4335–4528) | kept |
| The same at the parity limit | any of the three | 6866+255, 255 | 12 479 (12 064–13 574) | 12 366 (11 658–12 958) | no gain |
| A GF(2⁸) Cauchy code is faster | new code, **changes the wire format** | 85+9, 1 / 8 | 7.2 / 20.3 (kept methods) | 4.8 / 26.8 | dropped: at a normal frame it is not better than the kept methods. With few shards missing it is much faster on large frames (up to 32×), but above 256 shards its interleaved blocks cannot recover a loss of 85 of 849 that today's code recovers |

The three methods are `vetro_protocol::fec`. The syndrome method is used up to `missing² ≤ 6 × positions` (rounded up to a power of two): that picks the faster method in all ten cases measured near the limit.

In the reassembler (`fec_bench`, main against the branch, 12 runs each in A B B A order, 07:38–07:41, CPU 0–29 %, `bench_ok: true` in 21 of the 24 runs), time per frame in µs:

| Frame | Parity | Loss | Before | After | |
|---|---|---|---|---|---|
| 100 KB | 10 % | 5 % | 198.2 (187.7–220.8) | 22.2 (19.3–37.2) | 8.9× |
| 100 KB | 25 % | 16.7 % | 201.3 (194.2–223.6) | 41.4 (36.3–52.1) | 4.9× |
| 1 MB | 10 % | 5 % | 1004.5 (880.6–1124.5) | 506.2 (481.2–579.2) | 2.0× |
| 1 MB | 25 % | 16.7 % | 1660.5 (1512.5–1829.0) | 1489.1 (1395.5–1743.8) | 1.1×; the ranges overlap |

Without loss nothing changes beyond the spread. `fec_bench` also prints a shorter `warm_up_fec` (5.0 → 0.5 ms); that is not a gain, because creating the reassembler, which the bench does before that timer starts, now builds the same tables.

With cold caches (`fec_attempts cold`, 07:41, CPU 5 % at the start, 7 repetitions) the gain is smaller but holds: 85+9 with 1 missing 266.7 → 27.3 µs and with 5 missing 245.0 → 40.7; 849+85 with 42 missing 1182.5 → 495.4.

## 2. FEC encode

Same bench, 7 repetitions, µs.

| Hypothesis | Change | Shape | Before | After | Verdict |
|---|---|---|---|---|---|
| Working one block at a time keeps the data in cache | streamed encoder, same bytes | 85+9 | 19.4 (17.1–20.4) | 17.9 (16.0–19.0) | dropped: the ranges overlap, and 1 MB is not faster |
| | | 849+85 | 261.8 (254.1–307.3) | 279.7 (261.3–296.0) | |
| | | 6866+255 | 3584 (3282–3764) | 3044 (2700–3261) | the only real gain, at a frame size that a normal stream does not reach |
| GFNI instructions double the speed | the same with GFNI | 85+9 | 19.4 (17.1–20.4) | 9.9 (8.7–10.7) | dropped: under 10 µs per frame, needs `unsafe`, x86 only |

The numbers of the streamed encoder come from code that is no longer in the tree (it was `FecEncoder`, last in commit b5143c2 of PR #151).

## 3. Copies and send order

| Hypothesis | Change | Before | After | Verdict |
|---|---|---|---|---|
| Writing datagrams straight into the send buffer saves a copy | one copy into a zeroed `BytesMut` (`copy_bench`, 7 repetitions, CPU 28 %, `bench_ok: false`: **noisy**) | 100 KB: 4.1 µs (3.9–4.3); 1 MB: 92.4 µs (86.5–102.9) | 3.9 µs (3.6–4.0); 61.6 µs (54.0–67.5) | dropped: 0.2 µs at a normal frame |
| Data can leave while the parity is computed | `send_frame` sends the data, then computes and sends the parity (`loopback_bench`, QUIC, 1200 frames, 10 % parity, 6 runs each, alternating, 06:54–07:04, CPU 0–18 %), p50 | 52 KB: 426 µs (384–451); 400 KB: 1299 µs (1282–1348) | 428 µs (382–453); 1271 µs (1239–1290) | dropped: nothing at a normal frame, 2 % at 400 KB with overlapping ranges, and p99 the same (2452 against 2449 µs) |

## 4. Encode tail

This is the largest real lever: HIL encode p99 is 21–29 ms against a p50 of 5.5–7.1 ms (USB and Wi-Fi runs linked in [`floors.md`](floors.md)). All of it was measured with `encode_tail` (branch `m1/131-encode-tail`): the encoder alone with the `gpu-bars` pattern, 2960 × 1848 at 120 Hz, variants taking turns inside one run. No administrator rights are needed for any reading: GPU clock from `D3DKMTQueryAdapterInfo`, package power from Windows' energy meter (RAPL), idle states from the *Processor Information* counters.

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

### Which kind of spinning (first run)

6 rounds of 10 s turns, base and spin in ABBA order (12 turns each), 06:26–06:34, below-normal priority, idle-guard "owner-active" (an automated pointer check had just reset the idle timer). The table has the **clean** rounds only, 3 of the 6. *Rule:* a round is clean when every base turn in it had a PC-wide CPU load of at most 5 %. The rule was chosen after seeing this run and then kept fixed for the second one. Over all 6 rounds base p99 is 14.1–21.6 ms and `awake` 9.3–10.9 ms, so the ranges stay apart without the rule too. Median (lowest–highest):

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

### Second run: the thread as reviewed

The review of PR #150 found that EcoQoS does not lower the scheduling priority and that the bench process ran below normal, unlike the engine. The thread now has the lowest thread priority, and the bench ran at normal process priority: 07:06–07:10, PC idle for 43 minutes, A B B A, 6 rounds of 10 s turns, **all rounds**:

| | turns | fps | p50 ms | p99 ms | over 12 ms | package W |
|---|---|---|---|---|---|---|
| off | 12 | 117.0 (114.2–118.9) | 7.1 (5.8–7.6) | 20.4 (18.5–21.7) | 9.6 % (4.7–10.8) | 13.1 (11.6–17.8) |
| `VETRO_KEEP_AWAKE=1` | 12 | 120.0 (120.0–120.1) | 7.0 (6.8–7.3) | **9.1** (8.0–9.7) | **0.0 %** (0.0–0.1) | 17.0 (15.4–21.0) |

The 4 clean rounds give 20.5 (18.8–21.7) and 9.1 ms (8.1–9.7).

- **Kept, off by default:** `vetro_encode::awake`, PR #150. In this bench encode p99 is 2.2× lower and p50 is unchanged. Only one processor was measured.
- **HIL** ([6 valid Wi-Fi runs](https://github.com/FerdinandoConte/vetro/pull/150#issuecomment-7940015404), 3 off and 3 on): encode p99 19.8–20.2 → 9.3–9.7 ms, encode p50 0.2–0.3 ms *worse*, total p95 28.1–32.3 → 23.8–24.3 ms, frames lost per run 35–39 → 9–16, 118 → 120 fps. **Raw total p99 does not improve** (35.2–49.8 against 37.1–48.8 ms), because stretches of slow Wi-Fi (#154) set it; without them it is 32.8–33.8 → 22.4–23.3 ms. Those last figures read about 2 ms lower than the raw ones, because they count the fastest frame's transport as zero, and the rule that leaves the stretches out was written after the first pair of runs had been seen.
- **Cost:** 3.9 W of package power while frames flow, about one of the 16 logical processors. It is off on battery and on a still screen. Heat and fan over a long session are not measured.
- **Not built:** polling for the bitstream on the encode thread. FFmpeg waits for QSV inside `avcodec_send_frame`, so that needs a patched FFmpeg. `tpause` drew less in its single turn, but it is x86-only assembly and needs a repeat first.

### The cause is not established

No variant or counter explains why the thread works. What was ruled out, and what is open:

- **Not simply "the CPU sleeps":** idle time does not rank the variants. The plain spin leaves the CPU less idle than the EcoQoS spin (87 % against 91 % in the deepest state) and has 70 times as many slow frames.
- **Not the parked GPU clock:** a frame that starts with the GPU parked is as likely to be slow as one that does not (9.9 % against 9.2 %, and 10.4 % against 10.8 %, in the two clean base turns).
- **Not Windows' 15.625 ms timer tick:** in the three HIL runs tested, slow frames sit on it no more than chance would put them (R 0.04–0.06, chance about 0.03).
- **Open:** why EcoQoS helps more than the same thread at normal quality of service. Slow frames in the HIL recordings of 20–21 December also follow a 15.00 ms cycle (R 0.10–0.42 in nearly all runs) whose source is unknown.

## What the kept changes add up to

- **End to end, p50: no gain.** The FEC change acts only on frames that lost a fragment, and the HIL runs linked in [`floors.md`](floors.md) report 0.0 ‰ loss before FEC. The keep-awake thread does not improve the p50.
- **End to end, high percentiles, only with the keep-awake switch on:** total p95 falls by 4 to 8 ms. Raw total p99 does not improve on Wi-Fi until #154 is solved; without the slow stretches it is about 1.4× lower (33 → 23 ms, with the two caveats given under HIL in the keep-awake section).
- **The largest per-stage factor is about 9×** at a normal frame size (8.9× in the reassembler), about 75× in the decoder alone for the smallest case in section 1, one missing shard of a 26+2 frame. Not 100×.
- **100× end to end cannot be reached with software.** Total p50 is 18.0 ms on USB, so 100× is 0.18 ms. The two hardware codecs alone take about 7 and 8 ms per frame. Send, client queue and present together are 0.12–0.20 ms, 0.7–1.1 % of it. Transport is another 2.5–2.7 ms; how much of that is software is not measured, but even all of it would leave the total above 15 ms ([`floors.md`](floors.md)). 100× would need an encoder and a decoder about 100× faster, a link with almost no queueing, and more than 120 Hz, since one frame lasts 8.33 ms.

## Still open

- The owner's decision on the default of the keep-awake thread; its heat and fan over a long session.
- The stretches of slow Wi-Fi (#154), which now set total p99.
- FEC recovery on the tablet's CPU.
- The source of the 15 ms cycle, and why the keep-awake thread works.
