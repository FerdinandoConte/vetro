# ADR-0019: Frame numbering never restarts within a stream; the client does not detect restarts

Status: Accepted · 2026-12-14 · Replaces the M1-2 "numbering restart" safety net (PR #32, design note 6a; not an ADR)

## Context
M1-2 made the host number frames +1 per frame for the whole connection and added a client safety net: a frame id more than 64 frames older than the newest finished one was taken as a host numbering restart. The client then dropped everything in flight, counted `stream_restarts` and sent a forced `KeyframeRequest`.

Issue #80 showed that a late fragment of the old numbering, arriving after such a restart, looks newer than the new numbering. It caused a second, false restart and about a thousand frames counted as lost. A fix inside the reassembler (a grace period after a restart, PR #82 first rounds) then failed an adversarial review in three ways:
- one stray fragment 65 frames back faked a restart and froze the live stream for 0.54 s;
- a fragment that was rejected anyway armed the same freeze;
- a client backlog with a gap after a restart froze too.

Each of these was a regression against the plain safety net. Every patch added state and new edge cases, because without a stream epoch on the wire an old fragment and a restarted stream cannot be told apart.

Meanwhile, the host never restarts numbering inside a stream:
- `vetro-engine` `Pump::start` numbers from 0 once per stream, and a stream starts only from the session's first `Capabilities`; a later one is ignored (M1-8).
- The client builds a new `Reassembler` on every `Configure`, and a reconnect is a new connection.
- Encoder swaps (M1-7) keep the pump and its numbering.
- M3 failover is QUIC connection migration on the same connection, so the pump and its numbering continue.

## Decision
- Invariant: the host numbers frames from 0, +1 per frame, for the whole stream. A new stream always comes with a new `Configure`.
- The client has no restart detection. A fragment of a frame not newer than the newest finished one is late and `Ignored`, however far back it is. `Reassembler::stream_restarts`, `RESTART_WINDOW`, the forced (rate-limit-free) keyframe request and `StatsSnapshot::stream_restarts` are removed.
- A rejected fragment (bad header or size) changes no slot or numbering state: the reassembler checks it before the age test.
- A no-progress watchdog bounds a broken invariant: a late fragment arriving after 64 frame intervals in which no frame left a slot makes the reassembler start over from that fragment's frame, with one lost frame counted, so a normal keyframe request follows.

## Consequences
- A stray, resent or late fragment of any age costs nothing: no loss, no keyframe, no freeze. #80 cannot happen.
- If the host ever broke the invariant inside a stream, the cost is a freeze of up to 64 frame intervals (0.53 s at 120 Hz), then a reset and a normal keyframe request:
  - *backward* (a new numbering below the newest finished id): the new frames are ignored until 64 intervals after the last old frame finished, then the next fragment resets;
  - *forward* (one fragment with a bogus far-ahead id, also as a stream's first fragment): its slot expires after one interval, the bogus id becomes the newest finished one, and the skipped ids count once as lost (one `frames_lost` jump and one request naming it). Live frames are then ignored for up to 64 intervals until the reset.
- Limits of the watchdog: a late fragment that arrives after more than 64 intervals with no finished frame (a client stall that long, or a long still screen when the host sends nothing) also resets. That costs one extra keyframe request, and the frames between that late frame and the next live one count once as lost. The link meter ignores fragments of frames older than its slot's, so a bogus far-ahead fragment adds no false loss.
- The invariant stays load-bearing. Any host change that starts a new numbering must also send a new `Configure`. For M1-8's mid-connection `Configure`, the host continues the numbering across it, or a new ADR adds a stream epoch: the client's fresh reassembler would let a late fragment of the old stream open a slot, so the client cannot simply ignore them.
- Less code on the client's datagram path: one comparison and a timestamp instead of a window, a restart path and a grace period.

## Alternatives
- **Keep the safety net, add a grace period** (PR #82, first rounds): failed the three adversarial cases above. The suggested fix (reach measured on the host capture clock) relies on that clock being monotonic across a restart, which nothing guarantees, and it adds more state.
- **Stream epoch in the fragment header:** exact, but a wire change (header layout frozen in M1-2, a new major or a flag bit) for a case the host never produces. Reconsider if a host path ever needs to restart numbering without a new `Configure`.
