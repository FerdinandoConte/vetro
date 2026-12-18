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

/// One virtual monitor. `create` and `remove` block (Windows takes up to seconds to change the desktop)
/// and read the real state, so they also work on a monitor a crashed engine left behind.
pub trait VirtualDisplay: Send {
    /// Whether the monitor is on the desktop now, whoever put it there (changes nothing).
    fn is_on(&self) -> Result<bool, Error>;

    /// Puts the monitor on the desktop in `mode`, or switches it to `mode` if it is there
    /// already; changes nothing when it already runs in `mode`. On an error the previous
    /// layout is restored, as far as Windows allows ([`VirtualDisplay::is_on`] tells).
    ///
    /// `ours`: if the monitor is on already, it is one that Vetro turned on and could not remove
    /// yet, not the owner's. `remove` then takes it off instead of putting it back.
    fn create(&mut self, mode: Mode, ours: bool) -> Result<Monitor, Error>;

    /// Undoes `create`: takes the monitor off the desktop, or, if it was already on before the
    /// first `create`, puts the layout of that moment back. Without an earlier `create` it takes
    /// the monitor off. `Ok` when it is not there.
    fn remove(&mut self) -> Result<(), Error>;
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
