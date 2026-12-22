# Deletion audit (#131, goal 2)

Goal from the owner: "delete half the codebase without breaking anything". Read by the lead as: delete as much as is *safe*, measured, not forced to 50 %. This file is the measurement. Measured on `main` at `1ef0a4f` (2026-12-21).

**Result (updated 2026-12-22): no way was found to delete half the codebase without breaking anything. The experiment in §5 deleted 1,229 pieces of code one at a time; what could really be deleted is 39 lines of product code and 38 of duplicated test helpers, done in PRs #142 and #166. Another 3.8 % (about 1,465 lines) can go once named events happen (§3). Nothing found suggests 50 % can be reached without removing features or tests.** Sections 1 to 4 are the first measurement, of 2026-12-21, with corrections marked.

## 1. Lines per area

Counted over files tracked by git (`.rs .kt .kts .ps1 .sh .js .html .css`; Markdown, JSON, TOML and lock files excluded). A Rust file is split at its `#[cfg(test)] mod`; files under `tests/`, `fuzz/` and `hw_tests.rs` count as tests, `examples/` as examples. Kotlin and script files are not split into code, comments and blanks, so their whole count is under "code".

| Area | Code | Comments | Blank | Tests | Examples | Total |
|---|---:|---:|---:|---:|---:|---:|
| android | 1,422 | – | – | 541 | 0 | 1,963 |
| apps/tray | 960 | 80 | 76 | 666 | 0 | 1,782 |
| crates/vetro-client | 2,020 | 657 | 226 | 2,420 | 0 | 5,323 |
| crates/vetro-display | 873 | 147 | 87 | 473 | 732 | 2,312 |
| crates/vetro-encode | 1,827 | 442 | 152 | 1,104 | 106 | 3,631 |
| crates/vetro-engine | 2,824 | 560 | 264 | 5,201 | 0 | 8,849 |
| crates/vetro-input | 585 | 121 | 56 | 466 | 597 | 1,825 |
| crates/vetro-ipc | 527 | 136 | 58 | 314 | 0 | 1,035 |
| crates/vetro-protocol | 1,185 | 323 | 150 | 1,230 | 109 | 2,997 |
| crates/vetro-transport | 1,142 | 246 | 166 | 900 | 224 | 2,678 |
| tools (scripts) | 1,959 | – | – | 0 | 0 | 1,959 |
| tools/hil | 2,470 | 181 | 128 | 1,482 | 0 | 4,261 |
| **All** | **17,794** | **2,893** | **1,363** | **14,797** | **1,768** | **38,615** |

Shares: product code with its comments 57.1 %, tests 38.3 %, examples 4.6 %. Tests are never cut, so half the codebase would be 81 % of everything that is not a test.

## 2. Dead-code checks and what they found

