# Architecture Decision Records

One file per decision. Format: Status · Context · Decision · Consequences · Alternatives. A decision changes only through a new ADR that supersedes the old one (the old file gets `Status: Superseded by ADR-XXXX`).

| ADR | Decision |
|---|---|
| [0001](0001-strategy-new-rust-core.md) | New Rust core that reuses components, not a fork of Sunshine/Apollo |
| [0002](0002-platform-scope.md) | Windows host + Android client first; Linux Wayland in v2 |
| [0003](0003-virtual-display-vdd.md) | Virtual monitor through Virtual Display Driver (MIT) |
| [0004](0004-capture-dda-damage.md) | Desktop Duplication, damage-driven encoding, client-side cursor |
| [0005](0005-encoding.md) | FFmpeg behind an `Encoder` trait; codec negotiation; 4:2:0 first |
| [0006](0006-transport-quic.md) | QUIC (quinn) with datagrams, custom congestion control, FEC |
| [0007](0007-usb-strategy.md) | USB tethering in M1, AOA in M2, failover in M3, no bonding |
| [0008](0008-security-pairing.md) | Mandatory QR pairing and pinned mutual TLS on every transport |
| [0009](0009-input-injection.md) | Native touch and pen injection on a dedicated stream |
| [0010](0010-android-client.md) | Android 11+, Rust core via JNI, zero-copy decode, latency-first |
| [0011](0011-host-processes.md) | Headless engine + Tauri tray UI as separate processes |
| [0012](0012-latency-slo-measurement.md) | Latency SLOs, per-stage telemetry, HIL performance gate |
| [0013](0013-out-of-scope.md) | Out of scope: offloading, audio mixing, bonding, X11 |
| [0014](0014-licensing-distribution.md) | MIT OR Apache-2.0, free forever, signed releases, no telemetry |
| [0015](0015-development-process.md) | Local Claude Code agents with quality gates and an ask-first autopilot |
| [0016](0016-aoa-on-windows.md) | AOA on Windows needs a one-time driver install; M2 AOA conditional on a pre-spike (Proposed) |
| [0017](0017-vdd-bundled-not-installed.md) | The installer bundles VDD but does not install the driver (amends 0003) |
| [0018](0018-hil-gate-rule.md) | HIL gate rule: SLO cap plus a noise-aware threshold from a five-run baseline and one confirming rerun (amends 0012) |
| [0019](0019-frame-numbering-never-restarts.md) | Frame numbering never restarts within a stream; the client does not detect restarts |
| [0020](0020-own-minimal-ffmpeg-build.md) | Own minimal, reproducible LGPL FFmpeg build in CI, full linked closure in the notices (refines 0005, 0014) |
| [0021](0021-vdd-control-through-windows.md) | Control the virtual monitor through the Windows display configuration (amends 0003, 0017) |
| [0022](0022-tethering-route-owner-step.md) | The engine reports a stolen default route; the owner fixes it once (amends 0007) |
| [0023](0023-tethering-firewall-rule.md) | A firewall rule scoped to the tethering adapter replaces the Private profile step (amends 0022) |
| [0024](0024-the-owners-monitor-moves-stay.md) | The owner's monitors go back to their places, unless the owner moved them (amends 0021) |
| [0025](0025-add-the-virtual-monitor-to-the-present-layout.md) | The virtual monitor is added to the present layout, not turned on with Win+P's "Extend" (amends 0021) |
| [0026](0026-same-encoder-state.md) | HIL runs in different encoder states (shrunken P-frames) are not compared (amends 0018; Proposed) |
