//! Analysis side of the HIL harness (ARCHITECTURE section 11, ADR-0012); `run-hil.ps1` drives
//! the build, the devices and the engine, then calls the `vetro-hil` binary. See `README.md`.

pub mod analyze;
pub mod parse;
pub mod probe;
pub mod report;
