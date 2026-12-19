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
- **Vetro never asks Windows to save a layout** (`SDC_SAVE_TO_DATABASE` is not used): the modes Windows keeps for the owner's monitors are theirs. Windows still keeps a record of its own. In the first live run (2026-12-19, from "PC screen only") the layout it reports as saved (`QDC_DATABASE_CURRENT`) was the extended one while the virtual monitor was on, and the starting one again once it was off.
  - Microsoft's documentation calls an exact layout without the save flag temporary, and says the Win+P presets read the record. It does not say which calls write it. Our reading: the presets and the removal set the *kind* of layout (Win+P), exact layouts do not. The spike's `--run` checks it with a mode switch alone.
  - So going back sets the kind first (the Win+P preset, or the removal), then the exact layout. What has to hold, and the spike checks, is that the record is the starting one again once the monitor is back.
  - A restart while the monitor is on (an engine that was killed) may come back with it on. The marker below should still work if the target ids and modes survive a restart (not measured; its layout text has no adapter ids, which change at a restart). If the restart brings another layout, the monitor stays on (Win+P).
- **Taking the monitor off**, three requests in order: the other monitors' paths without modes and `SDC_TOPOLOGY_SUPPLIED`, so that Windows uses the modes it keeps for them; if it has never shown them on their own, the same paths with `SDC_USE_SUPPLIED_DISPLAY_CONFIG`, so that it picks the best ones, as the documentation advises; last, the other monitors in their current modes. Copying the current modes comes last because while the virtual monitor duplicates the panel, the panel runs in a mode both can show. The first run's second request also set the refresh rate to 0/0, and Windows refused it with error 87 (invalid parameter); the rate is now left as it is, and `--validate` tests both.
- **The monitor goes back to how Vetro found it:** off, a duplicate, or extended. Within one engine run that is the exact layout. A killed engine cannot do it, and today a kill is the installed engine's normal end, so the next engine start does. What it needs survives in a marker file (`%LOCALAPPDATA%\Vetro\virtual-monitor-on`): the state before Vetro, and the layout Vetro made.
  - The file is written before the first change, updated after each one, and deleted once the monitor is back. A failed create or removal keeps it, so later sessions know the monitor is Vetro's.
  - At start: if it was off, it is taken off; if it was a duplicate, Windows' duplicate preset is applied (the exact layout does not survive the process; with several other monitors, or if Windows refuses, the monitor goes off); if it was extended, it stays on.
  - **After a kill, a layout that is no longer the one Vetro made is never changed.** The next engine compares every monitor's place and mode; on any difference it deletes the file and takes the layout as the owner's. (A running engine does put the earlier state back after a session, also if the layout changed during it.) While the virtual monitor is the only screen (lid closed) there is nothing to compare: the file stays as it is and the engine tries again every 10 s. A session that starts in that time uses the monitor, which still counts as Vetro's.
  - One exception: an engine killed during a change (about a second) could not note the layout. The same holds for longer, until the next change, if noting it failed (the layout unreadable, the disk full); a failed write is logged. If the monitor is extended at the next start, it counts as Vetro's.
  - A file that is damaged or of another version says nothing: the desktop stays as it is and the file is deleted. A file that cannot be opened stops the create, and is tried again.
- **One program at a time changes the displays** (a named object per logon session, `DisplayLock`): the engine holds it while it runs with the virtual monitor, the spike tool for each run.
- A removal that fails is tried again every 10 s until it works or a session takes the monitor. With the laptop's lid closed the virtual monitor can be the only screen, and then it has to stay.
- The modes the driver offers are set by the owner-run `tools/vdd-admin.ps1`. A client mode that is not among them is refused with a message that names the command to run.
- The same script replaces `C:\VirtualDisplayDriver` with a new folder owned by Administrators: full access for Administrators and SYSTEM, read for Users and LOCAL SERVICE. The earlier folder moves inside it unchanged, and `-Undo` moves it back. The script never changes the ACL or owner of something that already exists, because any program could have planted a link there. The engine's user gets no write access, because the engine does not need it.

## Consequences
- Between sessions Windows still lists a disconnected display. Win+P or Display settings can turn it on by hand, and the engine leaves it on then.
- A tablet with another resolution needs one administrator step before its first session.
- Any local program can still crash the driver host through the driver's own pipe. We cannot fix that from outside; it can end a session, not raise privileges as far as the source shows.
- Upstream PR 533 (zero monitors, attach and detach commands; open) would allow a real unplug. It would fit behind the `VirtualDisplay` trait.
- **Limit:** a missing driver or a mode that is not offered closes the session with code 4 (host error), the same as an encoder that failed. The tablet therefore retries 5 times (about 15 s) although it cannot succeed, and can only say "PC error". The reason is in the engine's log and, through the IPC `Status.problem`, in the tray window. Telling the tablet needs a new close code, a protocol change: [issue 88](https://github.com/FerdinandoConte/vetro/issues/88).
- **Limit:** with three or more monitors and the virtual one duplicating another before Vetro, going back sets the kind of layout with Windows' Duplicate preset first, which for a moment duplicates every monitor, then the exact layout.
- **Limit:** a paired tablet that keeps reconnecting with alternating modes makes the screens flicker. Not bounded: changes never overlap, there is one session at a time, and unpairing the tablet stops it.
- **Limit:** a killed engine (Task Manager, logoff, a shutdown, the tray ending it, an uninstall) leaves the desktop extended until the next engine start. A kill is the installed engine's normal end, so a shutdown with the tablet connected, or within 10 s of it leaving, leaves Windows' record extended: the desktop comes back on a monitor nobody sees, until the engine starts at logon and puts it back (if the layout survived the restart, above). After an uninstall there is none: Win+P, "PC screen only" does it by hand.
- **Limit:** if the layout changed during a session (the owner moved the virtual monitor, or plugged one in) and the engine is then killed, the next start cannot tell this from a change after the kill, and leaves the monitor on. Win+P does it by hand. A stop command for the installed engine (tray half of M1-12) makes kills rare.
- To be confirmed by the live run of M1-8 before this is accepted: that Windows takes the exact mode, the times, and that the starting layout comes back.

## Alternatives
- Settings file plus `RELOAD_DRIVER`: crashes the driver host, and does not reload the file.
- Enable and disable the device per session: a real unplug, but it needs administrator rights every time, so a privileged service (v1.0, ADR-0011).
- Another IddCx driver with a working control interface: a new driver to vet and sign for; revisit if the live run fails.
