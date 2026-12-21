# ADR-0023: A firewall rule scoped to the tethering adapter replaces the Private profile step

Status: Accepted · 2026-12-21 (owner chose the scoped rule) · Amends [ADR-0022](0022-tethering-route-owner-step.md) (decision 2, the Private profile only; the interface metric step and the rest of ADR-0022 stand)

## Context
ADR-0022 decision 2 has the owner run one admin line, with tethering on, that sets the tethering adapter's network to Private and its interface metric to 500. It assumed Windows keeps both settings per adapter and network.

The first USB live run (issue #28, lead comment of 2026-12-21) showed that only half of this holds:
- The interface metric is kept per adapter: with tethering on again, the same adapter still had metric 500.
- The network profile is not. Each new tethering session shows up as a **new** Windows network ("Rete N", a higher number each time), and Windows makes every new network Public. The Private category set once is lost at the next session. The likely cause is that the tablet picks a new tethering gateway and subnet each session (Android 11 and later), so Windows sees a new network identity; not confirmed.
- The engine's firewall rule, created by the Windows prompt, covers Private networks only (ARCHITECTURE §8). On the Public tethering network the tablet is blocked, and the HIL harness stops a USB run.

Asking the owner to run the Private line at every session is bad for the product. The owner chose a firewall rule instead.

## Decision
1. The owner creates **one** inbound firewall rule, once per PC, in an administrator PowerShell (`docs/it/GUIDA.md`, 14 quater):
   `New-NetFirewallRule -DisplayName 'Vetro (cavo USB)' -Direction Inbound -Action Allow -Protocol UDP -Program '<engine path>' -Profile Public -InterfaceAlias '<tethering adapter>' -RemoteAddress LocalSubnet`
   It replaces the Private profile step. The interface metric step of ADR-0022 stays as it is.
2. The rule is scoped on every axis Windows Firewall offers here:
   - **Program:** only `vetro-engine.exe` at the given path. No other program gains anything.
   - **Protocol:** UDP only. The engine listens on UDP only: QUIC on 47800 and mDNS on 5353. No TCP port is opened.
   - **Profile:** Public only. On Private networks the prompt's rule already applies; this rule adds nothing there.
   - **Interface:** only the tethering adapter instance. The alias (for example `Ethernet 2`) is only used to create the rule: Windows stores the condition as the adapter instance (`IF={GUID}`), which stays the same across tethering sessions, while the network identity changes.
   - **Remote address:** `LocalSubnet`, the subnet of the interface the packet arrives on, so on the cable only the tablet's tethering subnet.
3. `tools/hil/run-hil.ps1` checks the rule before a USB run when the tethering network is Public, read only (`Get-NetFirewallApplicationFilter` and the port, interface and address filters of the rules found). It goes on when an enabled inbound Allow rule for the engine path of the run covers Public, UDP, that adapter and the local subnet (or any address). Otherwise it stops with the Italian message and the exact `New-NetFirewallRule` line, filled in with the adapter's current alias and the real engine path. When the run's engine is a build under `.claude\worktrees` (a copy that measures a PR), it prints no rule and asks for a run from the main project folder instead: worktree builds get no firewall rules (#125). It also stops when an enabled inbound Block rule for the engine covers Public, UDP and that adapter, because Block wins over Allow in Windows Firewall. The script never creates or changes a firewall rule.
4. The engine still never asks for elevation and never changes network or firewall settings (ADR-0022 decision 3).

## Security
The opening is narrow. Wi-Fi networks in cafés, trains or the campus are still Public, and on them the engine stays blocked: they arrive on the Wi-Fi adapter, which the rule does not name. On the cable, the only thing reachable is the engine's UDP sockets, and only from the tethering subnet, that is from the tablet itself. That is the same surface ARCHITECTURE §8 already accepts on a Private network: the quinn/rustls handshake on the QUIC port and the `mdns-sd` parser on 5353. A device that is not paired and has no live token fails at the TLS handshake, and the setup limits bound what it can cost.

What is left:
- Another device that Windows puts on the same adapter instance (for example a second phone of the same model on the same USB port) would get the same opening. It is still limited to the engine, behind pinned mutual TLS (ADR-0008).
- The rule is tied to the program path. Anyone who can write `vetro-engine.exe` at that path can already run code as the owner, so the path adds no new risk.

## Consequences
- One admin step per PC, which lasts across tethering sessions. The interface metric step of ADR-0022 lasts too, so the cable needs no admin step after the first time.
- Not covered, and reported again by the HIL harness with the right line:
  - **A new adapter instance:** a different tablet, or the same one on a USB port where Windows creates a new adapter instance, needs its own rule.
  - **A new engine path:** the rule names one path, the main project folder's build. A worktree build that measures a PR is a different program to the firewall and gets no rule (#125): USB runs go from the main folder, and the harness says so. The installed path is M1-15's job (issue #29): the installer runs as administrator anyway and can add this rule for its own path (option 3 of the lead's comment on #28), through a later ADR if it changes this one.
- The engine log does not report a missing rule; the HIL harness does. The tray warning belongs to the UI phase, as in ADR-0022.
- ARCHITECTURE §8, §9, §11 and §17 R3, GUIDA 14 quater and the M1 manual tests describe the rule. ADR-0022's status line points here.

## Alternatives
- **Run the Private line at every tethering session** (option 1 on #28): no firewall change, but an admin step each time the cable is used. Rejected: bad for the product.
- **The installer adds the rule** (option 3): the right long-term place, since the installer is elevated once anyway. It needs M1-15 and covers only the installed path, so it comes later, on top of this decision.
- **A rule for every Public network** (no interface or address scope): one line, but it opens the engine on every café and campus network. Rejected.
- **Allow the engine on TCP too:** the engine has no TCP listener. Rejected: it would open a surface for nothing.

## Per il proprietario

**Il problema:** ogni volta che accendi il Tethering USB, Windows vede il cavo come una rete **nuova** ("Rete 5", "Rete 6", ...) e la segna come **Pubblica**. L'impostazione "Privata" che avevi messo non resta, e il firewall blocca il tablet.

**La soluzione che hai scelto (la 2):** una regola del firewall, creata da te una volta sola in PowerShell come amministratore. Lascia passare **solo** il motore di Vetro, **solo** dal cavo del tablet (la scheda di rete del cavo, per esempio "Ethernet 2"), **solo** dagli indirizzi del tablet e **solo** il tipo di traffico che Vetro usa (UDP). Sulle reti pubbliche vere, come il Wi-Fi del bar o dell'università, Vetro resta bloccato come prima. La riga che mette Internet sul Wi-Fi (la "metrica 500") resta uguale e Windows se la ricorda.

**Quando va rifatta:** solo se cambi tablet o se Windows crea una scheda nuova per il cavo. In quei casi la prova via cavo si ferma e ti scrive la riga esatta da incollare. Il motore installato avrà la sua regola dall'installer (tappa M1-15). Le copie di lavoro di Claude (`.claude\worktrees`) non hanno mai una regola: se una prova via cavo parte da lì, si ferma e chiede di lanciarla dalla cartella principale del progetto, senza darti righe da incollare.

**Cosa ti chiedo:** niente: hai scelto questa strada il 21 dicembre 2026 e hai già creato la regola.
