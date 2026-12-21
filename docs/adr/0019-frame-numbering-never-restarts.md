# ADR-0019: Frame numbering never restarts within a stream; the client does not detect restarts

Status: Proposed · 2026-12-14 · The owner accepts or rejects it at the M1 approval (CLAUDE.md: the owner approves each milestone's result); until then the code follows it. A rejection means a new ADR and a follow-up PR, not an edit of this one. Replaces the M1-2 "numbering restart" safety net (PR #32, design note 6a; not an ADR)

## Context
M1-2 made the host number frames +1 per frame for the whole connection and added a client safety net: a frame id more than 64 frames older than the newest finished one was taken as a host numbering restart. The client then dropped everything in flight, counted `stream_restarts` and sent a forced `KeyframeRequest`.

Issue #80 showed that a late fragment of the old numbering, arriving after such a restart, looks newer than the new numbering. It caused a second, false restart and about a thousand frames counted as lost. A fix inside the reassembler (a grace period after a restart, PR #82 first rounds) then failed an adversarial review in three ways:
- one stray fragment 65 frames back faked a restart and froze the live stream for 0.54 s;
- a fragment that was rejected anyway armed the same freeze;
- a client backlog with a gap after a restart froze too.

Each of these was a regression against the plain safety net. Every patch added state and new edge cases, because without a stream epoch on the wire an old fragment and a restarted stream cannot be told apart.

Meanwhile, the host never restarts numbering inside a stream:
- `vetro-engine` `Pump::start` numbers from 0 once per stream, and a stream starts only from the session's first `Capabilities`; a later one is ignored, and the tablet reconnects to change mode (M1-8, ADR-0021).
- The client builds a new `Reassembler` on every `Configure`, and a reconnect is a new connection.
- Encoder swaps (M1-7) keep the pump and its numbering.
- M3 failover is QUIC connection migration on the same connection, so the pump and its numbering continue.

## Decision
- Invariant: the host numbers frames from 0, +1 per frame, for the whole stream. A new stream always comes with a new `Configure`.
- The client has no restart detection. A fragment of a frame not newer than the newest finished one is late and `Ignored`, however far back it is. `Reassembler::stream_restarts`, `RESTART_WINDOW`, the forced (rate-limit-free) keyframe request and `StatsSnapshot::stream_restarts` are removed.
- A rejected fragment (bad header or size) changes no slot or numbering state: the reassembler checks it before the age test.
- A no-progress watchdog bounds a broken invariant. A fragment more than 64 frames older than the newest finished one, arriving after more than 64 frame intervals in which no frame left a slot, is still ignored and never opens a slot. Its frame counts as lost (a normal keyframe request names it) and becomes the newest finished one, so the next frame goes through. The link meter mirrors this: such a fragment takes over a meter slot that got nothing for 64 intervals.

## Consequences
- A stray, resent or late fragment of any age costs nothing (no loss, no keyframe, no freeze), except the rare case below. #80 cannot happen.
- If the host ever broke the invariant inside a stream, the cost is a freeze of about 66 frame intervals (0.55 s at 120 Hz), then one normal keyframe request:
  - *backward* (a new numbering below the newest finished id): the new frames are ignored until the first one that arrives more than 64 intervals after the last old frame finished; the frame after it goes through;
  - *forward* (one fragment with a bogus far-ahead id, also as a stream's first fragment): its slot expires after one interval, the bogus id becomes the newest finished one, and the skipped ids count once as lost (one `frames_lost` jump and one request naming it). Live frames are then ignored the same way until the watchdog fires.
- A normal straggler (within 64 frames), a client stall and a still screen cost nothing; the watchdog never opens a slot from the fragment that triggers it, so a stall or a still screen delivers nothing twice or out of order.
- Rare limit: a stray fragment more than 64 frames back that arrives after more than 64 intervals with no finished frame (after a still screen or a client stall) costs one keyframe request, and the frames from it to the next live one count once as lost. Because such a stray moves the newest finished id back, any fragment newer than it can open a slot until the next live frame finishes: a trailing fragment of the previous newest frame (its late parity) can deliver that frame again, and a second such stray can be delivered out of order.
- The link meter measures again after a backward break. A bogus far-ahead id makes one of its 4 slots stop measuring until the takeover, with no false loss.
- The invariant stays load-bearing. Any host change that starts a new numbering must also send a new `Configure`. If a second stream on one connection is ever added (today a mode change is a reconnect), the host continues the numbering across its `Configure`, or a new ADR adds a stream epoch: the client's fresh reassembler would let a late fragment of the old stream open a slot, so the client cannot simply ignore them.
- Less code on the client's datagram path: one comparison and a timestamp instead of a window, a restart path and a grace period.
- No wire change, so no protocol version change (ARCHITECTURE §7, evolution rules): no message, field or tag changes, and the host's numbering is the same. An older client keeps its restart safety net, which this host never triggers; a newer client with an older host sees the same numbering. The `!` in the commit is for the Rust API: `vetro_protocol::RESTART_WINDOW`, `Reassembler::stream_restarts` and `StatsSnapshot::stream_restarts` are gone.

## Alternatives
- **Keep the safety net, add a grace period** (PR #82, first rounds): failed the three adversarial cases above. The suggested fix (reach measured on the host capture clock) relies on that clock being monotonic across a restart, which nothing guarantees, and it adds more state.
- **Stream epoch in the fragment header:** exact, but a wire change (header layout frozen in M1-2, a new major or a flag bit) for a case the host never produces. Reconsider if a host path ever needs to restart numbering without a new `Configure`.

## Per il proprietario

Il PC numera le immagini che manda al tablet: 0, 1, 2, 3 e così via, senza mai ripartire da capo finché dura il collegamento. Quando il tablet cambia modalità o si ricollega, si apre un collegamento nuovo e la numerazione riparte da 0 lì.

Prima il tablet aveva una "rete di sicurezza": se vedeva arrivare un numero molto più piccolo dell'ultimo, pensava che il PC fosse ripartito da 0. Ma un pezzo d'immagine vecchio, arrivato in ritardo, poteva ingannarlo: il tablet credeva a una seconda ripartenza, contava circa mille immagini perse e chiedeva al PC di abbassare la qualità senza motivo (issue #80).

La scelta: il tablet non cerca più le ripartenze. Un pezzo di un'immagine più vecchia dell'ultima completata viene semplicemente scartato, quanto vecchio sia. Se un giorno il PC sbagliasse la numerazione, un controllo di sicurezza sblocca l'immagine dopo circa mezzo secondo di blocco.

Le alternative erano: aggiungere un periodo di attesa dopo una ripartenza (bocciato in revisione: in tre casi bloccava l'immagine), oppure aggiungere al messaggio un numero di "sessione" (esatto, ma cambia il protocollo per un caso che il PC non produce mai).

**Cosa ti chiedo, e quando:** niente adesso. Quando approverai il risultato della tappa M1, ti chiederò anche di accettare questa scelta. Prima il PR deve passare la prova delle prestazioni con il tablet (prima e dopo la modifica), per la quale ti chiederò di esserci.
