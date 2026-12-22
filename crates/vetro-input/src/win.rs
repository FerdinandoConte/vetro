//! Windows injection: one synthetic touch device (10 contacts) and one synthetic pen
//! (`CreateSyntheticPointerDevice`), fed with `InjectSyntheticPointerInput` (ADR-0009). No
//! administrator rights; UIPI keeps it out of elevated windows (section 5.4).
//!
//! Create [`Synthetic`] on the thread that injects: it makes that thread per-monitor DPI aware
//! (v2), so monitor rectangles and injected positions are both physical pixels whatever the
//! process's own awareness.
//!
//! Two behaviours measured on Windows 11 with `examples/inject_probe.rs` (2026-12-20):
//! - An injected `POINTER_FLAG_CANCELED` never reaches the window (it gets a plain up, which can
//!   complete a click), with `UP` or `UPDATE`, with or without `INRANGE`. Destroying the device
//!   while contacts are down does cancel them (`up` and `leave` with `CANCELED`). So a cancel
//!   replaces the device; touches the client still holds go down again on the new one.
//! - The eraser (`PEN_FLAG_INVERTED`, and `PEN_FLAG_ERASER` in contact) is ignored on a pen that
//!   touches down from out of range; it is seen when the inverted pen hovers first. So the pen
//!   always enters range (with the right end) before it touches.

use crate::{Error, Injector, MAX_TOUCHES, Pen, PenPhase, Phase, Rect, Touch};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_DEFAULT, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_INRANGE,
    POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO, POINTER_PEN_INFO,
    POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PEN_FLAG_NONE, PEN_MASK_PRESSURE,
    PEN_MASK_ROTATION, PEN_MASK_TILT_X, PEN_MASK_TILT_Y, POINTER_INPUT_TYPE, PT_PEN, PT_TOUCH,
    TOUCH_FLAG_NONE, TOUCH_MASK_NONE,
};
use windows::core::HSTRING;

/// One synthetic device; destroying it cancels whatever it still has down.
struct Device(HSYNTHETICPOINTERDEVICE);

impl Device {
    fn new(kind: POINTER_INPUT_TYPE, contacts: u32) -> Result<Self, Error> {
        // SAFETY: a plain call; the handle is owned by the `Device` from here on.
        unsafe { CreateSyntheticPointerDevice(kind, contacts, POINTER_FEEDBACK_DEFAULT) }
            .map(Self)
            .map_err(|e| Error(format!("CreateSyntheticPointerDevice: {e}")))
    }

    fn inject(&self, entries: &[POINTER_TYPE_INFO]) -> Result<(), Error> {
        // SAFETY: a live device of ours and initialised entries.
        unsafe { InjectSyntheticPointerInput(self.0, entries) }
            .map_err(|e| Error(format!("InjectSyntheticPointerInput: {e}")))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: created by `Device::new`, destroyed once, here.
        unsafe { DestroySyntheticPointerDevice(self.0) };
    }
}

/// The touch device (10 contacts) and the pen. Dropping it cancels everything still down.
pub struct Synthetic {
    touch: Option<Device>,
    /// Bit per slot the touch device has down.
    touch_down: u16,
    pen: Option<Device>,
    /// `Some(inverted)` while the pen device has the pen in range.
    pen_range: Option<bool>,
    buf: [POINTER_TYPE_INFO; MAX_TOUCHES],
}

impl Synthetic {
    /// Creates both devices and makes the calling thread per-monitor DPI aware (v2).
    ///
    /// The thread's priority is the caller's: the engine's input thread registers with MMCSS
    /// (section 10, #103). It no longer sets `THREAD_PRIORITY_HIGHEST`: MMCSS already raises a
    /// registered thread above it (into the real-time range), and if MMCSS is unavailable the
    /// capture thread runs at normal priority too, so input stays level with the video it acts on.
    pub fn new() -> Result<Self, Error> {
        // SAFETY: a plain call on the current thread; a failure leaves it as it was.
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        Ok(Self {
            touch: Some(Device::new(PT_TOUCH, MAX_TOUCHES as u32)?),
            touch_down: 0,
            pen: Some(Device::new(PT_PEN, 1)?),
            pen_range: None,
            buf: [POINTER_TYPE_INFO::default(); MAX_TOUCHES],
        })
    }

