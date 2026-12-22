//! Contact tracking: client events in, injection frames out (ARCHITECTURE section 5.4).
//!
//! Touch is frame based on Windows: each injection lists every contact the system has down,
//! the unchanged ones as moves. A frame here is a run of finger events with the same client
//! time (one Android `MotionEvent`) in which no contact changes twice; anything else starts the
//! next frame. The pen is one contact on its own device, injected per event.
//!
//! What the tracker refuses (counted in [`Counts::rejected`], never fatal): a client time older
//! than the last accepted one, a finger down beyond [`MAX_TOUCHES`] or for an id already down,
//! any other event for a contact that is not down, finger hover, a second pen, and everything
//! while there is no monitor to map to.
//!
//! An injection the system refuses changes nothing there, so the tracker then cancels what the
//! system still has (the contacts it accepted before) and forgets everything: no contact stays
//! down on the host, and the client's next down starts afresh.

use crate::{Injector, MAX_PRESSURE, MAX_TOUCHES, Pen, PenPhase, Phase, Rect, Touch};
use std::time::Duration;
use vetro_protocol::messages::{PointerAction, PointerEvent, PointerTool};

/// When to repeat a touch frame that has a new contact (see [`Counts::held`]). Measured on
/// Windows 11 (`examples/inject_probe.rs`): a frame 8 ms or more after the down releases it, one
/// within about 5 ms does not.
pub const HOLD_REFRESH: Duration = Duration::from_millis(10);

/// What one call did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Injections the system accepted.
    pub frames: u32,
    /// Events refused (see the module docs).
    pub rejected: u32,
    /// Injections the system refused.
    pub errors: u32,
    /// Touch frames with a new contact (a down, or a cancel that leaves others down). Windows
    /// holds such a frame until the next one: call [`Tracker::refresh`] about
    /// [`HOLD_REFRESH`] later if no other touch frame went in meanwhile.
    pub held: u32,
}

impl Counts {
    fn add(&mut self, o: Counts) {
        self.frames += o.frames;
        self.rejected += o.rejected;
        self.errors += o.errors;
        self.held += o.held;
    }
}

#[derive(Debug, Clone, Copy)]
struct Slot {
    /// The client's pointer id.
    id: u32,
    x: i32,
    y: i32,
    /// What the next frame reports for it.
    phase: Phase,
    /// The system has it down (an injected `Down` was accepted).
    live: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PenState {
    Out,
    Hover(u32),
    Contact(u32),
}

/// One session's contacts. Allocates once, at creation.
pub struct Tracker {
    rect: Option<Rect>,
    slots: [Option<Slot>; MAX_TOUCHES],
    /// Bit per slot changed since the last touch frame.
    changed: u16,
    /// Client time of the pending frame's events.
    frame_ts: u64,
    frame: Vec<Touch>,
    pen: PenState,
    /// The last pen sample the system accepted, for a cancel at its position.
    last_pen: Pen,
    last_ts: u64,
}

impl Default for Tracker {
    fn default() -> Self {
        Self::new()
    }
}

impl Tracker {
    pub fn new() -> Self {
        Self {
            rect: None,
            slots: [None; MAX_TOUCHES],
            changed: 0,
            frame_ts: 0,
            frame: Vec::with_capacity(MAX_TOUCHES),
            pen: PenState::Out,
            last_pen: Pen {
                x: 0,
                y: 0,
                phase: PenPhase::Leave,
                pressure: 0,
                tilt_x: 0,
                tilt_y: 0,
                rotation: 0,
                barrel: false,
                eraser: false,
            },
            last_ts: 0,
        }
    }

    /// The rectangle positions map to; `None` refuses every event. Cancel first
    /// ([`Tracker::cancel_all`]) if contacts are down: they keep their old pixels otherwise.
    pub fn set_rect(&mut self, rect: Option<Rect>) {
        self.rect = rect;
    }

    /// What [`Tracker::set_rect`] set.
    pub fn rect(&self) -> Option<Rect> {
        self.rect
    }

    /// No contact is down and the pen is out of range.
    pub fn idle(&self) -> bool {
        self.slots.iter().all(Option::is_none) && self.pen == PenState::Out
    }

