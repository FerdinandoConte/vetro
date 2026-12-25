# Vetro

**Your Android tablet as a real extended monitor for your Windows PC — native resolution, up to 120 Hz, touch and pen, over Wi-Fi or USB tethering, with measured latency.**

> Status: **pre-release, milestone M1** (the first usable version). It works end to end on the reference hardware, but there is **no signed installer yet** (see [Install](#install-and-run-m1-the-development-flow)).

## What it is
Vetro makes Windows see your tablet as a second monitor. The PC creates a virtual monitor in the tablet's native mode (2960×1848 at 120 Hz on the reference tablet), captures only what changes, encodes it with the PC's GPU and sends it to the tablet, which decodes it in hardware. Touch (up to 10 fingers) and pen (pressure, tilt, hover, barrel button, eraser) go back and drive the PC. A still desktop sends no frames at all.

- Rust on both sides (Kotlin only for the Android screens), open source, MIT or Apache-2.0.
- Pairing by QR code; the PC only accepts tablets it has paired with (mutual TLS over QUIC).
- Every latency number below comes from a reproducible measurement, never from a guess.

Why another one: existing options cap at 60 Hz, compress heavily, need developer options for USB, or are built for game streaming rather than for being a monitor. See [ARCHITECTURE.md](ARCHITECTURE.md) for how it is built and [docs/adr/](docs/adr/README.md) for why.

## What you need
- **PC:** Windows 11 on a recent GPU: Intel (Gen 9 or newer), NVIDIA (GTX 900 or newer, driver 531.61+) or AMD (RX 400 or newer). Anything else falls back to Media Foundation. Details in [ARCHITECTURE §16](ARCHITECTURE.md).
- **Tablet:** Android 11 or newer with a hardware H.264/HEVC decoder. Reference device: Samsung Galaxy Tab S8 Ultra (SM-X906B, 120 Hz).
- **Network:** PC and tablet on the same Wi-Fi (5 or 6 GHz recommended), with the PC's Wi-Fi set to a **Private** network. USB tethering works as an alternative once its one-time step is done (see [Known limitations](#known-limitations)).

## Install and run (M1: the development flow)
The signed installer is not published yet ([#29](https://github.com/FerdinandoConte/vetro/issues/29)). Until then you run Vetro from a checkout of this repository. The owner's plain-Italian version of these steps is [docs/it/GUIDA.md](docs/it/GUIDA.md) (sections 13 to 14 ter).

All commands run in PowerShell from the project folder.

1. **Toolchain.** Rust stable with the MSVC target and Visual Studio 2022 Build Tools (C++ workload). Details: [CONTRIBUTING.md](CONTRIBUTING.md).
2. **FFmpeg** (Vetro's own minimal LGPL build, [ADR-0020](docs/adr/0020-own-minimal-ffmpeg-build.md)):
   `powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-ffmpeg.ps1`
   It checks the SHA-256 and prints the command that sets `FFMPEG_DIR`; run it and open a new terminal. If it says the release is not published yet, the owner has to publish it first (GUIDA section 13).
3. **Virtual monitor driver** (one time; needs administrator rights, so you run it yourself):
   - `powershell -NoProfile -ExecutionPolicy Bypass -File tools\fetch-vdd.ps1` downloads and checks the pinned driver files; it installs nothing.
   - `powershell -NoProfile -ExecutionPolicy Bypass -File tools\vdd-admin.ps1` only prints what is there and what it would do.
   - In a PowerShell **opened as administrator**: the same command with ` -Apply` installs the driver, adds the tablet's modes and locks its settings folder. `-Undo` and `-RemoveDriver` reverse it ([ADR-0017](docs/adr/0017-vdd-bundled-not-installed.md)).
4. **Tablet app** (a debug APK, sideloaded, so Android may ask for permission and Play Protect may ask to scan it; see [troubleshooting](docs/troubleshooting.md#play-protect-asks-to-upload-the-app)). Download it from a successful CI run and install it with USB debugging on:
   `gh run download <run-id> --repo FerdinandoConte/vetro --name vetro-debug-apk --dir $env:TEMP\vetro-apk`
   `adb install -r $env:TEMP\vetro-apk\app-debug.apk`
5. **Start the engine** (the first time Windows shows the firewall prompt: tick **Private networks only**, see [troubleshooting](docs/troubleshooting.md#windows-firewall-prompt)):
   `cargo run -p vetro-engine --release -- --pair`
   It prints a `vetro://pair?...` line. That code is a secret that works once for 5 minutes: do not paste it anywhere. With no `--test-pattern` the tablet shows the virtual monitor's real desktop; add `--no-vdd --test-pattern gpu-bars` to test the video path without the driver.
6. **Pair.** Easiest is the tray window, which shows the pairing QR: `powershell -NoProfile -ExecutionPolicy Bypass -File tools\run-tray.ps1`, then **Pair**, **Show pairing code**, and scan it with the tablet's Vetro app. Next time the PC appears under **PCs on this Wi-Fi** and **Connect** is enough.
7. **Use it.** The tablet shows **Streaming** and a second monitor appears to the right of your screen. Three fingers on the tablet show or hide the status text. The monitor goes away 10 seconds after the tablet disconnects.

An **unsigned installer** (engine, tray, driver files and FFmpeg libraries, per user, no administrator rights) is built on every pull request as the `vetro-unsigned-installer` artifact; Windows SmartScreen warns about it because it is unsigned (GUIDA section 14 ter). The driver still needs the administrator step above.

To check an install by hand, follow [docs/manual-tests/m1.md](docs/manual-tests/m1.md).

## Measured latency
Source: a HIL run on the reference hardware (real tablet, real PC) of 2026-12-20, four valid runs on a quiet PC (two on `main` be5418e, two on the build with the drop counter, now merged), as posted on the [M1 tracking issue #14](https://github.com/FerdinandoConte/vetro/issues/14) and in [this comparison](https://github.com/FerdinandoConte/vetro/pull/119#issuecomment-7897573056). Conditions: **Wi-Fi**, test pattern `gpu-bars` (bars always moving), 2960×1848 at 120 Hz, 120 s per run, PC on AC power and idle (ADR-0012 validity rule).

| Stage (ms) | p50 | p99 |
|---|---|---|
| Encode (GPU) | 6.9 – 7.0 | 20.4 – 20.7 |
| Transport (Wi-Fi) | 4.6 – 5.2 | 10.6 – 33.5 |
| Decode (tablet) | 6.9 – 7.2 | 10.5 – 12.2 |
| **Total, capture to the tablet's render call** | **≈ 19 – 20** | **36 – 52** |

**This is not glass-to-glass.** "Total" runs from the start of capture to the moment the tablet hands the frame to its display; it leaves out the panel's own vsync wait and scan-out, so real glass-to-glass latency is higher (ARCHITECTURE R12). The glass-to-glass SLO for Wi-Fi is p50 ≤ 30 ms and p99 ≤ 80 ms ([ADR-0012](docs/adr/0012-latency-slo-measurement.md)); it is checked with a high-speed camera, and that camera measurement of Vetro has not been done yet. The p99 moves from run to run with the Wi-Fi tail.

**Over the cable (USB tethering).** Five valid runs of 2026-12-21 on `main` d66165c, `gpu-bars`, 2960×1848 at 120 Hz, 120 s per run, with the PC's own Wi-Fi disconnected ([the five runs](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7907778640), [per-stage tables](https://github.com/FerdinandoConte/vetro/issues/14#issuecomment-7922271673)):

| Stage (ms) | p50 | p99 |
|---|---|---|
| Encode (GPU) | 6.8 – 7.1 | 26.6 – 28.9 |
| Transport (USB) | 2.5 – 2.7 | 5.0 – 5.8 |
| Decode (tablet) | 8.0 – 8.1 | 11.7 – 12.9 |
| **Total, capture to the tablet's render call** | **17.9 – 18.2** | **40.1 – 43.1** |

The USB SLO is p50 ≤ 20 ms and p99 ≤ 40 ms (ADR-0012): p50 is within it, p99 is just over it in every run, mostly because of encode. Earlier runs labelled USB went over Wi-Fi and are not used.

Also measured live on the real desktop (2026-12-20, [#23](https://github.com/FerdinandoConte/vetro/issues/23)): a still desktop produces 0 frames, a moving window about 109 frames/s (lid closed, virtual monitor the only screen), capture p50 0.4 ms. Touch/pen injection on the PC takes p50 0.80 ms, p99 6.87 ms (last probe run on the PR head, [#24](https://github.com/FerdinandoConte/vetro/issues/24)).

## Known limitations
- **Administrator windows ignore touch and pen** (Task Manager, installers, UAC prompts): Windows blocks input from a normal program into them (UIPI). A privileged service lifts this later ([ADR-0009](docs/adr/0009-input-injection.md)).
- **Password, PIN and UAC screens are not shown:** Windows does not allow copying the secure desktop, so the tablet keeps the last picture and shows a banner until you close the prompt. While the PC is locked (Win+L) the tablet is black: Windows shows the lock screen only on the primary display.
- **No glass-to-glass number yet:** see above.
- **USB tethering** ([#28](https://github.com/FerdinandoConte/vetro/issues/28)) is merged and measured over the cable, but it has not yet been checked that Vetro picks the cable while the PC's Wi-Fi is also on. It needs one-time administrator steps: a setting so Windows does not send your Internet traffic through the tablet, and a firewall rule for the cable ([ADR-0023](docs/adr/0023-tethering-firewall-rule.md)).
- **The virtual monitor after a PC restart** with a tablet connected is not measured ([ADR-0021](docs/adr/0021-vdd-control-through-windows.md)). If a monitor nobody sees stays on, in **Settings**, **System**, **Display**, select the virtual monitor and choose **Disconnect this display**.
- **Unsigned for now:** the installer and the APK are not signed; releases wait for the owner's signing setup ([#29](https://github.com/FerdinandoConte/vetro/issues/29)).
- **Open M1 issues** that can affect you: [#86](https://github.com/FerdinandoConte/vetro/issues/86) (picture shape in unusual windows, device check pending), [#99](https://github.com/FerdinandoConte/vetro/issues/99) (picture after a session ends, device check pending), [#103](https://github.com/FerdinandoConte/vetro/issues/103) (thread priority), [#114](https://github.com/FerdinandoConte/vetro/issues/114) (USB bitrate), and the milestone's tracking issue [#14](https://github.com/FerdinandoConte/vetro/issues/14).
- **Not planned, ever:** using the tablet's RAM or CPU for the PC, audio mixing in both directions, USB plus Wi-Fi bonding, an X11 host. See [ADR-0013](docs/adr/0013-out-of-scope.md).

## Troubleshooting
[docs/troubleshooting.md](docs/troubleshooting.md): firewall prompt, "Connection failed", "PC error", "The PC is not ready", Play Protect, a stretched picture, a screen that turns off.

## Docs
- [Architecture](ARCHITECTURE.md) · [Decisions (ADRs)](docs/adr/README.md) · [Roadmap](ROADMAP.md) · [Milestones](docs/milestones/) · [Manual tests](docs/manual-tests/m1.md)
- Contributors working with AI agents: [CLAUDE.md](CLAUDE.md)

## Code signing policy
**Releases are not signed today.** The project intends to apply to the SignPath Foundation code signing program for open source. Until an application is accepted, every Windows installer built from this repository is unsigned and every APK is debug-signed.

- **What would be signed:** only the programs that GitHub Actions builds from the source in this repository. Third-party files (the FFmpeg libraries, the Virtual Display Driver) ship as they are and are not signed in Vetro's name.
- **Team and roles:** one maintainer, the repository owner, is author, reviewer and approver ([contributors](../../graphs/contributors)). Every change goes through a pull request with required CI checks, and a change from anyone else is merged only after the maintainer's review. Each signing request will need the maintainer's manual approval.
- **Accounts:** everyone with write access must use multi-factor authentication on GitHub, and on SignPath once there is an account.

### Privacy
Vetro has no user accounts, no usage reporting, no update check and no server of its own: its code sends nothing to the project or to any third party. What goes over the network:
- **Discovery:** while the engine runs, it announces itself on the local network (mDNS) with the PC's name, its IP addresses, the port, the protocol version and the fingerprint of its certificate. The tablet app listens for these announcements.
- **Between your PC and your paired tablet**, encrypted, with both sides checking each other's certificate (QUIC with TLS):
  - PC to tablet: the picture of the virtual monitor, the pointer's shape and position, the stream settings, whether Windows is showing a protected screen, and per-frame timing figures;
  - tablet to PC: its screen size, refresh rate and pixel density, the video formats it can decode, the one-time pairing code (first connection only), your touch and pen input, requests to resend a lost picture, clock-sync figures, and timing and link statistics (when each frame was received, decoded and shown; delay, loss and bandwidth).

What is written to disk:
- on the PC, in `%LOCALAPPDATA%\Vetro`: the PC's private key and certificate (`identity.bin`), the fingerprints of the paired tablets (`paired.json`), the maximum bitrate if you set one (`settings.json`), and, while the virtual monitor is on, a note of how your screens were arranged (`virtual-monitor-on`), so that it can be restored;
- on the PC, in `%LOCALAPPDATA%\dev.vetro.tray`: the browser data that WebView2 keeps for the tray window;
- on the tablet, in the app's private storage: its key and, for each paired PC, its certificate fingerprint, address and port;
- a timing log, only if you start the engine yourself with `--telemetry-out`.

The camera is used only to read the pairing QR code, on the tablet; no picture is saved.

Third-party components: the tray window is drawn by Microsoft Edge WebView2, which follows [Microsoft's privacy statement](https://privacy.microsoft.com/privacystatement), and the video is encoded by your GPU vendor's driver.

### What installing changes, and how to remove it
The installer installs for your user only, **adds Vetro to Windows startup** (turn it off in Settings, Apps, Startup) and downloads WebView2 from Microsoft if the PC does not have it. It does not install the virtual monitor driver: that is a separate step that needs administrator rights. While a tablet is connected, Vetro adds a second monitor and puts your screen layout back afterwards. To remove Vetro: Settings, Apps, Installed apps, **Vetro**, Uninstall. The PC's key and the pairings **stay** unless you tick the box that deletes the application data. To remove the driver, run `tools\vdd-admin.ps1 -RemoveDriver` as administrator; that script is in this repository, not in the installer.

## License
Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. "Vetro" and "Vetro Display" names and logo are not licensed for forks. Copyright Vetro contributors.
