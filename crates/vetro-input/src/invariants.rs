//! Checks of the input invariants (`docs/quality/invariants.md`, ids `I-*`). Exhaustive loops
//! are proofs for the domain they cover; `proofs` holds the `cargo kani` harnesses.

#[cfg(test)]
mod tests {
    use crate::{Error, Injector, MAX_PRESSURE, Pen, PenPhase, Rect, Touch, Tracker};
    use vetro_protocol::messages::{PointerAction, PointerEvent, PointerTool};

    /// Rectangles from the degenerate to the far edges of `i32`, and the real tablet modes.
    fn rects() -> Vec<Rect> {
        let mut out = Vec::new();
        for left in [i32::MIN, -2960, 0, 1920, i32::MAX - 3000, i32::MAX] {
            for size in (0..=16).chain([1080, 1848, 2960, 16_384, 65_536, 65_537, u32::MAX]) {
                out.push(Rect {
                    left,
                    top: left,
                    width: size,
                    height: size,
                });
            }
        }
        out
    }

    /// I-1: every protocol position (all 65 536) maps inside the monitor rectangle: 0 to its
    /// first pixel, 65535 to its last, never backwards as the position grows. A rectangle whose
    /// far edge is beyond `i32` saturates there instead of wrapping.
    #[test]
    fn i1_every_position_maps_inside_the_rectangle() {
        for r in rects() {
            let last = i64::from(r.left) + i64::from(r.width.saturating_sub(1));
            let last = last.min(i64::from(i32::MAX));
            let mut prev = i64::MIN;
            for v in 0..=u16::MAX {
                let (x, y) = r.map(v, v);
                assert_eq!(x, y, "{r:?}");
                let x = i64::from(x);
                assert!(x >= i64::from(r.left) && x <= last, "{r:?} {v} -> {x}");
                assert!(x >= prev, "monotone: {r:?} {v}");
                prev = x;
            }
            assert_eq!(i64::from(r.map(0, 0).0), i64::from(r.left));
            assert_eq!(i64::from(r.map(u16::MAX, 0).0), last, "{r:?}");
        }
    }

    /// Records what the tracker injects; accepts everything.
    #[derive(Default)]
    struct Record {
        pens: Vec<Pen>,
    }

    impl Injector for Record {
        fn monitor_rect(&mut self, _: &str) -> Option<Rect> {
            None
        }
        fn touch(&mut self, _: &[Touch]) -> Result<(), Error> {
            Ok(())
        }
        fn pen(&mut self, p: &Pen) -> Result<(), Error> {
            self.pens.push(*p);
            Ok(())
        }
    }

    /// I-2: every protocol pressure (all 65 536) becomes a Windows pen pressure in
    /// `0..=MAX_PRESSURE`, 0 to 0 and 65535 to the maximum, never backwards, and a pen that is
    /// not in contact always reports 0.
    #[test]
    fn i2_every_pressure_maps_into_the_windows_range() {
        let ev = |ts, action, pressure| PointerEvent {
            client_ts_us: ts,
            pointer_id: 1,
            tool: PointerTool::Pen,
            action,
            x: 0,
            y: 0,
            pressure,
            tilt_x: 0,
            tilt_y: 0,
            rotation_deg: 0,
            buttons: 0,
        };
        let mut t = Tracker::new();
        t.set_rect(Some(Rect {
            left: 0,
            top: 0,
            width: 100,
            height: 100,
        }));
        let mut rec = Record::default();
        let mut prev = 0;
        for p in 0..=u16::MAX {
            let ts = u64::from(p) * 4;
            let batch = [
                ev(ts, PointerAction::HoverMove, p),
                ev(ts + 1, PointerAction::Down, p),
                ev(ts + 2, PointerAction::Up, p),
            ];
            rec.pens.clear();
            let c = t.apply(&batch, &mut rec);
            assert_eq!((c.frames, c.rejected, c.errors), (3, 0, 0), "{p}");
            let [hover, down, up] = rec.pens[..] else {
                panic!("three pen samples");
            };
            assert_eq!((hover.phase, hover.pressure), (PenPhase::Hover, 0));
            assert_eq!(down.phase, PenPhase::Down);
            assert!(
                down.pressure <= MAX_PRESSURE && down.pressure >= prev,
                "{p}"
            );
            assert_eq!((up.phase, up.pressure), (PenPhase::Up, 0));
            prev = down.pressure;
            if p == 0 {
                assert_eq!(down.pressure, 0);
            }
        }
        assert_eq!(prev, MAX_PRESSURE);
        assert!(t.idle());
    }
}

/// `cargo kani -p vetro-input` (see `docs/quality/invariants.md`).
#[cfg(kani)]
mod proofs {
    use crate::Rect;

    #[kani::proof]
    fn i1_any_position_maps_inside_any_rectangle() {
        let r = Rect {
            left: kani::any(),
            top: kani::any(),
            width: kani::any(),
            height: kani::any(),
        };
        let (vx, vy): (u16, u16) = (kani::any(), kani::any());
        let (x, y) = r.map(vx, vy);
        let last =
            |o: i32, s: u32| (i64::from(o) + i64::from(s.saturating_sub(1))).min(i32::MAX.into());
        assert!(i64::from(x) >= i64::from(r.left) && i64::from(x) <= last(r.left, r.width));
        assert!(i64::from(y) >= i64::from(r.top) && i64::from(y) <= last(r.top, r.height));
        if vx < u16::MAX {
            assert!(r.map(vx + 1, vy).0 >= x);
        }
    }
}