    /// Injects one batch, oldest event first.
    pub fn apply(&mut self, events: &[PointerEvent], inj: &mut dyn Injector) -> Counts {
        let mut c = Counts::default();
        for ev in events {
            let Some(rect) = self.rect else {
                c.rejected += 1;
                continue;
            };
            if ev.client_ts_us < self.last_ts {
                c.rejected += 1;
                continue;
            }
            self.last_ts = ev.client_ts_us;
            let (x, y) = rect.map(ev.x, ev.y);
            let accepted = match ev.tool {
                PointerTool::Finger => {
                    let same = self.find(ev.pointer_id);
                    if self.changed != 0
                        && (ev.client_ts_us != self.frame_ts
                            || same.is_some_and(|i| self.changed & (1 << i) != 0))
                    {
                        self.flush(inj, &mut c);
                    }
                    match self.touch_event(ev, x, y) {
                        Some(i) => {
                            if self.changed == 0 {
                                self.frame_ts = ev.client_ts_us;
                            }
                            self.changed |= 1 << i;
                            true
                        }
                        None => false,
                    }
                }
                PointerTool::Pen | PointerTool::Eraser => {
                    self.flush(inj, &mut c);
                    self.pen_event(ev, x, y, inj, &mut c)
                }
            };
            if !accepted {
                c.rejected += 1;
            }
        }
        self.flush(inj, &mut c);
        c
    }

    /// Ends every contact: a cancel for each touch the system has down, a cancel or an
    /// out-of-range for the pen. At session end, on a monitor change and after a lost batch.
    pub fn cancel_all(&mut self, inj: &mut dyn Injector) -> Counts {
        let mut c = Counts::default();
        self.flush(inj, &mut c);
        self.cancel_touches(inj, &mut c);
        self.cancel_pen(inj, &mut c);
        c
    }

    /// Injects the touch contacts again where they are, so Windows delivers a frame it holds
    /// (see [`Counts::held`]). Nothing when no contact is down.
    pub fn refresh(&mut self, inj: &mut dyn Injector) -> Counts {
        let mut c = Counts::default();
        self.flush(inj, &mut c);
        if self.slots.iter().any(Option::is_some) {
            self.changed = 1 << self.slots.iter().position(Option::is_some).unwrap_or(0);
            self.flush(inj, &mut c);
        }
        c
    }

    fn find(&self, id: u32) -> Option<usize> {
        self.slots
            .iter()
            .position(|s| s.is_some_and(|s| s.id == id))
    }

    /// Updates the slot the event belongs to; `None`: refused.
    fn touch_event(&mut self, ev: &PointerEvent, x: i32, y: i32) -> Option<usize> {
        let found = self.find(ev.pointer_id);
        match (ev.action, found) {
            (PointerAction::Down, None) => {
                let i = self.slots.iter().position(Option::is_none)?;
                self.slots[i] = Some(Slot {
                    id: ev.pointer_id,
                    x,
                    y,
                    phase: Phase::Down,
                    live: false,
                });
                Some(i)
            }
            (PointerAction::Move | PointerAction::Up, Some(i)) => {
                let s = self.slots[i].as_mut()?;
                (s.x, s.y) = (x, y);
                if ev.action == PointerAction::Up {
                    s.phase = Phase::Up;
                }
                Some(i)
            }
            (PointerAction::Cancel, Some(i)) => {
                self.slots[i].as_mut()?.phase = Phase::Cancel;
                Some(i)
            }
            _ => None,
        }
    }

