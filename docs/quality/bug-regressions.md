# Bug regressions

Every bug fixed in Vetro so far, and the test that catches it if it comes back (#131, goal 3).
New tests live in dedicated files so they stay apart from the invariant tests of goal 4:

- `crates/vetro-protocol/tests/regressions.rs`
- `crates/vetro-encode/tests/regressions.rs`
- `crates/vetro-client/src/regressions.rs` (a `#[cfg(test)]` module: it needs the crate's private `LinkMeter`)
- `android/app/src/test/java/dev/vetro/app/RegressionTest.kt`
- `tools/hil/run-hil.ps1 -SelfTest`, the two `#115` cases

Sources of the inventory (2026-12-21, `main` at `1ef0a4f`): merged PRs with "fix" in the title, closed issues that
describe a bug, and `fix(` commits on `main`, including the separate fixes listed inside a squashed PR's commit
message. Not included: features (#88 close code 5, #67 FFmpeg build), #78, which only filled test gaps, and #80
(late fragments after a numbering restart), still open: its fix and regression test come with PR #82.

## How "fails before" was checked

A test counts as proven only when it was run against the code without its fix and failed. There are two ways:

- **parent**: the test file was copied into a checkout of the fix commit's parent and run there. This works when the
  test only uses API that existed before the fix.
- **revert**: the fix was undone in the current code with the patch in `docs/quality/reverts/`, the test was run, and
  the patch was removed. This is used when the fix also added the API the test calls.

The failing output of each run is in `docs/quality/evidence/` (the user folder shortened to `%USERPROFILE%`, long
byte vectors of a failing input replaced by their length, nothing else edited); `rust-passes-after.txt` is the same
tests on this branch. Each Rust log shows the `Compiling` line of the checkout under test: with a shared
`CARGO_TARGET_DIR`, a parent checkout and this branch can otherwise reuse each other's test binary.

Kinds: **property** (proptest, or a seeded random or exhaustive check in Kotlin), **example** (one or a few fixed
cases), **device-only** (needs the tablet, a GPU or the network; the manual step in `docs/manual-tests/m1.md` covers
it), **gate** (a CI check rather than a test).

Status: **new, fails before / passes after** (with how it was checked), **existing, fails before / passes after**
(an older test, checked the same way here), **existing** (written with the fix; the API it tests did not exist
before, so there is no pre-fix run), **pending** (waits on an open PR).

## Table

| # | Bug | PR / issue | Code it touched | Test | Kind | Status |
|---|---|---|---|---|---|---|
| 1 | A client stall dropped frames whose last fragments waited in the socket: the deadline ran on the wall clock from the first fragment | PR #124 / #77 | `vetro-protocol/src/reassembly.rs`, `vetro-client/src/session.rs` | `vetro-protocol/tests/regressions.rs::a_client_stall_never_loses_a_frame_whose_fragments_waited_in_the_socket` (new); `reassembly::tests::stalls_never_drop_a_frame_whose_fragments_arrive`, `a_stall_before_the_last_fragment_does_not_drop_the_frame`, `a_timer_tick_right_after_a_stall_does_not_drop_the_frame` | property | new, fails before (parent `d66165c`) / passes after. Evidence: `protocol-77-fails-before.txt`. Pending: re-run after PR #82 changes `reassembly.rs` |
| 2 | Size-blind frame deadline: a large frame whose fragments kept coming was cut off after one frame interval | PR #124 / #77 | `vetro-protocol/src/reassembly.rs` | `vetro-protocol/tests/regressions.rs::a_frame_whose_fragments_keep_coming_is_never_cut_off` (new); `reassembly::tests::a_frame_slower_than_the_timeout_completes_while_its_fragments_keep_coming` | property | new, fails before (parent `d66165c`) / passes after. Evidence: `protocol-77-fails-before.txt`. Pending: as row 1 |
| 3 | Reed-Solomon tables were built mid-stream, on the frame path (about 6 ms at the first frame with parity) | PR #124 / #77 | `vetro-protocol/src/fragment.rs`, `vetro-engine/src/lib.rs`, `vetro-client/src/session.rs` | `fragment::tests::fec_warm_up_rebuilds_its_shard_and_can_run_again`; `examples/fec_bench.rs` (`cold` vs warm: 6168-6352 µs before, 466-483 µs after, numbers in PR #124) | example + benchmark | existing (a latency bug: the benchmark is its check) |
| 4 | The stream froze at the first decoded frame: `releaseOutputBuffer` on the codec's callback thread waited for itself | PR #92 / #91 | `vetro-client/src/android/codec.rs`, `vetro-client/src/release.rs` | `release::tests::outputs_announced_on_the_looper_are_released_in_order_also_when_stopping_at_once`, `a_full_queue_refuses_at_once_and_keeps_what_it_has` | device-only (+ example for the queue) | existing. The deadlock needs the NDK looper on the tablet: manual steps 8 and 10 (Streaming, a moving picture) |
| 5 | A stream that made no progress (silent session loop, decoder putting nothing out, hang in probe or configure) still read as streaming | PR #92 / #91 | `vetro-client/src/telemetry.rs`, `vetro-client/src/session.rs` | `telemetry::tests::a_stall_is_a_silent_loop_or_a_decoder_that_puts_nothing_out`, `a_decoder_holding_back_the_last_frames_of_a_still_picture_is_not_a_stall`; `tests/session.rs::a_decoder_that_puts_nothing_out_is_a_stall_and_an_idle_stream_is_not`, `a_hang_in_configure_is_a_stall_and_the_pairing_counts_even_if_it_then_fails`, `a_hang_while_probing_the_codecs_is_a_stall` | example | existing |
| 6 | A replaced codec's late events reached the new stream | PR #92 / #91 | `vetro-client/src/session.rs`, `vetro-client/src/decoder.rs` | `tests/session.rs::what_a_replaced_codec_reports_does_not_reach_the_new_stream` | example | existing |
| 7 | A frame the codec refused to release did not end the session; a telemetry record without its decode time was sent | PR #92 / #91 | `vetro-client/src/release.rs`, `vetro-client/src/telemetry.rs` | `release::tests::a_frame_that_could_not_be_released_is_a_failure_and_the_rest_still_go_back`; `telemetry::tests::a_frame_whose_decode_event_was_dropped_is_not_reported` | example | existing |
| 8 | No render time in the client telemetry on Android 16: buffers released without a render time, so the platform's time saturated every age to 0 | PR #112 / #93 | `vetro-client/src/android/codec.rs`, `vetro-client/src/decoder.rs` | `decoder::tests::a_render_time_goes_to_the_session_clock_by_its_age`, `a_render_time_in_the_future_is_now`, `a_render_time_before_the_session_is_unknown` | device-only (+ example for the conversion) | existing. What the platform reports exists only on the tablet: manual step 16 (the HIL summary shows present and total) |
| 9 | The last frame stayed on screen after the session ended | PR #111 / #99 | `android/.../PictureGate.kt`, `StreamActivity.kt` | `PictureGateTest.everyEndedStateBlanksIt`, `anUnknownStateBlanksIt` (exhaustive over the states) | example | existing, fails before (revert `android-96-99-100.patch`) / passes after. The black view itself is device-only: manual step 23 |
| 10 | Tapping Pair crashed (NPE): `hideSystemBars()` ran before `setContentView` | PR #85 | `android/.../StreamActivity.kt` | none | device-only | needs a real `Window` and decor view; the project has no Robolectric. Manual steps 7 and 8 |
| 11 | The stream was stretched in portrait and free-form windows | PR #96 / #86 | `android/.../Letterbox.kt`, `StreamActivity.kt`, manifest `configChanges` | `LetterboxTest.neverLargerThanTheWindowAndKeepsTheRatio` (grid property), `portraitWindowGetsBarsAboveAndBelow`, `wideWindowGetsBarsAtTheSides` | property | existing, fails before (revert `android-96-99-100.patch`) / passes after. The refresh on `surfaceChanged` and `configChanges` are device-only: manual steps 20-22 |
| 12 | No `ACCESS_LOCAL_NETWORK` on API 37+, so the app could not reach the LAN | PR #97 / #87 | manifest, `android/.../LocalNetwork.kt`, `MainActivity.kt` | `LocalNetworkTest.below37NothingIsAsked`, `from37AskUntilAnswered`, `asksOnlyOnAFreshStart`, `grantedWinsEvenAfterARefusal` | example + device-only | existing. The manifest entry and the prompt need an API 37 device; the reference tablet runs Android 16, so there is no manual step yet |
| 13 | A dismissed local-network prompt was read as a permanent refusal and hid "Allow local network" | PR #105 / #100 | `android/.../LocalNetwork.kt`, `MainActivity.kt` | `RegressionTest.aLocalNetworkAnswerIsPermanentExactlyWhenAndroidStopsAsking` (new, a model of Android's permission rules over 5 000 random sequences); `LocalNetworkTest.aClosedDialogIsNotARefusal`, `firstRefusalCanBeAskedAgainAndTheSecondIsPermanent` | property | new, fails before (revert `android-96-99-100.patch`) / passes after; `aClosedDialogIsNotARefusal` fails before too. Evidence: `android-96-99-100-fails-before.txt` |
| 14 | A large frame's own transfer time read as queueing: the delay sample was taken when the frame completed, so motion start cut the bitrate | PR #62 / #52 | `vetro-client/src/feedback.rs`, `session.rs` | `vetro-client/src/regressions.rs::a_frame_s_own_transfer_time_is_never_read_as_queueing` (new); `feedback::tests::a_large_frame_taking_longer_to_arrive_is_not_queueing` | property | new, fails before (revert `62-link-meter-sample-at-completion.patch`) / passes after. Evidence: `client-link-meter-62-fails-before.txt` |
| 15 | On a slow encoder (QSV, AMF, MF) silence cost an IDR every 500 ms, and a silence cut followed an overuse cut at once | PR #62 / #52 | `vetro-encode/src/rate.rs` | `vetro-encode/tests/regressions.rs::a_slow_encoder_takes_a_silence_cut_only_five_seconds_after_any_change` (new); `rate::tests::silence_on_a_slow_encoder_costs_at_most_one_idr_per_five_seconds` | property | new, fails before (parent `da0dd5b`) / passes after. Evidence: `encode-rate-52-fails-before.txt` |
| 16 | A stalled host loop read its own stall as client silence and cut the bitrate | PR #62 / #52 | `vetro-engine/src/lib.rs` (`before_frame`) | `tests::a_report_that_waited_through_a_stall_prevents_the_silence_cut`; `rate::tests::a_report_taken_before_the_silence_check_prevents_a_false_cut` | example | existing, fails before (revert `62-engine-sent-rate-and-drain.patch`) / passes after. Evidence: `engine-62-fails-before.txt` |
| 17 | Reports drained together after a stall read 0 kbit/s sent, so they looked app-limited | PR #62 / #52 | `vetro-engine/src/lib.rs` (`Sent::kbps`) | `tests::reports_taken_together_share_the_last_sent_rate` | example | existing, fails before (revert `62-engine-sent-rate-and-drain.patch`) / passes after. Evidence: `engine-62-fails-before.txt` |
| 18 | After a host error (close code 4) the client gave up instead of reconnecting; a failed retry before `Configure` ended the back-off early | PR #62 / #52 | `vetro-client/src/session.rs` | `tests/session.rs::after_a_host_error_the_client_reconnects_by_itself`, `retries_that_fail_before_configure_use_up_the_back_off_then_end_as_a_host_error` | example | existing |
| 19 | A video source that did not open closed the session as a protocol error (code 1) instead of a host error (code 4) | PR #62 / #52 | `vetro-engine/src/lib.rs` | `vetro-engine/tests/encoded.rs::an_encoder_that_does_not_open_is_a_host_error` | example | existing. Pending: PR #132 (#130) changes the engine's error paths; not touched here |
| 20 | A rejected handshake (unpaired device) was retried 5 times and shown as "PC error" | PR #62 / #52 | `vetro-client/src/session.rs` | `tests/session.rs::a_device_unpaired_during_the_back_off_stops_at_the_first_retry`, `a_wrong_token_is_a_failed_pairing` | example | existing |
| 21 | The HIL built with the gnu toolchain on a PC whose rustup default is gnu (no android target, gnu engine) | PR #110 / #108 | `tools/hil/run-hil.ps1` | `run-hil.ps1 -SelfTest`: "stable channel gives stable msvc", "gnu only: msvc is missing", "host read from rustc -vV" and 6 more | example | existing |
| 22 | `-Transport usb` was only a label: the run went over Wi-Fi without tethering | PR #110 / #108 | `tools/hil/run-hil.ps1` | `run-hil.ps1 -SelfTest`: "no tethering stops (the 2026-12-20 runs)", "-Bind on the Wi-Fi address stops", "a Wi-Fi run stops with tethering on" and 12 more | example | existing |
| 23 | A tethering network still being identified was reported as Public, with a command that would fail | PR #110 / #108 | `tools/hil/run-hil.ps1` | `run-hil.ps1 -SelfTest`: "a tethering network still being identified asks to wait, not for the admin command" | example | existing |
| 24 | The end idle check read CPU once, right after `Stop-Engine`, and saw the run's own teardown (runs 31 and 33 marked NOISY) | PR #116 / #115 | `tools/idle-guard.ps1`, `tools/hil/run-hil.ps1` | `idle-guard.ps1 -SelfTest`: "run 31 shape: a 57 % spike among quiet seconds averages under 20 %", "a sustained load stays over 20 %" | example + device-only | existing. The 5 s settle is timing on the real PC: manual steps 58-59 (Check 2 of a valid run) |
| 25 | The `-dirty` commit label counted untracked files | PR #116 / #115 | `tools/hil/run-hil.ps1` | `run-hil.ps1 -SelfTest`: "an untracked file does not make the commit dirty (#115)" (new), "a changed tracked file makes the commit dirty" (new) | example | new, fails before (revert: `git status --porcelain` without `--untracked-files=no`) / passes after. Evidence: `hil-dirty-115-fails-before.txt` |
| 26 | `idle-guard.ps1` threw when Windows gave no CPU reading | PR #116 / #115 | `tools/idle-guard.ps1` | `idle-guard.ps1 -SelfTest`: "a missing reading is skipped, not counted as 0", "no readings must give $null", "idle 30 min, AC, CPU unknown -> bench not ok" | example | existing |
| 27 | A Public tethering network got advice that does not last (`Set-NetConnectionProfile`) instead of a scoped firewall rule | PR #126 / #28, ADR-0023 | `tools/hil/run-hil.ps1` | `run-hil.ps1 -SelfTest`: "a Public tethering network without the rule stops with the exact rule (the 2026-12-21 run)", "no more Set-NetConnectionProfile advice", "a Block rule on Public wins over the Allow rule and stops" and the rule-matching cases | example | existing |
| 28 | A run from a worktree printed a firewall rule for a throw-away engine path | PR #126 / #125 | `tools/hil/run-hil.ps1` | `run-hil.ps1 -SelfTest`: "a worktree engine without the rule stops, asks for the main folder and prints no rule", "the worktree stop has no New-NetFirewallRule line" | example | existing |
| 29 | Flaky `a_numbering_restart_requests_a_keyframe` and GPU encoder test (rig at 240 Hz, cold FEC tables, cap too close to the bars' rate) | PR #75 / #60 | tests only: `vetro-client/tests/session.rs`, `vetro-engine/tests/encoded.rs` | the fixed tests themselves | example | a test bug, no product code: CI runs the tests on every PR |
| 30 | Flaky first-keyframe assertion in the engine stream test | PR #42 / #40 | `vetro-engine/tests/stream.rs`, `src/pump.rs` | `pump::tests::replacing_a_frame_forces_a_keyframe`, `tests/stream.rs` keyframe checks | example | a test bug; the pump test guards the behaviour it relied on |
| 31 | Flaky VDD timer test (`with_the_lid_closed_the_marker_waits_for_another_screen`) | PR #107 / #104 | tests only: `vetro-engine/src/display.rs` | the display tests, which now poll (`eventually`) | example | a test bug, no product code |
| 32 | CI supply-chain job failed on Windows runners without `unzip` | PR #64 / #63 | `.github/workflows/ci.yml` | the CI job | gate | CI-only |
| 33 | `serde_json` with RUSTSEC-2026-0649/0650/0659 | PR #58 / #57 | `Cargo.lock` | `cargo deny check advisories`, `cargo audit` in CI | gate | the gate catches it |
| 34 | Yanked `serde`, `serde_core`, `serde_derive`, `pin-project-lite` in the lock file | PR #73, #74 / #59 | `Cargo.lock`, `deny.toml` (`yanked = "deny"`) | `cargo deny check` | gate | the gate catches it since PR #74 |

## Counts

- Bugs: 34: 28 in product code and the HIL harness, 3 in tests only, 3 in CI or dependencies.
- New tests: 7 (5 property, 2 example), in rows 1, 2, 13, 14, 15 and 25.
- Proven to fail on the pre-fix code: the 7 new tests, plus 8 existing ones checked the same way (rows 9, 11, 13,
  16, 17).
- Device-only, covered by a manual step: rows 4, 8, 9 (view), 10, 11 (resize), 24 (timing); row 12 still has no
  device to run on.
