# ADR-0025: The virtual monitor is added to the present layout, not turned on with Win+P's "Extend"

Status: Accepted · 2026-12-23 · Amends [ADR-0021](0021-vdd-control-through-windows.md) (it supersedes how *create* extends the desktop; the rest stands)

## Context
*Create* used `SetDisplayConfig` with `SDC_TOPOLOGY_EXTEND` when the virtual monitor was off or a copy, and then looked for the virtual monitor in the result. With a second monitor on the PC it was not there, and no session started (#202).

- [Microsoft's documentation](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setdisplayconfig): that flag asks for "the last extended configuration from the persistence database". Only if there is none does Windows work out one. The virtual monitor is always connected, so the owner's own extended layout, made while it was off, is that last configuration, and it does not have the virtual monitor in it.
- Read on the reference PC with its external monitor on (`QueryDisplayConfig`, nothing changed): the layout saved for the connected monitors is of the kind "extend" and has two monitors, the panel and the external one, the same as the active layout. So the preset sets what is already there. Among all possible paths the virtual monitor is listed and available, not active, on an adapter of its own with one source that nothing uses.

With only the laptop's panel there is no extended layout without the virtual monitor, which is why it worked there.

## Decision
1. *Create* reads all paths (`QDC_ALL_PATHS`), takes one to the virtual monitor from a source that no other monitor uses, and adds it to the present layout, with the other monitors' modes, places, rotations and order as they are (`SDC_USE_SUPPLIED_DISPLAY_CONFIG`, without the save flag). The Extend preset is not used for this any more.
2. The first request does not allow changes: Windows then takes the owner's monitors exactly as given or refuses. After a refusal the documentation asks for `SDC_ALLOW_CHANGES`, so the second request has it. If the owner's monitors are not the same afterwards, the create fails. The same holds for a new mode of a virtual monitor that is already extended (a session within the grace period).
3. A virtual monitor that is a copy of another one is first taken off (the removal of ADR-0021), because the copied monitor runs in a mode both can show and gets its own back that way. The others go back to their places (ADR-0024), and then point 1 applies.
4. When the previous layout cannot come back, not even in its kind, the virtual monitor goes off and the owner's stay on. If Windows refuses that too, the last resort is Win+P's "PC screen only", so that there is a screen. It turns external monitors off. No way was found that takes the virtual monitor off, leaves them on and is not one of the three removal requests: "Extend" and "Duplicate" may keep the virtual monitor. So it is used only when no external monitor is on. With one on, the virtual monitor stays on, and the engine tries the removal again every 10 s if the monitor was taken by a session.
5. If a create fails, the previous layout comes back as before, and the message, which the tray shows, says what to do in Windows' Display settings.

It still comes up unrotated and at the tablet's size, right of the others. A virtual monitor that is already extended keeps its path and only gets its mode.

## Consequences
- The other monitors do not move when a session starts, with one, two or more of them, also if some are copies of each other.
- A session start sets no preset any more. ADR-0021 saw presets change Windows' own record of the layout. The removal and the restore are unchanged.
- `QDC_ALL_PATHS` is documented as expensive. It is read once per create that turns the monitor on, more often (for up to 2 s) only while no free path shows.
- **Limit:** Windows' Extend preset is still used to put back a layout in which the virtual monitor was extended before Vetro, if somebody turned it off meanwhile. It can come back without it there, for the reason above; the exact layout is asked for next.
- **Limit:** a failure other than a missing driver or mode closes with code 4, which the tablet retries (ADR-0021). If the monitor was a copy, each try takes it off and puts it back.
- **Not measured yet:** what Windows does with the request on real monitors. The tests use a stand-in for Windows. The checks are manual steps 57e and 57f (`docs/manual-tests/m1.md`).

## Alternatives
- The preset first, and the own path only if the virtual monitor is missing: two ways to maintain, and the preset can move the owner's monitors, turn on one that was off, or turn one off.
- `SDC_TOPOLOGY_SUPPLIED` with the wanted paths: works only for a set of paths that Windows has shown before.
- `SDC_SAVE_TO_DATABASE`, so that the preset finds the layout next time: changes what Windows keeps for the owner's monitors (ADR-0021).