    /// Injects the pending touch frame, if any contact changed.
    fn flush(&mut self, inj: &mut dyn Injector, c: &mut Counts) {
        if self.changed == 0 {
            return;
        }
        self.changed = 0;
        self.frame.clear();
        for (i, s) in self.slots.iter().enumerate() {
            if let Some(s) = s {
                self.frame.push(Touch {
                    slot: i as u32,
                    x: s.x,
                    y: s.y,
                    phase: s.phase,
                });
            }
        }
        let held = self
            .frame
            .iter()
            .any(|t| matches!(t.phase, Phase::Down | Phase::Cancel))
            && self.frame.iter().any(|t| t.phase != Phase::Cancel);
        match inj.touch(&self.frame) {
            Ok(()) => {
                c.frames += 1;
                c.held += u32::from(held);
                for slot in &mut self.slots {
                    if let Some(s) = slot {
                        if matches!(s.phase, Phase::Up | Phase::Cancel) {
                            *slot = None;
                        } else {
                            (s.phase, s.live) = (Phase::Move, true);
                        }
                    }
                }
            }
            Err(_) => {
                c.errors += 1;
                self.cancel_touches(inj, c);
            }
        }
    }

    /// Cancels the contacts the system has down and forgets all of them.
    fn cancel_touches(&mut self, inj: &mut dyn Injector, c: &mut Counts) {
        self.changed = 0;
        self.frame.clear();
        for (i, s) in self.slots.iter().enumerate() {
            if let Some(s) = s.filter(|s| s.live) {
                self.frame.push(Touch {
                    slot: i as u32,
                    x: s.x,
                    y: s.y,
                    phase: Phase::Cancel,
                });
            }
        }
        self.slots = [None; MAX_TOUCHES];
        if !self.frame.is_empty() {
            c.add(match inj.touch(&self.frame) {
                Ok(()) => Counts {
                    frames: 1,
                    ..Counts::default()
                },
                // Nothing more can be done; the system's own timeout is all that is left.
                Err(_) => Counts {
                    errors: 1,
                    ..Counts::default()
                },
            });
        }
    }

    fn pen_event(
        &mut self,
        ev: &PointerEvent,
        x: i32,
        y: i32,
        inj: &mut dyn Injector,
        c: &mut Counts,
    ) -> bool {
        use PenState::{Contact, Hover, Out};
        let id = ev.pointer_id;
        // One pen: a hovering pen that touches down may report another id; in contact the id
        // must match.
        let (next, phase) = match (self.pen, ev.action) {
            (Out | Hover(_), PointerAction::Down) => (Contact(id), PenPhase::Down),
            (Contact(p), PointerAction::Move) if p == id => (Contact(id), PenPhase::Move),
            (Contact(p), PointerAction::Up) if p == id => (Out, PenPhase::Up),
            (Contact(p), PointerAction::Cancel) if p == id => (Out, PenPhase::Cancel),
            (Out | Hover(_), PointerAction::HoverMove) => (Hover(id), PenPhase::Hover),
            (Hover(p), PointerAction::HoverExit | PointerAction::Cancel) if p == id => {
                (Out, PenPhase::Leave)
            }
            _ => return false,
        };
        let contact = matches!(phase, PenPhase::Down | PenPhase::Move);
        let pen = Pen {
            x,
            y,
            phase,
            pressure: if contact {
                (u32::from(ev.pressure) * MAX_PRESSURE + 32_767) / 65_535
            } else {
                0
            },
            tilt_x: i32::from(ev.tilt_x),
            tilt_y: i32::from(ev.tilt_y),
            rotation: u32::from(ev.rotation_deg),
            barrel: ev.buttons & PointerEvent::BUTTON_BARREL != 0,
            eraser: ev.tool == PointerTool::Eraser,
        };
        match inj.pen(&pen) {
            Ok(()) => {
                c.frames += 1;
                (self.pen, self.last_pen) = (next, pen);
            }
            Err(_) => {
                c.errors += 1;
                self.cancel_pen(inj, c);
            }
        }
        true
    }

