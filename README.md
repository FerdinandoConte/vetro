# Vetro

**Your Android tablet as a real extended monitor for your Windows PC — native resolution, up to 120 Hz, touch and pen, over USB or Wi-Fi, with measured latency.**

> Status: **pre-alpha, milestone M0** (baseline and feasibility). Nothing to install yet.

## Why
Existing options cap at 60 Hz, compress heavily, need developer options for USB, or are built for game streaming rather than for being a monitor. Vetro aims to be a plug-in-and-it-is-a-screen experience, open source, with every latency claim backed by a reproducible measurement.

## Targets
| Link | Glass-to-glass p50 | p99 |
|---|---|---|
| USB | ≤ 20 ms | ≤ 40 ms |
| Wi-Fi 5/6 GHz | ≤ 30 ms | ≤ 80 ms |

## Known limitations
- Touch and pen do not reach windows that run as administrator (Task Manager, installers, UAC prompts): Windows blocks input from a normal program into them (UIPI). A privileged service lifts this later ([ADR-0009](docs/adr/0009-input-injection.md)).

## Docs
- [Architecture](ARCHITECTURE.md) · [Decisions (ADRs)](docs/adr/README.md) · [Roadmap](ROADMAP.md) · [Milestones](docs/milestones/)
- Contributors working with AI agents: [CLAUDE.md](CLAUDE.md)

## License
Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. "Vetro" and "Vetro Display" names and logo are not licensed for forks.
