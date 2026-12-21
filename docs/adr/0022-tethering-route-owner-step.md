# ADR-0022: The engine reports a stolen default route; the owner fixes it once

Status: Accepted · 2026-12-21 (owner chose option 2; proposed 2026-12-20) · Amends [ADR-0007](0007-usb-strategy.md) (decision 1, "keeps it from becoming the default route" only; the rest of ADR-0007 stands) · Decision 2's Private profile step amended by [ADR-0023](0023-tethering-firewall-rule.md) (accepted 2026-12-21): a new Public network each tethering session, so a scoped firewall rule replaces it; the metric step stands

## Context
ADR-0007 decision 1 says the engine detects the USB tethering interface **and keeps it from becoming the default route**. M1-14 (issue #28, PR #113) showed what that takes:
- The tablet's DHCP gives the PC a default gateway on the tethering adapter. Windows' automatic interface metric can then rank the cable above the Wi-Fi, so the PC's internet traffic goes through the tablet, over the link the stream uses (ARCHITECTURE §17, R3). If the tablet is on mobile data, that traffic also costs the owner data.
- The only fix on the PC is the adapter's interface metric (`Set-NetIPInterface -InterfaceMetric`) or its routes. Both need administrator rights. The same is true of the Private network profile the firewall rule needs (ARCHITECTURE §8).
- The engine runs unprivileged (ARCHITECTURE §5.5, ADR-0011). It cannot change either setting.
- Windows keeps both settings per adapter and per network identity, so one change normally lasts across reconnects. Whether that holds for the owner's tablet is part of the live check on issue #28.

## Decision
1. The engine **detects** the tethering adapter (driver name in the adapter description, the rule `tools/hil/run-hil.ps1` uses), **prefers** it (first in mDNS and in the pairing URI), and **reports** when it carries the default route while another network exists. The report is a log line with the exact command, written at engine start and when a pairing opens.
2. The **owner fixes it once**, with tethering on, in an administrator PowerShell: one line that sets the Private profile and an interface metric of 500 on every adapter whose description matches the tethering drivers (`docs/it/GUIDA.md`, 14 quater). The same section gives the line that undoes it.
3. The engine never asks for elevation and never changes network settings.

## Consequences
- The cable works with one admin step per PC (repeated only if Windows forgets the network), and the engine stays unprivileged.
- Until the owner runs the step, the stream works but the PC's internet can go through the tablet. The engine says so in its log; the HIL harness stops a USB run on a Public profile.
- The tray does not show the warning yet: the owner sees it in the engine log or through the HIL harness. Showing it in the tray belongs to the UI phase.
- ARCHITECTURE §9 and §17 R3 describe this; ADR-0007's status line points here.

## Alternatives
- **The engine fixes the metric itself:** it would need administrator rights on every run (a UAC prompt each time) or a privileged helper service. Both go against the unprivileged engine (ADR-0011) and the per-user installer (ARCHITECTURE §14). A service is planned for v1.0 for other reasons; if it comes, it could take this over through a new ADR.
- **Only document the step, no detection:** cheaper, but the owner would not know when Windows has forgotten the setting.

## Per il proprietario

**Il problema:** quando accendi il Tethering USB, il PC può decidere di andare su Internet **attraverso il tablet**, passando dal cavo che serve per il video. Il video ne soffre e, se il tablet usa i dati del telefono, li consuma. Per impedirlo bisogna cambiare un'impostazione di rete di Windows, e serve l'amministratore.

**Le due strade:**
1. **Lo fa il motore di Vetro:** dovrebbe chiedere i permessi di amministratore **a ogni avvio** (la finestra "Consentire a questa app di apportare modifiche?" ogni volta), oppure servirebbe un programma di Windows sempre acceso con permessi alti (un "servizio"). È più comodo all'inizio, ma è meno sicuro e va contro com'è fatto Vetro oggi (il motore gira senza permessi speciali).
2. **Lo fai tu una volta sola:** incolli una riga in PowerShell come amministratore, con il Tethering USB acceso (GUIDA, sezione 14 quater). Windows se lo ricorda. Il motore controlla e, se un giorno il problema torna, lo scrive nel suo registro con il comando da usare. C'è anche la riga per annullare tutto.

**Consigliata: la 2.** Costa un minuto, una volta per PC, e il motore resta senza permessi speciali.

**Cosa ti chiedo:** quando lo leggi, scrivi a Claude "accetto la 2" (oppure "preferisco la 1").
