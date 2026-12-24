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
use std::time::{Duration, Instant};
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
use windows::core::PCWSTR;

/// How long after a failed creation of a device the next one is tried. Not measured: long enough
/// that a creation that keeps failing costs the input thread nothing, short enough that the next
/// tap or so works again.
const RETRY: Duration = Duration::from_secs(1);

/// One synthetic device as Windows has it; a test puts its own in place.
trait Sys: Sized {
    fn new(kind: POINTER_INPUT_TYPE, contacts: u32) -> Result<Self, Error>;
    fn inject(&self, entries: &[POINTER_TYPE_INFO]) -> Result<(), Error>;
    fn log(line: &str) {
        eprintln!("vetro-input: {line}");
    }
}

/// One synthetic device; destroying it cancels whatever it still has down.
struct Device(HSYNTHETICPOINTERDEVICE);

impl Sys for Device {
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

/// A device that is made again when that failed before (#175).
struct Slot<D> {
    dev: Option<D>,
    kind: POINTER_INPUT_TYPE,
    contacts: u32,
    /// Set while creating it fails: not again before this.
    retry_at: Option<Instant>,
}

impl<D: Sys> Slot<D> {
    fn new(kind: POINTER_INPUT_TYPE, contacts: u32) -> Result<Self, Error> {
        Ok(Self {
            dev: Some(D::new(kind, contacts)?),
            kind,
            contacts,
            retry_at: None,
        })
    }

    /// Cancels what the device has down. The old one goes first, so its contacts are cancelled
    /// before any new down.
    fn replace(&mut self) -> Result<(), Error> {
        self.dev = None;
        self.make()
    }

    fn get(&mut self) -> Result<&D, Error> {
        if self.dev.is_none() {
            self.make()?;
        }
        self.dev.as_ref().ok_or(Error("no pointer device".into()))
    }

    /// At most one try per [`RETRY`] while it fails, and one log line per failure in a row.
    fn make(&mut self) -> Result<(), Error> {
        let now = Instant::now();
        if self.retry_at.is_some_and(|at| now < at) {
            return Err(Error("no pointer device".into()));
        }
        match D::new(self.kind, self.contacts) {
            Ok(d) => (self.dev, self.retry_at) = (Some(d), None),
            Err(e) => {
                if self.retry_at.is_none() {
                    let what = if self.kind == PT_PEN { "pen" } else { "touch" };
                    D::log(&format!(
                        "no {what} input until its device can be made again: {e}"
                    ));
                }
                self.retry_at = Some(now + RETRY);
                return Err(e);
            }
        }
        Ok(())
    }
}

/// The touch device (10 contacts) and the pen. Dropping it cancels everything still down.
pub struct Synthetic(Pointers<Device>);

struct Pointers<D> {
    touch: Slot<D>,
    /// Bit per slot the touch device has down.
    touch_down: u16,
    pen: Slot<D>,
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
        Pointers::new().map(Self)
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
/// not on the desktop. Physical pixels on a per-monitor-aware (v2) thread. Allocates nothing:
/// the engine asks before every batch.
pub fn monitor_rect(name: &str) -> Option<Rect> {
    let mut m = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // Windows' own limit for a display's name (`CCHDEVICENAME`), with the final NUL.
    let mut wide = [0u16; 32];
    for (i, c) in name.encode_utf16().enumerate() {
        *wide[..31].get_mut(i)? = c;
    }
    // SAFETY: a live NUL-terminated name and `m` with its size set.
    if !unsafe { EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut m) }
        .as_bool()
    {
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
        self.0.touch(frame)
    }
    fn pen(&mut self, p: &Pen) -> Result<(), Error> {
        self.0.pen(p)
    }
}

impl<D: Sys> Pointers<D> {
    fn new() -> Result<Self, Error> {
        Ok(Self {
            touch: Slot::new(PT_TOUCH, MAX_TOUCHES as u32)?,
            touch_down: 0,
            pen: Slot::new(PT_PEN, 1)?,
            pen_range: None,
            buf: [POINTER_TYPE_INFO::default(); MAX_TOUCHES],
        })
    }

