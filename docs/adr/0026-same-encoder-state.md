# ADR-0026: HIL runs in different encoder states are not compared

Status: Proposed · 2026-12-25 · Amends [ADR-0018](0018-hil-gate-rule.md) (one more completeness condition, for the gate and for the baseline; the rest stands)

## Context
On the same moving `gpu-bars` picture, QSV sends P-frames of about 15 KB, or of 0.3 to 1.5 KB (#218). The small state begins with the first keyframe of a new encoder (stream start, bitrate change). In the runs looked at it ended with the next keyframe on the running encoder, but not every new encoder shows it, and at 7.5 Mbit/s run 997 got small again 40 frames after such a keyframe. The decoded picture is right in both states. The cause inside the encoder is not known.

Which state a run is in depends on when keyframes are requested, so mostly on losses. Three runs of 2026-12-25 had 0 %, 38 % and 47 % small P-frames. In run 991 a small frame was 2 datagrams and a full one 12. In runs 991 and 997 the median `total` was 3 to 4 ms lower on the small frames (#218). So a run can look faster, or hide a regression, with no change in the code.

## Decision
1. **Normal size:** the p95 of a run's P-frames after the warm-up. A P-frame is *shrunken* when it is under a fifth of the normal size, or under a fifth of the bitrate's budget per frame (bitrate / frame rate) if a cut made that smaller. The definition is relative to the run, so it holds at any bitrate cap, and a pattern whose frames are all small has none.
2. **Gate:** a run is INCOMPLETE (rerun, neither pass nor fail) when its share of shrunken P-frames differs from the baseline's by more than 5 percentage points, or when one of the two normal sizes is under a fifth of the other. The second condition finds a run with only shrunken frames, whose share is 0.
3. **Baseline:** the same comparison with the first of the five runs. A run that fails it is refused. Each run's normal size and share are kept in `bench/baseline.json`.
4. The summary always shows the normal size and the share, and `total` over the full-size frames when the share is not 0. That figure never gates.

## Consequences
- A gate run or a baseline can need more reruns, each with a Pair tap. How many is not known.
- A change that puts every run in another state is INCOMPLETE every time, never PASS. Then a new baseline is needed, like after a setup change.
- The SLO cap (check A) does not apply to such a run either, as for every incomplete run.
- Without a baseline nothing is compared: the share is only shown.
- The schema stays 2: no baseline has been written yet.
- The 5 points and the fifth are judgement calls. In the three runs the sizes fall in two groups with almost nothing between 1.5 and 3.5 KB, so the fifth (3 KB at full bitrate) is not critical there.

## Alternatives
- **Compare only the full-size frames.** They are a selection: a small frame also empties the queue for the next one, and a run with half of them has other rate control inputs.
- **An absolute size limit:** wrong at another cap, resolution or pattern.
- **The median as the normal size:** wrong as soon as over half of the frames are shrunken; run 997 had 47 %.
- **Put the encoder always in the same state** (a forced keyframe after each new encoder): changes the product, or measures something the product does not do. Discussed in the PR, not decided here.
