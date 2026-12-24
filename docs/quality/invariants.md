# Implicit invariants and how each one is checked (#131, goal 4)

These are the properties the code relies on but does not state where it relies on them. Each one has the place it lives, the check, and a status:

- **proved (domain)**: an exhaustive check over the whole domain named, so a proof for that domain.
- **proved (Kani)**: also proved by the `cargo kani` harnesses named, within the bounds in *Kani* below, which links the green run.
- **tested (N)**: a property test with N cases per CI run, kept modest so CI stays fast; `PROPTEST_CASES=100000 cargo test invariants` deepens every new property test (each reads `PROPTEST_CASES` when it is set). Or an example test where it says so.
- **counterexample #N**: the invariant was false. The issue has a minimal reproducer; the regression test fails on the old code.
- **not checked**: listed so it is not forgotten, with the reason.

The new tests live in `invariants` modules: `crates/vetro-*/src/invariants.rs`, `crates/vetro-display/src/vdd/invariants.rs` and `android/app/src/test/java/dev/vetro/app/InvariantsTest.kt`. Run them with `cargo test invariants` and `./gradlew testDebugUnitTest --tests dev.vetro.app.InvariantsTest`.

## Protocol (`crates/vetro-protocol`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| P-1 | A frame-flags byte is accepted exactly when it has no unknown bit, and keeps its bits. | `datagram.rs:51` | `p1_flags_every_byte`; Kani `p1_flags` | proved (Kani): all bytes |
| P-2 | An accepted fragment header has `1 ≤ frag_count ≤ 8192`, `fec_parity < frag_count` (so at least one data fragment, and `data + parity == count`, what reassembly indexes by), `frag_index < frag_count`, and an even payload of 2..=65 534 bytes. | `datagram.rs:87`, `:92` | `p2_header_check_every_count_and_parity`; Kani `p2_header_check` | proved (Kani): every header (any field values, every valid flags value) × every payload length a `usize` can hold |
| P-3 | Decoding never reads past the datagram: anything shorter than the 19-byte overhead is `Truncated`, and the payload is exactly the bytes after the header. | `datagram.rs:144` | `p3_short_video_datagrams_are_truncated`; Kani `p3_decode_video_datagram`, `p3_header_roundtrip`; fuzz target `protocol` | proved (Kani): every video datagram of 1..=2048 bytes, and every valid header survives `write` and decode; longer datagrams tested (existing `video_header_roundtrips`, the fuzz target) |
| P-4 | Parity count: at most 255, at least 1 for any non-zero percentage, rounded up (and never more than that), never smaller for more data. | `fragment.rs:47` | `p4_parity_every_data_count_and_percent`; Kani `p4_parity` | proved (Kani): every data count 1..=8192 × every percentage |
| P-5 | Fragment layout: all datagrams of a frame have one size, within the path's datagram size; shards are even and hold the 4-byte length prefix and the frame; padding is under two bytes per shard; count and bytes stay within the frame limits. | `fragment.rs:78`–`98` | `p5_fragment_layout_on_a_grid`, `p6_…` | proved (every frame length 0..=1024 × every datagram size 20..=64 and 5 real MTUs, no parity); tested (256) with parity |
| P-6 | What the fragmenter sends, the reassembler accepts: the two sides' limits agree (`count × shard ≤ MAX_FRAME_BYTES`). | `fragment.rs:96`, `reassembly.rs:284` | `p6_every_fragmented_frame_reassembles` | tested (256; frames up to 200 KB, any MTU, 0–100 % FEC) |
| P-7 | With a host that numbers frames +1 (ADR-0019) and a lossy, locally reordering, duplicating link: delivered frames come out with strictly increasing ids and their exact bytes, and every id up to the newest finished one is delivered or counted lost **exactly once**. | `reassembly.rs:290`, `:393` | `p7_every_frame_is_delivered_or_lost_exactly_once` | tested (64; each case up to 48 frames) |
| P-8 | The largest valid message of each stream fits its limit, so encoding a valid message never fails with `TooLong` (control 512 KiB, input 16 KiB, telemetry 1 KiB). | `messages.rs:47`, `:126`, `:378` | `p8_largest_valid_messages_fit_their_stream`; existing `*_roundtrips` | tested (example: the largest variant of each stream at its longest encoding, a cursor shape, full capabilities, `Hello`, a full input batch, host and client frame times; the other variants are smaller by construction but not encoded at their maximum here, only by the round-trip tests) |
| P-9 | Framing never waits for more than `4 + MAX_BYTES` bytes and never reads past `4 + len`. | `messages.rs:74` | `p9_framing_every_length_prefix` | proved (every length prefix 0..=16 385 on the input stream, body short by one, complete, and followed by more bytes) |
| P-10 | The TXT `v` has one spelling per value: every u16 written by `to_txt` parses back, and only canonical decimal parses. | `discovery.rs:80` | `p10_txt_major_every_spelling` | proved (all u16, all 111 110 strings of 1–5 digits) |
| P-11 | The TXT `fp` is exactly 64 lowercase hex digits. | `discovery.rs:90` | `p11_txt_fingerprint_every_first_pair`; existing `roundtrip` | proved (every byte pair in one position, every length 0..=130); tested for the rest |
| P-12 | Version negotiation is symmetric, never above either minor, and refused exactly on a major mismatch. | `version.rs:53` | `p12_negotiation_small_domain`; existing `negotiation_is_symmetric_…`; Kani `p12_negotiation` | proved (Kani): every two versions |
| P-13 | Every message that encodes decodes to itself, and decoding validates like encoding. | `messages.rs` | existing `control_roundtrips`, `input_roundtrips`, `telemetry_roundtrips` | tested (256 each) |
| P-14 | Reassembly memory stays within `max_in_flight × (frame limit + 8192)` against any fragments. | `reassembly.rs:226` | existing `hostile_fragments_stay_bounded` | tested |
| P-15 | FEC rebuilds any frame with at most `parity` lost fragments, and more losses never yield a frame. | `reassembly.rs` | existing `fec_recovers_up_to_parity_losses`, `too_many_losses_never_yield_a_frame`; `fec::tests::every_loss_pattern_of_small_shapes`, `random_losses_are_recovered` | tested (every loss pattern of every shape up to 10 shards) |
| P-16 | The reassembler's clock only grows, a stall counts as one expire period, and `clock_us − last_seen_us` cannot underflow (each `last_seen_us` is a past value of `clock_us`). | `reassembly.rs:239`–`246` | existing `stalls_never_drop_a_frame_whose_fragments_arrive`; underflow by construction | tested |
| P-17 | A frame numbered further back never reads as a numbering restart: it is ignored, the frame in flight completes, and nothing counts as lost (before: a false loss of ~1000 frames). Within 64 frame intervals of the last finished frame; later the ADR-0019 watchdog may act. | `reassembly.rs:290` | `p17_a_backward_jump_loses_nothing`; existing `a_backward_jump_with_a_frame_in_flight_changes_nothing`, `fragments_of_older_frames_change_nothing` | **counterexample #80** (fixed in PR #82, ADR-0019); tested (256; any head id, 1 to 2³¹ ids back) |
| P-18 | `is_newer` is antisymmetric but not total: two ids 2³¹ apart are neither newer than the other, so such a fragment is ignored. | `reassembly.rs:162` | `p18_is_newer_every_distance` (ignored by default: over a minute in a debug build; run it with `cargo test --release -p vetro-protocol p18 -- --ignored`); `p18_is_newer_depends_only_on_the_distance` | proved (all 2³² wrapped distances `a − b`, at `b = 0`); that only the distance matters is tested (256 pairs of any u32) |
| P-19 | The host numbers frames +1 per produced frame for the whole connection, also across encoder swaps (ADR-0019). | `vetro-engine/src/pump.rs:177` | existing `pump_numbers_frames_and_stops` (checks "increasing" only); the only increment, by inspection | tested (weaker form) |
| P-20 | The constant-time comparison of pairing tokens is plain equality. | `messages.rs:161` | Kani `p20_pair_token_eq` | proved (Kani): every two 16-byte tokens |

