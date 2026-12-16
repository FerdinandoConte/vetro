# ADR-0021: Control the virtual monitor through the Windows display configuration

Status: Proposed · 2026-12-16 · Amends [ADR-0003](0003-virtual-display-vdd.md) ("drive it from the engine through VDD's own configuration interface") and [ADR-0017](0017-vdd-bundled-not-installed.md) (the same point)

## Context
ADR-0003 left VDD's control interface to the M1 spike (R5). Read from the driver's source, `MttVDD/Driver.cpp` of release 25.7.23 (installed on the development PC) and 26.12.3 (pinned in `tools/fetch-vdd.ps1`); the points below are the same in both:
- **Settings file** `C:\VirtualDisplayDriver\vdd_settings.xml`: read only when the device starts (`VirtualDisplayDriverDeviceAdd` → `loadSettings`). A monitor count of 0 is turned into 1.
- **No removal:** the driver never reports a monitor departure. Only stopping the device unplugs the monitor, and that needs administrator rights. So does restarting it to load a changed settings file.
- **Pipe** `\\.\pipe\MTTVirtualDisplayPipe`: open to Everyone. The commands that reload the driver pass the pipe handle where a device object is expected; upstream issue 351 (open) shows `RELOAD_DRIVER` crashing the driver host. A reload would not read the settings file again either.

The engine must run unprivileged (ARCHITECTURE §5.5).

## Decision
- The driver's one monitor stays plugged in. For Vetro, **create** means extending the desktop onto it in the client's mode, and **remove** means taking it off the desktop, through `SetDisplayConfig` (what Win+P uses). Neither needs administrator rights.
- The engine never uses the driver's pipe and never writes its settings file.
- The modes the driver offers are set by the owner-run `tools/vdd-admin.ps1`. A client mode that is not among them is refused with a message that names the command to run.
- The same script restricts `C:\VirtualDisplayDriver`: full access for Administrators and SYSTEM, read for Users and LOCAL SERVICE. The engine's user gets no write access, because the engine does not need it.

## Consequences
- Between sessions Windows still lists a disconnected display. Win+P or Display settings can turn it on by hand; the engine takes it off again when it starts and after each session.
- A tablet with another resolution needs one administrator step before its first session.
- Any local program can still crash the driver host through the driver's own pipe. We cannot fix that from outside; it can end a session, not raise privileges as far as the source shows.
- Upstream PR 533 (zero monitors, attach and detach commands; open) would allow a real unplug. It would fit behind the `VirtualDisplay` trait.
- To be confirmed by the live run of M1-8 before this is accepted: that Windows takes the exact mode, the times, and that the starting layout comes back.

## Alternatives
- Settings file plus `RELOAD_DRIVER`: crashes the driver host, and does not reload the file.
- Enable and disable the device per session: a real unplug, but it needs administrator rights every time, so a privileged service (v1.0, ADR-0011).
- Another IddCx driver with a working control interface: a new driver to vet and sign for; revisit if the live run fails.