    /// Takes the pen out of range from whatever state the system has it in.
    fn cancel_pen(&mut self, inj: &mut dyn Injector, c: &mut Counts) {
        let phase = match self.pen {
            PenState::Out => return,
            PenState::Hover(_) => PenPhase::Leave,
            PenState::Contact(_) => PenPhase::Cancel,
        };
        self.pen = PenState::Out;
        let pen = Pen {
            phase,
            pressure: 0,
            ..self.last_pen
        };
        match inj.pen(&pen) {
            Ok(()) => c.frames += 1,
            Err(_) => c.errors += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use proptest::prelude::*;

    const RECT: Rect = Rect {
        left: 1920,
        top: -200,
        width: 2960,
        height: 1848,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Sys {
        Out,
        Hover,
        Contact,
    }

    /// The system side: checks every injection against Windows' rules and keeps what it has
    /// down. A refused injection changes nothing.
    struct Fake {
        down: [bool; MAX_TOUCHES],
        pen: Sys,
        touches: Vec<Vec<Touch>>,
        pens: Vec<Pen>,
        /// Refuse the calls whose number (from 0) is in here.
        fail: Vec<usize>,
        calls: usize,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                down: [false; MAX_TOUCHES],
                pen: Sys::Out,
                touches: Vec::new(),
                pens: Vec::new(),
                fail: Vec::new(),
                calls: 0,
            }
        }

        fn refuse(&mut self) -> bool {
            self.calls += 1;
            self.fail.contains(&(self.calls - 1))
        }

        fn inside(x: i32, y: i32) {
            assert!(
                (RECT.left..RECT.left + RECT.width as i32).contains(&x)
                    && (RECT.top..RECT.top + RECT.height as i32).contains(&y),
                "({x}, {y}) outside the monitor"
            );
        }
    }

    impl Injector for Fake {
        fn monitor_rect(&mut self, _: &str) -> Option<Rect> {
            Some(RECT)
        }

        fn touch(&mut self, frame: &[Touch]) -> Result<(), Error> {
            // Cancels always go through: when one is refused nothing can be done (module docs).
            if frame.iter().any(|t| t.phase != Phase::Cancel) && self.refuse() {
                return Err(Error("refused".into()));
            }
            assert!(!frame.is_empty() && frame.len() <= MAX_TOUCHES);
            let mut seen = [false; MAX_TOUCHES];
            for t in frame {
                let s = t.slot as usize;
                assert!(
                    s < MAX_TOUCHES && !seen[s],
                    "slot {s} twice or out of range"
                );
                seen[s] = true;
                Self::inside(t.x, t.y);
                match t.phase {
                    Phase::Down => assert!(!self.down[s], "down for a contact already down"),
                    _ => assert!(self.down[s], "{:?} for a contact not down", t.phase),
                }
            }
            for s in 0..MAX_TOUCHES {
                assert!(!self.down[s] || seen[s], "contact {s} left out of a frame");
            }
            for t in frame {
                self.down[t.slot as usize] = matches!(t.phase, Phase::Down | Phase::Move);
            }
            self.touches.push(frame.to_vec());
            Ok(())
        }

        fn pen(&mut self, p: &Pen) -> Result<(), Error> {
            if !matches!(p.phase, PenPhase::Cancel | PenPhase::Leave) && self.refuse() {
                return Err(Error("refused".into()));
            }
            Self::inside(p.x, p.y);
            assert!(p.pressure <= MAX_PRESSURE);
            self.pen = match (self.pen, p.phase) {
                (Sys::Out | Sys::Hover, PenPhase::Down) => Sys::Contact,
                (Sys::Contact, PenPhase::Move) => Sys::Contact,
                (Sys::Contact, PenPhase::Up) => Sys::Out,
                (Sys::Contact, PenPhase::Cancel) => Sys::Out,
                (Sys::Out | Sys::Hover, PenPhase::Hover) => Sys::Hover,
                (Sys::Hover, PenPhase::Leave) => Sys::Out,
                (s, ph) => panic!("pen {ph:?} while {s:?}"),
            };
            self.pens.push(*p);
            Ok(())
        }
    }

    fn ev(ts: u64, id: u32, tool: PointerTool, action: PointerAction) -> PointerEvent {
        PointerEvent {
            client_ts_us: ts,
            pointer_id: id,
            tool,
            action,
            x: 32_768,
            y: 32_768,
            pressure: 65_535,
            tilt_x: 30,
            tilt_y: -20,
            rotation_deg: 0,
            buttons: 0,
        }
    }

    fn finger(ts: u64, id: u32, action: PointerAction) -> PointerEvent {
        ev(ts, id, PointerTool::Finger, action)
    }

    fn tracker() -> Tracker {
        let mut t = Tracker::new();
        t.set_rect(Some(RECT));
        t
    }

    #[test]
    fn ten_fingers_down_in_one_event_are_one_frame_and_the_eleventh_is_refused() {
        let (mut t, mut f) = (tracker(), Fake::new());
        let downs: Vec<_> = (0..11)
            .map(|id| finger(5, 100 + id, PointerAction::Down))
            .collect();
        let c = t.apply(&downs, &mut f);
        assert_eq!((c.frames, c.rejected, c.errors), (1, 1, 0));
        assert_eq!(f.touches[0].len(), MAX_TOUCHES);
        assert!(f.down.iter().all(|&d| d));
        // Every later frame lists all ten, the unchanged ones as moves.
        t.apply(&[finger(6, 104, PointerAction::Up)], &mut f);
        let last = f.touches.last().unwrap();
        assert_eq!(last.len(), MAX_TOUCHES);
        assert_eq!(last.iter().filter(|t| t.phase == Phase::Up).count(), 1);
        t.cancel_all(&mut f);
        assert!(f.down.iter().all(|&d| !d));
        assert!(t.idle());
    }

    #[test]
    fn a_frame_with_a_new_contact_is_held_and_refresh_repeats_it_as_moves() {
        let (mut t, mut f) = (tracker(), Fake::new());
        assert_eq!(
            t.refresh(&mut f),
            Counts::default(),
            "nothing down: nothing to repeat"
        );
        let c = t.apply(
            &[
                finger(1, 1, PointerAction::Down),
                finger(1, 2, PointerAction::Down),
            ],
            &mut f,
        );
        assert_eq!(c.held, 1);
        let c = t.refresh(&mut f);
        assert_eq!((c.frames, c.held), (1, 0));
        assert!(f.touches[1].iter().all(|t| t.phase == Phase::Move));
        assert_eq!(f.touches[1].len(), 2);
        // A move is not held; a cancel that leaves another finger down is (Windows replaces the
        // device, and the other finger goes down again).
        assert_eq!(
            t.apply(&[finger(2, 1, PointerAction::Move)], &mut f).held,
            0
        );
        assert_eq!(
            t.apply(&[finger(3, 1, PointerAction::Cancel)], &mut f).held,
            1
        );
        assert_eq!(
            t.apply(&[finger(4, 2, PointerAction::Cancel)], &mut f).held,
            0
        );
    }

    #[test]
    fn a_contact_that_changes_twice_at_one_time_takes_two_frames() {
        let (mut t, mut f) = (tracker(), Fake::new());
        let c = t.apply(
            &[
                finger(1, 7, PointerAction::Down),
                finger(1, 7, PointerAction::Up),
                finger(1, 7, PointerAction::Down),
            ],
            &mut f,
        );
        assert_eq!((c.frames, c.rejected), (3, 0));
        let phases: Vec<_> = f.touches.iter().map(|fr| fr[0].phase).collect();
        assert_eq!(phases, [Phase::Down, Phase::Up, Phase::Down]);
    }

    #[test]
    fn events_for_contacts_that_are_not_down_are_refused() {
        let (mut t, mut f) = (tracker(), Fake::new());
        let c = t.apply(
            &[
                finger(1, 1, PointerAction::Move),
                finger(1, 1, PointerAction::Up),
                finger(1, 1, PointerAction::Cancel),
                finger(1, 1, PointerAction::HoverMove),
                finger(2, 1, PointerAction::Down),
                finger(3, 1, PointerAction::Down),
            ],
            &mut f,
        );
        assert_eq!((c.frames, c.rejected), (1, 5));
    }

    #[test]
    fn a_client_time_that_goes_back_is_refused() {
        let (mut t, mut f) = (tracker(), Fake::new());
        t.apply(&[finger(10, 1, PointerAction::Down)], &mut f);
        let c = t.apply(&[finger(9, 1, PointerAction::Up)], &mut f);
        assert_eq!(c.rejected, 1);
        assert!(f.down[0]);
    }

    #[test]
    fn without_a_monitor_everything_is_refused() {
        let (mut t, mut f) = (Tracker::new(), Fake::new());
        let c = t.apply(&[finger(1, 1, PointerAction::Down)], &mut f);
        assert_eq!((c.frames, c.rejected), (0, 1));
        assert!(f.touches.is_empty());
    }

    #[test]
    fn a_cancel_from_the_client_is_injected_as_a_cancel() {
        let (mut t, mut f) = (tracker(), Fake::new());
        t.apply(
            &[
                finger(1, 3, PointerAction::Down),
                finger(2, 3, PointerAction::Cancel),
            ],
            &mut f,
        );
        assert_eq!(f.touches[1][0].phase, Phase::Cancel);
        assert!(t.idle() && !f.down[0]);
    }

    #[test]
    fn a_refused_frame_cancels_the_contacts_the_system_has() {
        let (mut t, mut f) = (tracker(), Fake::new());
        t.apply(&[finger(1, 1, PointerAction::Down)], &mut f);
        f.fail = vec![1]; // the frame with the second finger
        let c = t.apply(
            &[
                finger(2, 2, PointerAction::Down),
                finger(2, 1, PointerAction::Move),
            ],
            &mut f,
        );
        assert_eq!((c.errors, c.frames), (1, 1));
        let cancel = f.touches.last().unwrap();
        assert_eq!(cancel.len(), 1, "only the contact the system had");
        assert_eq!(cancel[0].phase, Phase::Cancel);
        assert!(t.idle() && !f.down[0]);
        assert_eq!(Error("refused".into()).to_string(), "refused");
        // The client's next events for those ids are refused until a new down.
        let c = t.apply(&[finger(3, 1, PointerAction::Move)], &mut f);
        assert_eq!(c.rejected, 1);
    }

    #[test]
    fn the_pen_hovers_touches_lifts_and_leaves() {
        let (mut t, mut f) = (tracker(), Fake::new());
        let pen = |ts, a| ev(ts, 0, PointerTool::Pen, a);
        let mut barrel = pen(4, PointerAction::Move);
        barrel.buttons = PointerEvent::BUTTON_BARREL;
        let c = t.apply(
            &[
                pen(1, PointerAction::HoverMove),
                pen(2, PointerAction::HoverMove),
                pen(3, PointerAction::Down),
                barrel,
                pen(5, PointerAction::Up),
                pen(6, PointerAction::HoverMove), // still in range: Android's hover enter
                pen(7, PointerAction::HoverExit),
            ],
            &mut f,
        );
        assert_eq!((c.frames, c.rejected), (7, 0));
        let phases: Vec<_> = f.pens.iter().map(|p| p.phase).collect();
        use PenPhase::*;
        assert_eq!(phases, [Hover, Hover, Down, Move, Up, Hover, Leave]);
        assert_eq!(f.pens[2].pressure, MAX_PRESSURE);
        assert_eq!(f.pens[0].pressure, 0, "no pressure while hovering");
        assert_eq!((f.pens[2].tilt_x, f.pens[2].tilt_y), (30, -20));
        assert!(f.pens[3].barrel && !f.pens[2].barrel);
        assert!(t.idle());
    }

    #[test]
    fn the_eraser_end_is_flagged_and_a_second_pen_is_refused() {
        let (mut t, mut f) = (tracker(), Fake::new());
        let c = t.apply(
            &[
                ev(1, 0, PointerTool::Eraser, PointerAction::Down),
                ev(2, 9, PointerTool::Pen, PointerAction::Move),
                ev(2, 9, PointerTool::Pen, PointerAction::Down),
            ],
            &mut f,
        );
        assert_eq!(c.rejected, 2);
        assert!(f.pens[0].eraser);
        t.cancel_all(&mut f);
        assert!(f.pens[0].pressure > 0);
        let last = f.pens.last().unwrap();
        assert_eq!((last.phase, last.pressure), (PenPhase::Cancel, 0));
        assert_eq!(f.pen, Sys::Out);
    }

    #[test]
    fn a_cancel_the_system_refuses_is_counted() {
        struct Gone;
        impl Injector for Gone {
            fn monitor_rect(&mut self, _: &str) -> Option<Rect> {
                None
            }
            fn touch(&mut self, _: &[Touch]) -> Result<(), Error> {
                Err(Error("device gone".into()))
            }
            fn pen(&mut self, _: &Pen) -> Result<(), Error> {
                Err(Error("device gone".into()))
            }
        }
        let (mut t, mut f) = (tracker(), Fake::new());
        t.apply(&[finger(1, 1, PointerAction::Down)], &mut f);
        // The refused frame, then the refused cancel of the finger that was down.
        let c = t.apply(&[finger(2, 1, PointerAction::Move)], &mut Gone);
        assert_eq!((c.frames, c.errors), (0, 2));
        assert!(t.idle());
    }

    #[test]
    fn a_pen_lifted_away_quickly_does_not_stay_in_range() {
        let (mut t, mut f) = (tracker(), Fake::new());
        let pen = |ts, a| ev(ts, 0, PointerTool::Pen, a);
        t.apply(
            &[pen(1, PointerAction::Down), pen(2, PointerAction::Up)],
            &mut f,
        );
        // Up, then nothing: the pen is out of range, and the end has nothing left to undo.
        assert!(t.idle());
        assert_eq!(f.pen, Sys::Out);
        t.cancel_all(&mut f);
        assert_eq!(f.pens.len(), 2);
        // A hover exit after the up is not for a pen in range.
        assert_eq!(
            t.apply(&[pen(3, PointerAction::HoverExit)], &mut f)
                .rejected,
            1
        );
    }

    #[test]
    fn a_hovering_pen_is_taken_out_of_range_at_the_end() {
        let (mut t, mut f) = (tracker(), Fake::new());
        t.apply(
            &[ev(1, 0, PointerTool::Pen, PointerAction::HoverMove)],
            &mut f,
        );
        assert!(!t.idle());
        t.cancel_all(&mut f);
        assert_eq!(f.pens.last().unwrap().phase, PenPhase::Leave);
        assert!(t.idle());
    }

    fn any_event() -> impl Strategy<Value = PointerEvent> {
        let tool = prop_oneof![
            4 => Just(PointerTool::Finger),
            1 => Just(PointerTool::Pen),
            1 => Just(PointerTool::Eraser),
        ];
        let action = prop_oneof![
            Just(PointerAction::Down),
            Just(PointerAction::Move),
            Just(PointerAction::Up),
            Just(PointerAction::Cancel),
            Just(PointerAction::HoverMove),
            Just(PointerAction::HoverExit),
        ];
        (
            0u64..12,
            0u32..14,
            tool,
            action,
            any::<u16>(),
            any::<u16>(),
            any::<u16>(),
        )
            .prop_map(|(ts, id, tool, action, x, y, pressure)| PointerEvent {
                client_ts_us: ts,
                pointer_id: id,
                tool,
                action,
                x,
                y,
                pressure,
                tilt_x: 0,
                tilt_y: 0,
                rotation_deg: 0,
                buttons: 0,
            })
    }

    proptest! {
        /// Whatever the client sends and whichever injections fail, every injection follows
        /// the system's rules (checked by `Fake`), and after `cancel_all` nothing is down.
        #[test]
        fn nothing_stays_down_and_every_frame_is_valid(
            batches in proptest::collection::vec(proptest::collection::vec(any_event(), 0..40), 0..8),
            fail in proptest::collection::vec(0usize..200, 0..6),
        ) {
            let (mut t, mut f) = (tracker(), Fake::new());
            f.fail = fail;
            let mut batches = batches;
            // `client_ts_us` came as 0..12: 0 steps back, else a step of 0..=2 (equal times
            // make frames).
            let mut ts = 100u64;
            for e in batches.iter_mut().flatten() {
                ts = match e.client_ts_us {
                    0 => ts.saturating_sub(5),
                    d => ts + d % 3,
                };
                e.client_ts_us = ts;
            }
            for b in &batches {
                t.apply(b, &mut f);
            }
            t.cancel_all(&mut f);
            prop_assert!(t.idle());
            prop_assert!(f.down.iter().all(|&d| !d), "a contact stayed down");
            prop_assert_eq!(f.pen, Sys::Out);
        }
    }
}
