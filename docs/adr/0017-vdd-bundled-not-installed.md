# ADR-0017: The installer bundles VDD but does not install the driver

Status: Accepted · 2026-12-11 · Amends ADR-0003 (the bundling and pinning stand; "install at install time" is replaced)

## Context
ADR-0003 has the installer install the pinned Virtual Display Driver, which needs administrator rights. The installer is per-user (Tauri NSIS `installMode: currentUser`): no UAC prompt, nothing under HKLM, so it can ship without a signed elevated component. Driver installation is a system change that the owner wants to do knowingly (CLAUDE.md, hard boundaries), and the VDD folder ACL has to be fixed in the same admin step (issue #22).

## Decision
- The installer copies the pinned VDD release (`tools/fetch-vdd.ps1`, SHA-256 verified, MIT notice included) into `<install folder>\vdd\` and never runs it.
- Installing the driver is a separate, explicit administrator step, prepared with M1-8 (VDD control) and documented in `docs/it/GUIDA.md`. Until it is done the engine runs with `--no-vdd` only.
- ADR-0003's other points stand: the pin, the MIT notice, control through VDD's own interface behind the `VirtualDisplay` trait.

## Consequences
- One more owner step (once per PC) before the first real session, but the installer needs no elevation and cannot leave a half-installed driver behind.
- Uninstalling Vetro does not remove the driver; removing it is the same separate admin step.
- A later elevated installer or service (v1.0, ADR-0011) may fold the step in; that needs its own ADR.

## Alternatives
- Elevated installer that installs the driver: one click for the user, but a UAC prompt on every update, an admin-signed installer for a per-user app, and a failure mode that touches the display stack.