`tokei`, `cargo-udeps`, `cargo-machete` and a nightly toolchain are not installed (installs are the owner's step), so each Rust and PowerShell check below was done with git, `cargo tree` and short Python scripts over `git ls-files`; Android also ran its own lint. Their method is given so the numbers can be checked again.

| Check | Method | Finding |
|---|---|---|
| Private dead code | rustc's `dead_code` lint, enforced by `cargo clippy --all-targets -- -D warnings` in CI | Nothing. One `allow`: `crates/vetro-encode/src/lib.rs:18` `#[cfg_attr(not(windows), allow(dead_code))] mod retry`, needed because the retry is only called on Windows. |
| Unused `pub` items (rustc does not warn) | Every `pub fn/struct/enum/trait/const/static/type` in non-test code; its name counted as a word in non-test Rust and Kotlin code | No item is unused *(corrected by §5: a name count misses a method whose name another type also has, `HostSession::rtt` and `Tracker::rect`, and a function only its own test calls, `paired_hosts`; all three are deleted)*. Six are used only by tests or examples: `socket_addrs` (client discovery, deleted in PR #142), `buffered_bytes` (reassembly, PR #82's file), `send_raw`, `accept_stream`, `send_raw_datagram` (transport test hooks that send malformed input to the trust boundary) and `with_vdd_primary` (only `vdd_spike`, see §3). About 40 lines together; the transport hooks are how the security tests reach the boundary, so they stay. |
| Unused dependencies | Each entry in each crate's `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]` and target tables, searched as an identifier in that crate's Rust files; workspace dependencies against the crates that inherit them | None unused. |
| Duplicate dependency versions | `cargo tree --workspace --duplicates` | Only third-party transitive pairs (`base64`, `getrandom`, `jni-sys`, `miniz_oxide`, …). Not our code; removing them means changing or dropping a direct dependency. |
| Duplicated code | Sliding window of 8 normalised non-blank, non-comment lines over all Rust files | About 1 % of the code. Largest repeats: the `ServerCertVerifier`/`ClientCertVerifier` method pairs in `vetro-transport/src/verify.rs` (each trait needs its own, security code), the engine tests' engine-plus-paired-client setup (8 sites, each with a different config), the test helpers `field` (4 copies), `scratch` (3) and `unhex` (2), and the 15-line `Clock` in both `vetro-client/src/clock.rs` and `vetro-engine/src/source.rs`. |
| Scripts and examples nobody calls | Every file in `tools/` and every `examples/` target, searched in CI workflows, scripts, Cargo manifests, ARCHITECTURE, ADRs, milestones and guides | All are referenced. Three are measuring tools for risks or checks that are still open (§3). |
| Superseded designs | `TODO`, `superseded`, `legacy`, `deprecated`, `shortcut:` markers; ADRs that removed a mechanism | The only superseded mechanism on `main` is the client-side numbering restart detection, which PR #82 removes (ADR-0019); it is counted there, not here. The MF encoder backend looks like a candidate but is in the ADR-0020 build on purpose: `Backend::for_vendor` picks it for any GPU that is not Intel, NVIDIA or AMD. PR #33 (M0-5 spike) is open and not on `main`: 0 lines. |
| Android: unused resources and strings | `gradlew lintDebug` (AGP lint, `UnusedResources` and `UnusedIds` on by default), 2026-12-21 | None. The app has one resource, `res/xml/data_extraction_rules.xml`, used by the manifest; text lives in Kotlin, there is no `strings.xml`. Lint's 14 warnings are none about unused code: `UseKtx` (3), `GradleDependency` (2), `ClickableViewAccessibility` (2), `InlinedApi` (`MotionEvent.FLAG_CANCELED` is API 33, min SDK 30: on Android 11 and 12 the flag reads as never set), `DiscouragedApi` (fixed orientation, ignored from Android 16), `DataExtractionRules`, `MissingApplicationIcon`, `AndroidGradlePluginVersion`, `NewerVersionAvailable`, `ObsoleteLintCustomCheck`. |
| Android: unused Kotlin declarations | Android lint has no unused-declaration check (that is an IDE inspection), so: every `fun/class/object/val/var/interface` in `src/main` that is not `override` or `external`, its name counted as a word in `src/main` Kotlin and the manifest | One: `VetroCore.STATE_FAILED` (1 line). Not deleted: it is the Kotlin copy of the JNI state value 4 (`crates/vetro-client/src/android/mod.rs:100`), shown by the `else` branch of `StreamActivity.refresh`; removing it hides a value of the JNI contract. |
| PowerShell functions nothing calls | Every `function Name` in the 13 tracked `.ps1` files (70 functions), its name searched case-insensitively in all `.ps1`, `.rs`, `.toml`, `.yml` and `.md` files | None: every function is called at least once besides its definition. |

## 3. Candidates

| # | Candidate | Lines | Why it could go | What covers it | Risk if removed now | Can go when |
|---|---|---:|---|---|---|---|
| 1 | `crates/vetro-display/examples/vdd_spike.rs`, `Layout::with_vdd_primary`, the example's `[[example]]` and dev-dependency tables | ~753 | R5 is settled (ADR-0021) | It holds its own test (`test = true`: the restore after a killed parent) | High. It is the only tool that measures R10 (`--primary`, DWM rate with the virtual monitor primary). R10 is open and waits for the owner's decision on making the virtual monitor primary; if the answer is yes, `with_vdd_primary` moves into the engine instead. | R10 is closed by the owner's decision |
| 2 | `crates/vetro-input/examples/inject_probe.rs` and its dev-dependency table | ~604 | M1-10 is done | The measured numbers in ARCHITECTURE §5.4 come from it | Medium. M1-10's device checks are still pending, and the probe is the only way to measure again what Windows delivers after a Windows update. | M1 is tagged and the ARCHITECTURE input numbers are frozen |
| 3 | `tools/spikes/aoa-probe.ps1` | 108 | M0-7 spike, already recorded in ADR-0016 | The ADR's evidence | Medium. ADR-0016 is still Proposed and M2 starts with an AOA pre-spike that can reuse it. | ADR-0016 is accepted or replaced at the M2 pre-spike |
| 4 | Engine test helpers `field`, `scratch`, `unhex` into one `tests/common/mod.rs` | ~30 net | Same bodies in 2–4 files | Every engine test still runs | Low for behaviour, but the files are the ones goals 3 and 4 and #130 add tests to now: a merge conflict for each. | **Done in PR #142** (29 lines net) |
| 5 | One `Clock` instead of two | ~15 | Same 15 lines in client and engine | Client and engine tests | Low, but the only shared crate is `vetro-protocol`, which is the wire format; a clock does not belong there. Not recommended. | Not planned |
| | **Total still to go (1 to 3)** | **~1,465** | | | | |

Not candidates, though large: the HIL harness (`tools/hil`, 4,268 lines, the ADR-0018 performance gate), `tools/vdd-admin.ps1` (656, the owner's one administrator step), the tray (1,795, M1-12), the comments (2,893 lines, 13 % of product code: `SAFETY:` notes, measured numbers and section references that reviews depend on), and every test.

## 4. Numbers

| | Lines | Share of all 38,615 | Share of the 23,818 non-test lines |
|---|---:|---:|---:|
| Safe to delete on 2026-12-21, by this method | 0 | 0 % | 0 % |
| Deleted in PRs #142 and #166 after the experiment (§5) | 77 | 0.2 % | 0.2 % (39 lines) |
| Can go when the events in §3 happen (1–3) | ~1,465 | 3.8 % | 6.2 % |
| Needed for 50 % | 19,308 | 50 % | 81 % |

Why it is below 50 %: 38 % of the lines are tests, which are never cut. The rest has no unused item, no unused dependency and about 1 % duplication, and every script and example is called from CI, the HIL, an ADR or a guide. The code is small because each milestone was written against acceptance criteria and reviewed for scope; there is no dead layer to remove. Reaching 50 % would mean removing features the milestones require (for example the tray, the HIL gate, input injection), which is not "without breaking anything".

## 5. Deletion experiment (2026-12-22)

The checks above look for names nobody uses. This one deletes code and asks the tests. `cargo-mutants` 27.1.0 replaces one function body at a time with a trivial value (or removes one match arm or one struct field), builds, and runs the tests, on GitHub runners ([`mutants.yml`](../../.github/workflows/mutants.yml)). "Noticed" means a named test failed or hung.

**Runs.** [50944320663](../../../../actions/runs/50944320663) (commit `84e812c`): all 1,229 deletions, first against their own crate's tests on Linux, then the survivors against every crate's tests on Linux, then on Windows. [50979449957](../../../../actions/runs/50979449957): 205 of the 212 that had timed out, with a 300 s limit (cancelled before the last 7, which had all hung in a named test in the first run and count as hangs). [50988150705](../../../../actions/runs/50988150705) (commit `a138644`): the survivors again, after the changes of PR #142. [51038198966](../../../../actions/runs/51038198966): only the functions that PR #166 tests, on Windows, each against its own crate's tests.

**Correction to the first run.** Its job `own (4)` is shown as cancelled because it hit the 58-minute limit, but all 100 of its deletions had finished. Its second and third stages had a real fault: the automatic 60 s limit cut off suites that were still passing (a passing suite takes up to 126 s). It reported 59 survivors; the true number was 226. The workflow now allows 300 s there.

| Result | Deletions |
|---|---:|
| Tested | 1,229 |
| Did not compile, so says nothing (unviable) | 320 |
| Noticed: a named test failed | 648 |
| Noticed: a named test hung (counted apart: a hang is a failure in CI, but it does not say what broke) | 35 |
| Survived | 226 |

**What happened to the 226 survivors:**

| Group | Deletions | Decision |
|---|---:|---|
| Missing test | 106 | Tests added in PR #142 (85) and PR #166 (21); a run shows that a test now fails for each |
| Unneeded code | 4 | Deleted: `HostSession::rtt`, `Tracker::rect`, a field equal to its default, and the text of `ReassemblyError` (the client only counts a bad datagram; no product code printed it) |
| Unneeded, not deleted here | 5 | `Layout::validate` and `with_vdd_primary` go with candidate 1; `Reassembler::buffered_bytes` serves only tests (the file was being changed in another task) |
| Needs hardware or a desktop session | 89 | Virtual monitor, screen capture, encoder, pen and touch injection, tray window. CI runners do not have them, so no test there exercises this code. Not shown to be needed, and not shown to be unneeded |
| Needs a real network | 11 | mDNS browse and advertise, LAN addresses, default route. `tests/discovery.rs` (ignored in CI) is the test for most of them; it was not run here |
| Equivalent or not observable | 11 | Same value (`root_hint_subjects`), `Debug` text a trait requires, log lines, freed handles, thread priority, tables built earlier or later (`warm_up_fec`), a telemetry stream read only to free its window |

No survivor is listed any more as only lacking a test. The other groups come from reading the code, not from a run, so an entry can be wrong: `Lib::err` (2 deletions, FFmpeg's error text) was under "needs hardware" but needs only the FFmpeg files, which CI has; it is now tested.

**By crate.** Lines are non-test Rust source with comments, at `84e812c`. "Protected" counts the lines of functions in which at least one deletion was noticed (after the new tests).

| Crate | Lines | Tested | Noticed | Noticed after new tests | Still survive | Unviable | Protected | Product lines deleted | Duplicate test-helper lines deleted | Can go later |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| apps/tray | 917 | 74 | 45 | 0 | 15 | 14 | 417 (45 %) | 0 | 0 | 0 |
| crates/vetro-client | 2,920 | 168 | 84 | 9 | 9 | 66 | 894 (30 %) | 16 | 0 | 0 |
| crates/vetro-display | 1,110 | 135 | 61 | 3 | 45 | 26 | 295 (26 %) | 0 | 0 | ~753 (candidate 1) |
| crates/vetro-encode | 2,421 | 109 | 50 | 20 | 23 | 16 | 416 (17 %) | 0 | 0 | 0 |
| crates/vetro-engine | 3,650 | 235 | 146 | 16 | 7 | 66 | 1,753 (48 %) | 0 | 29 | 0 |
| crates/vetro-input | 764 | 62 | 37 | 11 | 10 | 3 | 329 (43 %) | 4 | 0 | ~604 (candidate 2) |
| crates/vetro-ipc | 724 | 54 | 42 | 2 | 2 | 8 | 293 (40 %) | 0 | 0 | 0 |
| crates/vetro-protocol | 1,660 | 94 | 55 | 14 | 2 | 22 | 479 (28 %) | 14 | 0 | 0 |
| crates/vetro-transport | 1,556 | 157 | 67 | 8 | 3 | 78 | 411 (26 %) | 4 | 0 | 0 |
| tools/hil | 2,137 | 141 | 96 | 23 | 0 | 21 | 1,241 (58 %) | 1 | 9 | 0 |
| **All** | **17,859** | **1,229** | **683** | **106** | **116** | **320** | **6,528 (36 %)** | **39** | **38** | **~1,357** |

**The answer to "delete half the codebase without breaking anything": not done, and no way to do it was found.** The lines that could really go are 39 of product code (0.2 %) and 38 of duplicated test helpers. Besides the code above, `DiscoveredHost::socket_addrs` and `paired_hosts` went: tests noticed their deletion, but only their own tests called them (`paired_hosts` was replaced by `BrowseEvent.Found.refresh` in Kotlin).

**What this proves.** At least 6,528 of 17,859 product lines (36 %) sit in functions that cannot be emptied without a test noticing. It is a lower bound.

**What it does not prove.**
- It does not prove that the other 64 % is needed: those lines are types, constants, imports, comments, unviable deletions and code only hardware can check. By itself the experiment does not rule out that half of the product code could go; together with §2 (no unused item found) and the rule that tests stay (§4), it found nothing near that.
- "Noticed" means tested, not used by the product: `paired_hosts` was noticed.
- A deletion is one function at a time. It says nothing about removing a whole feature together with its tests.
- Not covered: Kotlin, the Android-only Rust (`vetro-client/src/android`), PowerShell scripts, examples, benches.

## 6. How to measure again

- Deletion experiment: run the `Deletion experiment` workflow by hand (about 50 jobs, one to two hours). It is not a required check.
- Lines: `git ls-files` with the extensions above; each file read with `splitlines()` (the total equals `git ls-files ... | xargs cat | wc -l`: 38,615); a Rust file splits at the first `#[cfg(test)]` line followed by `mod`.
- Unused `pub` items: collect `^\s*pub(\(...\))?\s+(fn|struct|enum|trait|const|static|type)\s+NAME` from non-test code and count `\bNAME\b` in non-test Rust and Kotlin code; a count of 1 is the definition alone.
- With the tools installed (owner's step, not needed for this audit): `cargo machete`, and `cargo +nightly udeps --workspace --all-targets`.