## Transport (`crates/vetro-transport`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| T-1 | Close codes: only 2, 4 and 5 get their own error; any other code, also one sharing its low 32 bits with ours, is a plain connection end. | `lib.rs:177` | `t1_close_codes_exhaustive_below_2_pow_17`; existing `every_close_code_is_classified` | proved (every code below 2¹⁷, high-bit aliases, the varint maximum); tested over the full range |
| T-2 | Pairing token: at most one is live; it works only before issue + 5 min, only once (a new client redeems it, a paired one uses it up without a change to the pins, #199), only until a newer one or a stop; a wrong or stale token changes nothing; the pin set changes only by a successful redeem or an unpair; an unknown certificate passes the handshake exactly while a token is live. | `pairing.rs:21`, `:61`, `:89`, `:100` | `t2_pairing_token_matches_its_model` (model-based) | tested (512 sequences of up to 60 operations) |
| T-3 | The TTL edge holds to the nanosecond, and an expired token stays gone. | `pairing.rs:21` | `t3_token_expiry_edge` | tested (example) |
| T-4 | A certificate passes only alone (no chain) and only if its SHA-256 is pinned: the host's pin on the client; a paired fingerprint, or any while a token is live, on the host. | `verify.rs:57`, `:131` | existing `host_pin_accepts_only_the_pinned_certificate`, `client_pins_*` | tested (examples) |
| T-5 | However a stream is cut into chunks, the same messages come out in the same order; at most one largest message (`4 + MAX_BYTES`) is unread; decoding a message moves none of the bytes after it (#176). | `channel.rs` `Unread` | `t5_any_chunking_gives_the_same_messages` | tested (256; up to 599 telemetry messages, chunks of 1..2000 bytes) |

## Client core (`crates/vetro-client`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| C-1 | The clock offset is within half the RTT of the truth. As documented (`rtt / 2`) this is false by 1 µs for odd RTTs; the true integer bound is `⌈rtt / 2⌉`. | `clock.rs:99` | `c1_offset_error_can_exceed_rtt_over_two_by_rounding`; `c1_offset_error_is_within_half_the_rtt_rounded_up` | **counterexample #137** (docs fixed); corrected bound tested (1024) |
| C-2 | An accepted clock response answers a request still pending, exactly once; its times are in order and its RTT within 1 s; any response is safe. | `clock.rs:85` | `c2_any_response_is_safe_and_answers_once` | tested (1024) |
| C-3 | The estimate is the minimum-RTT sample of the last 8 accepted ones. | `clock.rs:111` | `c3_estimate_is_the_window_minimum` | tested (1024) |
| C-4 | Every event the client queues is one the host's tracker accepts (a repeated down aside: refused, it changes nothing), and the client's view of the host's contacts equals what the queued events leave there, also after the queue overflowed. So the client never leaves a contact down on the host. | `input.rs:83` | `c4_a_hover_while_down_never_strands_the_contact`; `c4_the_host_accepts_every_queued_event` (model) | **counterexample #136** (fixed here); tested (128 runs of up to 1500 operations) |
| C-5 | Queued client time never goes back. | `input.rs:70` | inside `c4_…` | tested (128) |
| C-6 | An app record out of the protocol's range is refused; an accepted one is a valid event. | `input.rs:158` | existing `any_record_is_refused_or_valid` | tested |
| C-7 | A link report always has loss ≤ 1000 ‰ and validates. | `feedback.rs` | existing `any_input_gives_a_valid_report` | tested |
| C-8 | Whatever frames are lost or refused by the decoder, and however wrong the RTT estimate is, once the losses stop the decoder gets a keyframe newer than all of them; two keyframe requests are never closer than max(RTT estimate, one frame interval). It was false: a loss inside the window was forgotten (#174). | `session.rs` `Keys` | `c8_every_loss_ends_in_a_keyframe`; end to end `tests/session.rs::a_lost_answer_is_asked_for_again_when_the_rtt_estimate_is_too_high` | tested (512; 120 000 in the PR), fixed |

Precondition of C-4, kept by the hardware and Android: one tool per pointer id, a finger never hovers, and there is one pen (the host's tracker has a single pen slot; a second pen's events are refused there, which the model does not cover). A pointer held across a reconnect is still known to the client but not to the new host; the host refuses its moves and up (counted, harmless).

## Input injection (`crates/vetro-input`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| I-1 | Every protocol position maps inside the monitor rectangle: 0 to its first pixel, 65 535 to its last, never backwards; a rectangle past the `i32` edge saturates instead of wrapping. | `lib.rs:50` | `i1_every_position_maps_inside_the_rectangle`; Kani `i1_any_x_maps_inside_any_rectangle`, `i1_any_y_…`, `i1_positions_never_go_backwards` | proved (Kani): every position × every rectangle. The two exact ends (0 to the first pixel, 65 535 to the last) by the exhaustive test: all positions × 144 rectangles |
| I-2 | Pen pressure maps into `0..=1024`, 0 to 0 and 65 535 to 1024, never backwards; a pen not in contact reports 0. | `track.rs:337` | `i2_every_pressure_maps_into_the_windows_range` | proved (all 65 536 pressures) |
| I-3 | No contact stays down: every frame lists every live contact, a refused injection cancels what Windows has, and `cancel_all` leaves nothing. | `track.rs:178`, `:236` | existing `nothing_stays_down_and_every_frame_is_valid` | tested |
| I-4 | Client time going back is refused. | `track.rs:137` | existing `a_client_time_that_goes_back_is_refused` | tested (example) |
| I-5 | A synthetic device that Windows refused to make again is tried again while input comes, at most once per second, with one log line for each time it is lost (#175). | `win.rs` `Slot::make` | `touch_comes_back_after_its_device_could_not_be_made`, `the_pen_comes_back_…` | tested (example) |
| I-6 | After an unpair no batch of that device is injected and its contacts are cancelled, whatever the session loop is doing; another device's unpair changes nothing. | `vetro-engine/src/input.rs` `run`, `lib.rs` `paired_check` | `an_unpaired_device_injects_nothing_more_and_its_contacts_are_cancelled`, `only_the_unpaired_device_fails_the_input_check_and_at_once` | tested (example). A batch being injected during the unpair still ends |
| I-7 | A batch is mapped to the rectangle the monitor has when the batch starts; if that changed, what was down is cancelled first. | `vetro-engine/src/input.rs` `run` | `a_monitor_that_moves_during_a_gesture_cancels_it` | tested (example). A change while a batch is injected shows at the next one |

## Tray IPC (`crates/vetro-ipc`, engine side `crates/vetro-engine/src/ipc.rs`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| IPC-1 | The pipe's label check passes exactly Medium integrity and above, and only without ACE flags (#176). | `pipe.rs:58` | `ipc1_label_check_every_rid_and_alias` | proved (every RID 0..=2¹⁷, every two-letter alias, every two-letter flag); other flag strings tested (`only_medium_or_higher_labels_pass`) |
| IPC-2 | A fingerprint is exactly 64 lowercase hex digits, and `hex` is its inverse. | `lib.rs:209` | `ipc2_fingerprint_every_first_pair_and_length`; existing `fingerprint_hex_round_trips` | proved (every byte pair in one position, every length 0..=130) |
| IPC-3 | `settings.set` accepts exactly 1000..=500 000 kbit/s. | `lib.rs:194` | `ipc3_bitrate_every_value` | proved (every value 0..=600 000, the u32 and u64 edges) |
| IPC-4 | A request is accepted up to `MAX_MESSAGE` bytes, newline included, which is what the engine's reader passes on. | `lib.rs:149`, engine `ipc.rs:50` | `ipc4_request_length_edge` | tested (example: lengths `MAX_MESSAGE` − 1 to + 2 and one short request) |
| IPC-5 | Any bytes are refused or parsed, never a panic. | `lib.rs:149` | existing `arbitrary_bytes_never_panic`, `arbitrary_json_is_rejected_or_well_formed` | tested |

Note on IPC-1: the RID is parsed with `u32::parse`, which also takes `+8192` or `08192`. Windows writes the label string itself in canonical form, so this is not reachable and not a counterexample.

## Virtual display (`crates/vetro-display`, `crates/vetro-engine/src/marker.rs`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| D-1 | The virtual monitor added to any layout of the owner's monitors overlaps none of them, has the wanted size, leaves each of them exactly as it was, and keeps its previous rectangle only if that has the wanted size and overlaps nothing (else it goes right of the rightmost). | `vdd.rs:529` | `d1_d2_adding_overlaps_nothing_and_removing_restores` | tested (512 layouts of 1–4 monitors) |
| D-2 | Taking it off gives back exactly the owner's layout (ADR-0021 round trip). | `vdd.rs:411` | same test | tested (512) |
| D-3 | Removing any monitor keeps a monitor at the origin (Windows always has a primary) and moves the others only by one translation. | `vdd.rs:411`, `:508` | `d3_removing_any_monitor_keeps_a_primary_and_the_arrangement` | tested (512) |
| D-4 | The marker file round-trips, and any bytes are read without a panic. | `marker.rs:63` | existing `any_marker_round_trips`, `any_bytes_are_read_without_a_panic` | tested |
| D-5 | Once the virtual monitor is off, the owner's monitors are where they were before Vetro, if they are the same monitors and would neither overlap nor leave a gap; after a kill, only if the desktop is still the layout the marker notes (#162). | `vdd.rs` `moved_to`, `take_off_and_place`; `vetro-engine/src/display.rs` `adopt` | `d5_places_bring_back_any_arrangement`; `places_that_would_leave_a_gap_are_not_used`, `after_a_kill_a_moved_external_monitor_goes_back_to_its_place`, `after_a_kill_the_owners_monitors_go_back_to_where_they_were_before_vetro` | tested (512 pairs of arrangements; what Windows does is a test double) |
| D-6 | A monitor that the owner moves during a session is where the owner put it once the virtual one is back, at a normal stop and after a kill, also if the tablet reconnected in between (ADR-0024). | `vetro-engine/src/display.rs` `keep_moves` | `a_monitor_the_owner_moved_stays_there_at_a_normal_stop`, `a_monitor_the_owner_moved_stays_there_after_a_kill`, `places_around_a_primary_virtual_monitor_are_not_kept`, `a_closed_lid_is_not_a_move` | tested (examples: the three earlier states, both ends; test double) |
| D-7 | While a session runs and after it, each of the owner's monitors has the place, size, rotation and refresh rate from before, for any arrangement, also with copies; if Windows refuses the virtual monitor or changes another one for it, the create fails (ADR-0025). | `vdd.rs` `attach` | `d7_a_session_never_changes_the_owners_monitors`; `the_virtual_monitor_is_added_to_any_arrangement_and_the_others_stay`, `a_refused_addition_changes_nothing_and_says_what_to_do`, `an_addition_that_changes_the_owners_monitors_does_not_count`, `a_new_mode_that_changes_the_owners_monitors_does_not_count_either` | tested (512 arrangements of 1–5 monitors; what Windows does is a test double) |

## Encoder (`crates/vetro-encode`)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| E-1 | Any DDA pointer buffer is converted safely, and an accepted shape is one the protocol sends. | `cursor.rs:38` | existing `any_input_is_safe_and_accepted_shapes_are_valid` | tested |
| E-2 | The rate controller keeps the bitrate within `[cap / 20, cap]` and FEC within 5–25 % (on USB tethering the engine sends none while no loss is reported, #114). | `rate.rs` | existing `any_trace_stays_bounded` | tested |

## Android app (pure Kotlin)

| Id | Invariant | Where | Check | Status |
|---|---|---|---|---|
| A-1 | The letterboxed picture is inside the window, centred, fills one axis, and keeps the stream's ratio to within one pixel. | `Letterbox.kt:8` | `InvariantsTest.letterboxEverySmallSize` | proved (every window and stream size up to 24 × 24) |
| A-2 | At native resolution a touch lands on the same pixel on the PC (`InputMapper.norm`, then the host's I-1 mapping); first and last pixel are 0 and 65 535; outside the picture it stays at the nearest edge. | `InputMapper.kt:58`, `vetro-input/src/lib.rs:50` | `InvariantsTest.everyPixelRoundTripsAtNativeResolution` | proved (every pixel, picture sizes 1..=64 and 1080, 1848, 2960, 16 384) |
| A-3 | A pairing URI that is not well formed is refused. | `PairUri.kt:32` | existing `PairUriFuzzTest` | tested |
| A-4 | Once a gesture is over nothing stays pressed on the PC, however Android ends each pointer: an up, one pointer cancelled alone (Android 12 and later) or the whole gesture cancelled (Android 11), also when a contact changes tool on the way or a pen hovers with its id (#134; the PC half is I-3). | `InputMapper.kt` `sample` | `InvariantsTest.nothingStaysPressedWhenAGestureEnds`, `InputMapperTest.aContactThatChangesToolEndsAsTheToolItBeganWith`, `aHoveringPenDoesNotTakeOverAFingerWithTheSameId` | tested (5 000 seeded random gestures) |

## Counts

58 invariants: 19 proved (7 of them by Kani, 12 by an exhaustive check on their domain), 35 tested by property or example tests, 4 counterexamples, all fixed (#80 in PR #82; #136 and #137 in the PR that added this file; #174 in PR #177), 0 not checked.

## Kani

The `proofs` modules (`#[cfg(kani)]`, ignored by normal builds) are model-checked by [`.github/workflows/kani.yml`](../../.github/workflows/kani.yml) on a Linux runner with a pinned Kani 0.68.0, on every PR that changes `vetro-protocol` or `vetro-input`. Kani has no native Windows support, so there is nothing to install or run on a Windows PC. Green run: [50977586101](../../../../actions/runs/50977586101) (2026-12-22, commit `d612927`): all 10 harnesses successful, none with a counterexample, every `cover!` check satisfied. Negative control: [50977599721](../../../../actions/runs/50977599721) (closed PR #148), the same harnesses on code with one deliberate break each: all 10 report `VERIFICATION FAILED`, on the assertion the break violates. The upper bound of P-4 has its own control, [50979244104](../../../../actions/runs/50979244104): with `parity_count` returning one too many, `p4_parity` fails on `(p - 1) * 100 < data * pct`.

A harness covers every value of its inputs, with these bounds and assumptions:

| Harness | Bound or assumption |
|---|---|
| `p1_flags`, `p2_header_check`, `p12_negotiation`, `i1_any_x_…`, `i1_any_y_…` | none |
| `p3_decode_video_datagram` | datagrams of 1..=2048 bytes with the video kind byte (larger than any datagram on a 1500-byte network). At the largest valid size (65 553 bytes) the solver runs out of the runner's memory |
| `p3_header_roundtrip` | every header that passes the P-2 check; the payload is 2 bytes (the smallest valid one); P-2 covers the other lengths |
| `p4_parity` | data counts 1..=8192, the most a frame can have. Given: `(data + 1) × pct = data × pct + pct` |
| `p20_pair_token_eq` | none (tokens are always 16 bytes) |
| `i1_positions_never_go_backwards` | given: `span × (v + 1) = span × v + span` |

The two "given" lines are the distributive law on numbers far below 2⁶⁴: they hold for every input, so they exclude none. `kani::cover!` checks in the harnesses with a bound or an assumption show in the run's log that extreme inputs still reach the assertions. Without the given line in `i1_positions_never_go_backwards` the solver did not finish in 10 minutes. No harness for P-9 (framing): with the message decoders behind it, the solver needs more memory than a runner has.
