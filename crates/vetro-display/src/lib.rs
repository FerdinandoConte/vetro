//! Virtual display control (ARCHITECTURE sections 5.1 and 12, ADR-0021).
//!
//! - [`VirtualDisplay`]: the platform seam. The engine adds the 10 s grace period around it.
//! - Windows: [`vdd::Vdd`] drives the Virtual Display Driver's monitor through the Windows
//!   display configuration, which needs no administrator rights.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

#[cfg(windows)]
pub mod vdd;

use std::fmt;

/// A display mode, refresh in whole Hz as Windows lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

impl Mode {
    /// The client's mode: panels report rates such as 119.998 Hz, Windows lists 120.
    pub fn from_mhz(width: u32, height: u32, refresh_mhz: u32) -> Self {
        Self {
            width,
            height,
            refresh_hz: refresh_mhz.saturating_add(500) / 1000,
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{}@{}", self.width, self.height, self.refresh_hz)
    }
}

/// The virtual monitor while it is part of the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// The output's device name (Windows: `\\.\DISPLAY5`); capture (M1-9) finds it by this.
    pub name: String,
    /// LUID of the GPU that renders it (`HighPart << 32 | LowPart`): the encoder must run there.
    pub adapter_luid: u64,
}

/// Where the virtual monitor is, as the owner would choose it with Win+P.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    /// Off.
    PanelOnly,
    /// A copy of another monitor.
    Duplicate,
    /// Its own part of the desktop.
    Extend,
}

/// The desktop at one moment.
#[derive(Clone)]
pub struct Snapshot {
    pub preset: Preset,
    /// Every monitor's place and mode. Equal texts mean the same desktop, also in another process.
    pub layout: String,
    /// The virtual monitor is the only active one, as with the laptop's lid closed.
    pub only: bool,
    /// Where the owner's monitors are: `(target id, x, y)`, in a fixed order. Turning the virtual
    /// monitor on or off can move them (#162). Unlike `exact`, another process can use it.
    pub places: Vec<(u32, i32, i32)>,
    /// To go back to exactly this. Only within the process that took the snapshot.
    #[cfg(windows)]
    exact: Option<vdd::Layout>,
}

impl Snapshot {
    /// What is known of a desktop that another process saw.
    pub fn new(preset: Preset, layout: impl Into<String>) -> Self {
        Self {
            preset,
            layout: layout.into(),
            only: false,
            places: Vec::new(),
            #[cfg(windows)]
            exact: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The driver is not installed, or its device is disabled.
    DriverMissing,
    /// The driver's mode list is fixed when its device starts.
    ModeNotOffered {
        wanted: Mode,
        offered: Vec<Mode>,
    },
    /// Removing the virtual monitor would leave the PC without any screen.
    OnlyDisplay,
    Os(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DriverMissing => f.write_str(
                "the Virtual Display Driver is not installed or is disabled \
                 (administrator step: tools/vdd-admin.ps1); --no-vdd runs without it",
            ),
            Self::ModeNotOffered { wanted, offered } => {
                write!(f, "the virtual monitor does not offer {wanted} (it offers")?;
                for m in offered {
                    write!(f, " {m}")?;
                }
                write!(
                    f,
                    "); add it with the administrator step tools/vdd-admin.ps1 -Apply -Mode {wanted}"
                )
            }
            Self::OnlyDisplay => f.write_str("the virtual monitor is the only active display"),
            Self::Os(what) => f.write_str(what),
        }
    }
}

impl std::error::Error for Error {}

/// One virtual monitor. `create` and `remove` block: Windows takes up to seconds to change the
/// desktop. The caller keeps the [`Snapshot`] from before the first `create`; nothing is remembered
/// here, so an engine that starts after a crash works the same way.
pub trait VirtualDisplay: Send {
    /// The desktop now (changes nothing).
    fn state(&self) -> Result<Snapshot, Error>;

    /// Puts the monitor on the desktop in `mode`, or switches it to `mode` if it is there
    /// already; changes nothing when it already runs in `mode`. On an error the previous
    /// layout is restored, as far as Windows allows ([`VirtualDisplay::state`] tells).
    fn create(&mut self, mode: Mode) -> Result<Monitor, Error>;

    /// Puts the monitor back to how it was `before`: off, a copy, or its own part of the desktop.
    /// `Ok` when it is off already.
    fn remove(&mut self, before: &Snapshot) -> Result<(), Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_refresh_rounds_to_the_rate_windows_lists() {
        for (mhz, hz) in [
            (120_000, 120),
            (119_998, 120),
            (59_940, 60),
            (60_000, 60),
            (u32::MAX, u32::MAX / 1000),
        ] {
            assert_eq!(Mode::from_mhz(2960, 1848, mhz).refresh_hz, hz, "{mhz} mHz");
        }
    }

    #[test]
    fn a_missing_mode_names_the_mode_and_the_fix() {
        let m = |hz| Mode {
            width: 2960,
            height: 1848,
            refresh_hz: hz,
        };
        let e = Error::ModeNotOffered {
            wanted: m(90),
            offered: vec![m(60), m(120)],
        }
        .to_string();
        assert!(
            e.contains("2960x1848@60 2960x1848@120")
                && e.ends_with("vdd-admin.ps1 -Apply -Mode 2960x1848@90"),
            "{e}"
        );
    }
}
