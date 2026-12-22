//! Vetro encoder abstraction and FFmpeg backends (ARCHITECTURE section 5.3, ADR-0005).
//!
//! - [`Encoder`]: the platform seam (section 12). The engine's encoded source drives one.
//! - [`backend`]: which FFmpeg encoder runs per GPU vendor, its mandatory low-latency options,
//!   and codec negotiation. Pure data, tested everywhere.
//! - [`rate`]: delay-based rate control from the client's `LinkFeedback` (sections 7 and 9).
//! - [`Capture`]: the screen side of the same seam (section 5.2), and [`cursor`]: pointer shapes
//!   turned into the protocol's cursor.
//! - Windows: [`ffmpeg::FfmpegEncoder`] (FFmpeg loaded at run time, D3D11 zero-copy input),
//!   [`d3d11`] (device by adapter LUID, GPU test pattern) and [`dda`] (Desktop Duplication on
//!   that device, converted on the GPU into the encoder's surface), and [`mmcss`] (the MMCSS
//!   registration of the engine's hot-path threads, section 10).
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

pub mod backend;
pub mod cursor;
pub mod rate;
#[cfg_attr(not(windows), allow(dead_code))]
mod retry;

#[cfg(windows)]
mod awake;
#[cfg(windows)]
pub mod d3d11;
#[cfg(windows)]
pub mod dda;
#[cfg(windows)]
mod ffi;
#[cfg(windows)]
pub mod ffmpeg;
#[cfg(windows)]
pub mod mmcss;

pub use backend::Backend;
pub use vetro_protocol::messages::Profile;

use std::time::Duration;
use vetro_protocol::messages::CursorShape;

/// What the encoder is opened for: the negotiated profile and the client's display mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub profile: Profile,
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub bitrate_kbps: u32,
}

/// An encoder failure; the message says which step failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// Turns GPU surfaces into encoded frames, one access unit per call (no B-frames, one frame in
/// flight, ARCHITECTURE section 5.3).
pub trait Encoder: Send {
    /// The input picture the caller draws into (Windows: an NV12 D3D11 texture slice).
    type Surface;

    /// Hands a free input surface to `fill`, which must write the whole picture (on the GPU),
    /// then encodes it into `out` (cleared first). `force_keyframe` makes it an IDR. Returns
    /// whether the frame is a keyframe.
    fn encode(
        &mut self,
        fill: &mut dyn FnMut(&Self::Surface),
        force_keyframe: bool,
        out: &mut Vec<u8>,
    ) -> Result<bool, Error>;

    /// Retargets the bitrate for the next frames (rate control).
    fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error>;

    fn bitrate_kbps(&self) -> u32;

    /// Replaces the encoder with a new one of the same settings, after a failed
    /// [`Encoder::encode`] left it in an unknown state (QSV: an empty bitstream). Its first frame
    /// is an IDR. Cold: blocks for as long as opening an encoder takes (about 200 ms for QSV).
    fn reset(&mut self) -> Result<(), Error>;
}

/// What one wait on the screen gave (ARCHITECTURE section 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// The picture did not change (the pointer may have: see [`Pointer::moved`]).
    Idle,
    /// The picture changed: [`Capture::fill`] draws the new one.
    Frame,
    /// Windows shows the secure desktop (a UAC prompt, the PIN or password prompt; not the Win+L
    /// lock screen, which is captured), which this process may not capture: no pictures until
    /// it goes. Capture keeps trying by itself.
    Unavailable,
}

/// The pointer as capture last saw it. Capture sets the `*_changed` flags; the caller clears them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pointer {
    /// Hotspot position in the captured monitor's pixels (may be off it).
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub moved: bool,
    /// The newest shape; `width == 0` until the first.
    pub shape: CursorShape,
    pub shape_changed: bool,
}

impl Default for Pointer {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: false,
            moved: false,
            shape: CursorShape {
                width: 0,
                height: 0,
                hotspot_x: 0,
                hotspot_y: 0,
                rgba: Vec::new(),
            },
            shape_changed: false,
        }
    }
}

/// A monitor's picture and pointer (ARCHITECTURE section 12: one implementation per platform).
pub trait Capture: Send {
    /// What [`Capture::fill`] draws into: the encoder's input surface.
    type Surface;

    /// Waits up to `timeout` for the screen to change and updates `pointer`. `Err`: capture cannot
    /// go on (the GPU was reset, the monitor changed size or went away).
    fn next(&mut self, timeout: Duration, pointer: &mut Pointer) -> Result<Tick, Error>;

    /// Draws the newest picture into `surface`, on the GPU. Valid after the first
    /// [`Tick::Frame`], and again for the same picture (a keyframe on a still screen).
    fn fill(&mut self, surface: &Self::Surface) -> Result<(), Error>;
}

#[cfg(all(test, windows))]
mod hw_tests;
