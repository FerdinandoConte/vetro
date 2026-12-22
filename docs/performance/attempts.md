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

HIL shows encode p99 20–34 ms. The encoder alone (`encode_tail` on branch `m1/131-encode-tail`, 2960 × 1848 at 120 Hz, 5 turns of 5 s, PC idle for about 10 minutes at the start) does not reproduce that in its median turn. Milliseconds, median of the turns (lowest–highest):

| Variant | p50 | p99 |
|---|---|---|
| base | 7.92 | 10.14 (9.42–121.41) |
| keep the GPU awake | 7.59 | 9.44 (9.00–32.63) |
| keep the CPU awake | 7.94 | 10.34 (8.44–203.47) |
| 1 ms timer | 7.94 | 10.60 (9.44–172.29) |
| GPU thread priority | 8.02 | 10.14 (9.14–79.41) |
| no power throttling (QoS) | 7.87 | 12.11 (9.89–57.07) |
| MMCSS | 7.85 | 9.54 (9.25–41.62) |
| flush after drawing | 7.37 | 9.10 (8.86–9.83) |
| no copy | 7.23 | 10.66 (8.11–19.57) |
| all | 7.12 | 9.77 (8.41–11.41) |

The ranges overlap, so no variant is shown to remove the tail. Flush had the narrowest range, so it was tried in the engine over loopback (`bench_host_stages`, 5 alternating pairs of 20 s, PC in use):

| | encode p50, runs 1–5 | encode p99, runs 1–5 |
|---|---|---|
| without flush | 7.11, 5.44, 5.53, 6.66, 7.37 | 11.03, 8.26, 8.08, 14.30, 10.85 |
| with flush | 6.43, 5.34, 5.43, 5.82, 5.79 | 31.74, 9.29, 8.34, 9.32, 9.31 |

Inconclusive for p99: flush was worse in three pairs of five, and the HIL tail did not appear in the runs without it.

From existing HIL recordings (20–21 December):

- **Windows' 15.625 ms timer tick is not the cause:** in the three runs tested, slow frames sit on it no more than chance would put them (R 0.04–0.06, chance about 0.03).
- Slow frames do follow a **15.00 ms cycle** (R 0.10–0.42 in nearly all runs). In the four runs folded on it, their ends gather at two points about 7 ms apart. The source is **not identified**.
- Not tested: async depth, surface pool size.

## Still open

Idle-PC repeats (hot and cold caches), the send-order A/B, the reassembler change after #82, the source of the 15 ms cycle, the best total from the kept changes, and what 100× would need.

Gates so far: `cargo test --release -p vetro-protocol` passes. Clippy still fails in the two bench examples (`fec_attempts.rs`, `copy_bench.rs`). Workspace tests, `cargo deny check`, the Android build and an aarch64 run have not been done.