    fn pen_entry(p: &Pen, phase: PenPhase, inverted: bool) -> POINTER_TYPE_INFO {
        let mut flags = PEN_FLAG_NONE;
        if p.barrel {
            flags |= PEN_FLAG_BARREL;
        }
        if inverted {
            flags |= PEN_FLAG_INVERTED;
            if matches!(phase, PenPhase::Down | PenPhase::Move) {
                flags |= PEN_FLAG_ERASER;
            }
        }
        let contact = matches!(phase, PenPhase::Down | PenPhase::Move);
        POINTER_TYPE_INFO {
            r#type: PT_PEN,
            Anonymous: POINTER_TYPE_INFO_0 {
                penInfo: POINTER_PEN_INFO {
                    pointerInfo: info(PT_PEN, 0, p.x, p.y, pen_flags(phase)),
                    penFlags: flags,
                    penMask: PEN_MASK_PRESSURE
                        | PEN_MASK_ROTATION
                        | PEN_MASK_TILT_X
                        | PEN_MASK_TILT_Y,
                    pressure: if contact { p.pressure } else { 0 },
                    rotation: p.rotation,
                    tiltX: p.tilt_x,
                    tiltY: p.tilt_y,
                },
            },
        }
    }
}

/// `pointerFlags` for each phase (cancels are device replacements, see the module docs).
fn touch_flags(p: Phase) -> POINTER_FLAGS {
    match p {
        Phase::Down => POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        Phase::Move => POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        Phase::Up | Phase::Cancel => POINTER_FLAG_UP,
    }
}

fn pen_flags(p: PenPhase) -> POINTER_FLAGS {
    match p {
        PenPhase::Down => POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        PenPhase::Move => POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
        PenPhase::Up => POINTER_FLAG_UP,
        PenPhase::Hover => POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE,
        PenPhase::Leave | PenPhase::Cancel => POINTER_FLAG_UPDATE,
    }
}

fn info(kind: POINTER_INPUT_TYPE, id: u32, x: i32, y: i32, flags: POINTER_FLAGS) -> POINTER_INFO {
    POINTER_INFO {
        pointerType: kind,
        pointerId: id,
        pointerFlags: flags,
        ptPixelLocation: POINT { x, y },
        ..Default::default()
    }
}

/// The desktop rectangle of the display named `name` (`\\.\DISPLAYn`); `None` when it is
/// not on the desktop. Physical pixels on a per-monitor-aware (v2) thread.
pub fn monitor_rect(name: &str) -> Option<Rect> {
    let mut m = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let name = HSTRING::from(name);
    // SAFETY: a live NUL-terminated name and `m` with its size set.
    if !unsafe { EnumDisplaySettingsW(&name, ENUM_CURRENT_SETTINGS, &mut m) }.as_bool() {
        return None;
    }
    // SAFETY: for a display device Windows fills the position member of the union.
    let pos = unsafe { m.Anonymous1.Anonymous2.dmPosition };
    Some(Rect {
        left: pos.x,
        top: pos.y,
        width: m.dmPelsWidth,
        height: m.dmPelsHeight,
    })
    .filter(|r| r.width > 0 && r.height > 0)
}

impl Injector for Synthetic {
    fn monitor_rect(&mut self, name: &str) -> Option<Rect> {
        monitor_rect(name)
    }

