# ADR-0024: The owner's monitors go back to their places, unless the owner moved them

Status: Accepted · 2026-12-22 · Amends [ADR-0021](0021-vdd-control-through-windows.md) (it supersedes one point, "a running engine does put the earlier state back after a session, also if the layout changed during it", for the places of the owner's monitors; the rest stands)

## Context
Windows places the owner's monitors when the virtual one comes (extending from a duplicate) and when it goes (the first two removal requests of ADR-0021), and may choose other places than before. The marker file kept only the kind of layout, so after a killed engine a monitor that had moved this way stayed there (#162).

Putting it back must not undo a move the owner made. ADR-0021 protects those only after a kill, and only if the engine did not note the layout again meanwhile: a tablet that reconnects makes it note the owner's move as its own.

## Decision
1. The engine knows the places of the owner's monitors from before Vetro, and the marker file keeps them too. Once the virtual monitor is off, a monitor that is elsewhere goes back there, by an exact layout without the save flag. If Windows refuses, only the log says so. The marker stays at version 1: a file without places, from an earlier engine, is still understood.
2. **A move by the owner is never undone, neither after a kill nor at a normal stop.** After each of its own changes the engine remembers where the owner's monitors are. If they are elsewhere at its next change (a session that takes the monitor, or its removal), somebody else moved them: the places they have now replace the earlier ones, and the exact earlier layout is not used any more. The monitor then goes back as after a kill: off, Windows' duplicate, or left on.
3. The places are not used, and Windows decides, when:
   - the monitors are not exactly the same, or two would overlap;
   - they would not all touch, as one group joined by shared edges (a corner is not enough): the owner put a monitor on the far side of the virtual one, or a monitor became smaller. Without the virtual monitor there would be a hole that the mouse cannot cross;
   - no monitor of the owner's is at the origin (the owner made the virtual one the primary): without the virtual monitor those places mean nothing;
   - an engine was killed before it could note the layout: a place may then be the owner's choice.

While the virtual monitor is the only screen (lid closed) nothing is compared, as in ADR-0021.

## Consequences
- A monitor plugged in or out during a session counts as a move too, and so does a move that Windows makes by itself after the engine has noted the layout. That errs on the side of leaving monitors where they are.
- **Limit:** only places are compared. If the owner changes only the resolution or refresh rate of a monitor during a session, and the virtual monitor was a duplicate or extended before Vetro, a normal stop still brings the earlier mode back (ADR-0021).
- **Limit:** after an owner's move, a virtual monitor that was extended before Vetro stays on in the tablet's mode, and one that duplicated a monitor goes off if there are several others.
- **Limit:** after a kill, with several other monitors and the virtual one duplicating one of them before Vetro, that one comes back in its own mode. If its size differs, another monitor's earlier place can overlap it or leave a gap, and then they stay where Windows put them.
- What Windows does with the places on real hardware is not measured yet: manual steps 57b to 57d (`docs/manual-tests/m1.md`).