    fn touch(&mut self, frame: &[Touch]) -> Result<(), Error> {
        if frame.iter().any(|t| t.phase == Phase::Cancel) {
            self.touch_down = 0;
            self.touch.replace()?;
        }
        let dev = self.touch.get()?;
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
            self.pen_range = None;
            return self.pen.replace();
        }
        let dev = self.pen.get()?;
        let enters = matches!(p.phase, PenPhase::Down | PenPhase::Hover);
        if enters && self.pen_range == Some(!p.eraser) {
            // The other end: out of range first, so Windows sees the flip.
            dev.inject(&[Synthetic::pen_entry(p, PenPhase::Leave, !p.eraser)])?;
            self.pen_range = None;
        }
        if p.phase == PenPhase::Down && self.pen_range.is_none() {
            dev.inject(&[Synthetic::pen_entry(p, PenPhase::Hover, p.eraser)])?;
            self.pen_range = Some(p.eraser);
        }
        dev.inject(&[Synthetic::pen_entry(p, p.phase, p.eraser)])?;
        self.pen_range = (!matches!(p.phase, PenPhase::Leave | PenPhase::Up)).then_some(p.eraser);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// What the fake system saw; a test has its own thread, so its own.
    #[derive(Default)]
    struct Seen {
        refuse: bool,
        tries: usize,
        lines: Vec<String>,
        flags: Vec<u32>,
    }

    thread_local!(static SEEN: RefCell<Seen> = RefCell::default());

    fn seen<T>(f: impl FnOnce(&mut Seen) -> T) -> T {
        SEEN.with_borrow_mut(f)
    }

    struct Fake;

    impl Sys for Fake {
        fn new(_: POINTER_INPUT_TYPE, _: u32) -> Result<Self, Error> {
            seen(|s| {
                s.tries += 1;
                if s.refuse {
                    Err(Error("refused".into()))
                } else {
                    Ok(Self)
                }
            })
        }
        fn inject(&self, entries: &[POINTER_TYPE_INFO]) -> Result<(), Error> {
            for e in entries {
                // SAFETY: every entry is filled as its type says, and both start with the info.
                let flags = unsafe {
                    if e.r#type == PT_PEN {
                        e.Anonymous.penInfo.pointerInfo.pointerFlags
                    } else {
                        e.Anonymous.touchInfo.pointerInfo.pointerFlags
                    }
                };
                seen(|s| s.flags.push(flags.0));
            }
            Ok(())
        }
        fn log(line: &str) {
            seen(|s| s.lines.push(line.into()));
        }
    }

    /// #175: a device that could not be made again after a cancel stayed away until the tablet
    /// reconnected, without a word in the log.
    fn comes_back(kind: &str, mut act: impl FnMut(&mut Pointers<Fake>, bool) -> Result<(), Error>) {
        let mut p = Pointers::<Fake>::new().unwrap();
        act(&mut p, true).unwrap();
        for outage in 1..=2 {
            seen(|s| (s.refuse, s.tries) = (true, 0));
            assert!(act(&mut p, false).is_err());
            for _ in 0..100 {
                assert!(act(&mut p, true).is_err());
            }
            seen(|s| {
                assert_eq!(s.tries, 1, "no new try at every event");
                assert_eq!(s.lines.len(), outage, "one line for each time it goes");
                assert!(s.lines[outage - 1].contains(kind), "{:?}", s.lines);
                s.refuse = false;
                s.flags.clear();
            });
            std::thread::sleep(RETRY);
            act(&mut p, true).expect("works again without a reconnect");
            let down = touch_flags(Phase::Down).0;
            assert_eq!(seen(|s| s.flags.last().copied()), Some(down));
        }
    }

    #[test]
    fn touch_comes_back_after_its_device_could_not_be_made() {
        comes_back("touch", |p, down| {
            let phase = if down { Phase::Down } else { Phase::Cancel };
            p.touch(&[Touch {
                slot: 0,
                x: 1,
                y: 2,
                phase,
            }])
        });
    }

    #[test]
    fn the_pen_comes_back_after_its_device_could_not_be_made() {
        comes_back("pen", |p, down| {
            p.pen(&Pen {
                x: 1,
                y: 2,
                phase: if down {
                    PenPhase::Down
                } else {
                    PenPhase::Cancel
                },
                pressure: 0,
                tilt_x: 0,
                tilt_y: 0,
                rotation: 0,
                barrel: false,
                eraser: false,
            })
        });
    }

    #[test]
    fn a_name_no_display_can_have_has_no_rectangle() {
        assert_eq!(monitor_rect(&"D".repeat(32)), None);
        assert_eq!(monitor_rect(r"\\.\VETRO-NONE"), None);
    }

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