    fn touch(&mut self, frame: &[Touch]) -> Result<(), Error> {
        if frame.iter().any(|t| t.phase == Phase::Cancel) {
            // The old device goes first, so its contacts are cancelled before any new down.
            self.touch = None;
            self.touch_down = 0;
            self.touch = Some(Device::new(PT_TOUCH, MAX_TOUCHES as u32)?);
        }
        let dev = self.touch.as_ref().ok_or(Error("no touch device".into()))?;
        let mut n = 0;
        let mut down = self.touch_down;
        for t in frame.iter().take(MAX_TOUCHES) {
            let bit = 1u16 << t.slot.min(15);
            let held = self.touch_down & bit != 0;
            let phase = match t.phase {
                // A contact the device does not have (it was just replaced) goes down again.
                Phase::Down | Phase::Move if !held => Phase::Down,
                Phase::Up | Phase::Cancel if !held => continue,
                p => p,
            };
            if phase == Phase::Up {
                down &= !bit;
            } else {
                down |= bit;
            }
            self.buf[n] = POINTER_TYPE_INFO {
                r#type: PT_TOUCH,
                Anonymous: POINTER_TYPE_INFO_0 {
                    touchInfo: POINTER_TOUCH_INFO {
                        pointerInfo: info(PT_TOUCH, t.slot, t.x, t.y, touch_flags(phase)),
                        touchFlags: TOUCH_FLAG_NONE,
                        touchMask: TOUCH_MASK_NONE,
                        ..Default::default()
                    },
                },
            };
            n += 1;
        }
        if n > 0 {
            dev.inject(&self.buf[..n])?;
            self.touch_down = down;
        }
        Ok(())
    }

    fn pen(&mut self, p: &Pen) -> Result<(), Error> {
        if p.phase == PenPhase::Cancel {
            self.pen = None;
            self.pen_range = None;
            self.pen = Some(Device::new(PT_PEN, 1)?);
            return Ok(());
        }
        let dev = self.pen.as_ref().ok_or(Error("no pen device".into()))?;
        let enters = matches!(p.phase, PenPhase::Down | PenPhase::Hover);
        if enters && self.pen_range == Some(!p.eraser) {
            // The other end: out of range first, so Windows sees the flip.
            dev.inject(&[Self::pen_entry(p, PenPhase::Leave, !p.eraser)])?;
            self.pen_range = None;
        }
        if p.phase == PenPhase::Down && self.pen_range.is_none() {
            dev.inject(&[Self::pen_entry(p, PenPhase::Hover, p.eraser)])?;
            self.pen_range = Some(p.eraser);
        }
        dev.inject(&[Self::pen_entry(p, p.phase, p.eraser)])?;
        self.pen_range = (!matches!(p.phase, PenPhase::Leave | PenPhase::Up)).then_some(p.eraser);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Windows is told for each phase, in the constants of its headers.
    #[test]
    fn entries_carry_the_contact_to_windows() {
        for (phase, want) in [
            (Phase::Down, 0x1_0006), // DOWN, INRANGE, INCONTACT
            (Phase::Move, 0x2_0006), // UPDATE, INRANGE, INCONTACT
            (Phase::Up, 0x4_0000),
        ] {
            assert_eq!(touch_flags(phase).0, want, "{phase:?}");
        }
        let pen = Pen {
            x: -5,
            y: 7,
            phase: PenPhase::Down,
            pressure: 900,
            tilt_x: 30,
            tilt_y: -20,
            rotation: 359,
            barrel: true,
            eraser: true,
        };
        for (phase, inverted, flags, pen_flags, pressure) in [
            // BARREL, INVERTED and, in contact, ERASER.
            (PenPhase::Down, true, 0x1_0006, 7, 900),
            (PenPhase::Move, false, 0x2_0006, 1, 900),
            (PenPhase::Hover, true, 0x2_0002, 3, 0),
            (PenPhase::Up, false, 0x4_0000, 1, 0),
            (PenPhase::Leave, false, 0x2_0000, 1, 0),
        ] {
            let e = Synthetic::pen_entry(&pen, phase, inverted);
            assert_eq!(e.r#type, PT_PEN);
            // SAFETY: `pen_entry` fills the pen member of the union.
            let p = unsafe { e.Anonymous.penInfo };
            let at = p.pointerInfo.ptPixelLocation;
            assert_eq!((p.pointerInfo.pointerType, at.x, at.y), (PT_PEN, -5, 7));
            assert_eq!(p.pointerInfo.pointerFlags.0, flags, "{phase:?}");
            assert_eq!((p.penFlags, p.pressure), (pen_flags, pressure), "{phase:?}");
            assert_eq!((p.rotation, p.tiltX, p.tiltY), (359, 30, -20));
            assert_eq!(p.penMask, 0xF, "pressure, rotation and both tilts are set");
        }
        assert_eq!(info(PT_TOUCH, 3, 0, 0, POINTER_FLAG_UP).pointerId, 3);
    }
}
