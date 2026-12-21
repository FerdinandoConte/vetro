//! Touch and pen injection on the host (ARCHITECTURE section 5.4, ADR-0009).
//!
//! - [`Tracker`]: the platform-neutral half. It turns the client's [`PointerEvent`]s, already
//!   checked field by field when they were decoded (section 7.1), into injection frames, and
//!   enforces what decoding cannot: at most [`MAX_TOUCHES`] contacts and one pen, no event for
//!   a contact that is not down, client timestamps that never go back, and every contact the
//!   system saw go down ends with an up or a cancel ([`Tracker::cancel_all`]).
//! - [`Injector`]: the platform seam. Windows: [`win::Synthetic`] (`CreateSyntheticPointerDevice`
//!   + `InjectSyntheticPointerInput`, all the `unsafe` of this crate).
//!
//! [`PointerEvent`]: vetro_protocol::messages::PointerEvent
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

#[cfg(any(test, kani))]
mod invariants;
mod track;
#[cfg(windows)]
pub mod win;

pub use track::{Counts, HOLD_REFRESH, Tracker};

use std::fmt;

/// Touch contacts injected at once (Windows touch screens report up to 10).
pub const MAX_TOUCHES: usize = 10;

/// Full pen pressure on the Windows scale.
pub const MAX_PRESSURE: u32 = 1024;

/// The virtual monitor's rectangle on the desktop, in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// The desktop pixel for a wire position (0 = left/top edge, 65535 = right/bottom edge):
    /// the first and the last pixel of the rectangle are the two ends, rounded to nearest.
    pub fn map(&self, x: u16, y: u16) -> (i32, i32) {
        (
            axis(self.left, self.width, x),
            axis(self.top, self.height, y),
        )
    }
}

fn axis(origin: i32, size: u32, v: u16) -> i32 {
    let span = u64::from(size.saturating_sub(1));
    let off = (span * u64::from(v) + 32_767) / 65_535;
    // `off` < 2^32, so it fits an i64; saturate at the end of the desktop's coordinate range.
    i32::try_from(i64::from(origin) + off as i64).unwrap_or(i32::MAX)
}

/// What a touch contact does in one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Down,
    /// Still in contact (also a contact that did not move: every frame lists them all).
    Move,
    Up,
    /// Palm rejection, a system gesture or a session end: no click.
    Cancel,
}

/// One touch contact in a frame. `slot` is the injection id, `0..MAX_TOUCHES`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Touch {
    pub slot: u32,
    pub x: i32,
    pub y: i32,
    pub phase: Phase,
}

/// What the pen does in one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenPhase {
    Down,
    Move,
    /// Lifted and out of range: a pen still in range comes back as [`PenPhase::Hover`] (Android
    /// sends a hover enter), and one lifted away quickly never stays hovering on the PC.
    Up,
    Cancel,
    /// In range, not touching.
    Hover,
    /// Out of range.
    Leave,
}

/// One pen sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pen {
    pub x: i32,
    pub y: i32,
    pub phase: PenPhase,
    /// `0..=MAX_PRESSURE`.
    pub pressure: u32,
    /// Degrees, -90..=90; positive is to the right (x) and towards the user (y).
    pub tilt_x: i32,
    pub tilt_y: i32,
    /// Degrees, 0..360.
    pub rotation: u32,
    pub barrel: bool,
    /// The eraser end.
    pub eraser: bool,
}

/// An injection the system refused (Windows: the error code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The platform's injection calls. One instance per session, used by one thread.
pub trait Injector {
    /// The rectangle of the monitor named `name` (Windows: `\\.\DISPLAYn`) right now; `None`
    /// when it is not on the desktop.
    fn monitor_rect(&mut self, name: &str) -> Option<Rect>;

    /// One touch frame: every contact the system has down, plus the new ones.
    fn touch(&mut self, frame: &[Touch]) -> Result<(), Error>;

    fn pen(&mut self, pen: &Pen) -> Result<(), Error>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ends_of_the_range_are_the_first_and_the_last_pixel() {
        let r = Rect {
            left: -2960,
            top: 100,
            width: 2960,
            height: 1848,
        };
        assert_eq!(r.map(0, 0), (-2960, 100));
        assert_eq!(r.map(65_535, 65_535), (-1, 100 + 1847));
        assert_eq!(r.map(32_768, 32_768), (-2960 + 1480, 100 + 924));
    }

    #[test]
    fn a_degenerate_or_far_rectangle_does_not_overflow() {
        let zero = Rect {
            left: 5,
            top: 5,
            width: 0,
            height: 0,
        };
        assert_eq!(zero.map(65_535, 65_535), (5, 5));
        let far = Rect {
            left: i32::MAX - 10,
            top: 0,
            width: u32::MAX,
            height: 1,
        };
        assert_eq!(far.map(65_535, 0).0, i32::MAX);
    }
}
