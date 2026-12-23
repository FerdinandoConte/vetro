//! Checks of the display-layout invariants (`docs/quality/invariants.md`, ids `D-*`).

use super::tests::{M60, VDD, fake, layout, monitors, vdd};
use super::{attach, remove_on};
use crate::{Preset, Snapshot};
use proptest::prelude::*;

/// `n` cases, or `PROPTEST_CASES` when set (a deep run: `PROPTEST_CASES=100000`).
fn cases(n: u32) -> ProptestConfig {
    let d = ProptestConfig::default();
    match std::env::var_os("PROPTEST_CASES") {
        Some(_) => d,
        None => ProptestConfig { cases: n, ..d },
    }
}

type Monitor = (u32, u32, i32, i32, u32, u32);

/// `min` to four of the owner's monitors, extended, side by side with gaps and vertical offsets
/// (so none overlap), the one at the origin anywhere in the list, as Windows lists paths.
fn owners(min: usize) -> impl Strategy<Value = Vec<Monitor>> {
    proptest::collection::vec(
        (640u32..=3840, 480u32..=2400, 0i32..500, -1500i32..1500),
        min..=4,
    )
    .prop_flat_map(|m| {
        let n = m.len();
        (Just(m), 0..n, 0..n)
    })
    .prop_map(|(m, origin, rotate)| {
        let mut x = 0i32;
        let mut out: Vec<Monitor> = m
            .iter()
            .enumerate()
            .map(|(i, &(w, h, gap, y))| {
                let at = (x, y);
                x += w as i32 + gap;
                (i as u32 + 1, i as u32, at.0, at.1, w, h)
            })
            .collect();
        let (ox, oy) = (out[origin].2, out[origin].3);
        for o in &mut out {
            (o.2, o.3) = (o.2 - ox, o.3 - oy);
        }
        out.rotate_left(rotate);
        out
    })
}

fn overlaps(a: &Monitor, b: &Monitor) -> bool {
    let apart = |p: i32, len: u32, q: i32| i64::from(p) + i64::from(len) <= i64::from(q);
    !(apart(a.2, a.4, b.2) || apart(b.2, b.4, a.2) || apart(a.3, a.5, b.3) || apart(b.3, b.5, a.3))
}

proptest! {
    #![proptest_config(cases(512))]

    /// D-1: the virtual monitor added to any layout of the owner's monitors overlaps none of
    /// them, gets the wanted size, and leaves every one of them exactly as it was; a previous
    /// rectangle is kept only when it has the wanted size and overlaps nothing, else it goes
    /// right of the rightmost monitor.
    /// D-2: taking it off again gives back exactly the owner's layout (ADR-0021 round trip).
    #[test]
    fn d1_d2_adding_overlaps_nothing_and_removing_restores(
        mons in owners(1),
        was in proptest::option::of((-8000i32..8000, -3000i32..3000, prop_oneof![Just(2960u32), 1000u32..4000], prop_oneof![Just(1848u32), 600u32..3000])),
    ) {
        let l = layout(&mons);
        let path = layout(&[(VDD, 50, 0, 0, 1, 1)]).paths[0];
        let was_mode = was.map(|(x, y, w, h)| {
            let one = layout(&[(VDD, 50, x, y, w, h)]);
            one.source(&one.paths[0]).expect("a source")
        });
        let out = l.with(path, was_mode, M60).expect("a fresh source");
        let got = monitors(&out);
        prop_assert_eq!(&got[..mons.len()], &mons[..], "the owner's monitors stay");
        let v = got[mons.len()];
        prop_assert_eq!((v.0, v.4, v.5), (VDD, M60.width, M60.height));
        for m in &mons {
            prop_assert!(!overlaps(m, &v), "{:?} overlaps {:?}", v, m);
        }
        let right = mons
            .iter()
            .max_by_key(|m| i64::from(m.2) + i64::from(m.4))
            .map(|m| (m.2 + m.4 as i32, m.3))
            .expect("one monitor");
        let kept = was.filter(|&(x, y, w, h)| {
            (w, h) == (M60.width, M60.height)
                && !mons.iter().any(|m| overlaps(m, &(0, 0, x, y, w, h)))
        });
        prop_assert_eq!((v.2, v.3), kept.map_or(right, |(x, y, _, _)| (x, y)));
        let back = out.keep(|p| !vdd(p));
        prop_assert_eq!(monitors(&back), mons);
    }

    /// D-5: wherever Windows put the owner's monitors, their places from before bring back exactly
    /// the earlier layout (#162), but not with a gap in it.
    #[test]
    fn d5_places_bring_back_any_arrangement(mut mons in owners(1), other in owners(4)) {
        // Side by side along a shared edge, as Windows keeps them.
        mons.sort_unstable_by_key(|m| m.2);
        for i in 1..mons.len() {
            let (left, m) = (mons[i - 1], &mut mons[i]);
            m.2 = left.2 + left.4 as i32;
            m.3 = m.3.clamp(left.3 - m.5 as i32 + 1, left.3 + left.5 as i32 - 1);
        }
        if mons.len() > 1 {
            let mut gap = mons.clone();
            gap.last_mut().expect("two").2 += 1;
            prop_assert!(layout(&mons).moved_to(&layout(&gap).places(vdd)).is_none());
        }
        // The same monitors in the same modes, arranged differently, maybe on top of each other.
        let mut moved = mons.clone();
        for (m, o) in moved.iter_mut().zip(&other) {
            (m.2, m.3) = (o.2, o.3);
        }
        let back = layout(&moved).moved_to(&layout(&mons).places(vdd));
        prop_assert_eq!(back.is_none(), moved == mons);
        prop_assert_eq!(back.map_or(moved, |l| monitors(&l)), mons);
    }

    /// D-7: a session on any arrangement of the owner's monitors, some of them copies of others,
    /// leaves each one exactly as it was, while it runs and after it (#202).
    #[test]
    fn d7_a_session_never_changes_the_owners_monitors(mut mons in owners(1), copy in 0u32..8) {
        let of = mons[copy as usize % mons.len()];
        if copy < 4 {
            mons.push((9, of.1, of.2, of.3, of.4, of.5));
        }
        let before = layout(&mons);
        let mut d = fake(&before);
        d.extended = before.clone();
        d.paths.paths[0].sourceInfo.id = 50;
        attach(&mut d, &before, M60, vdd).expect("a free source");
        let on = monitors(&d.now);
        prop_assert_eq!(&on[..mons.len()], &mons[..]);
        prop_assert_eq!(on.len(), mons.len() + 1);
        let off = Snapshot::new(Preset::PanelOnly, "");
        remove_on(&mut d, &off, vdd).expect("taken off");
        prop_assert_eq!(monitors(&d.now), mons);
    }

    /// D-3: removing any one monitor keeps the others' arrangement (a pure translation) and
    /// puts a monitor at the origin, so Windows always gets a primary.
    #[test]
    fn d3_removing_any_monitor_keeps_a_primary_and_the_arrangement(
        mons in owners(2),
        gone in 0usize..4,
    ) {
        let gone = mons[gone % mons.len()].0;
        let l = layout(&mons);
        let kept: Vec<Monitor> = mons.iter().copied().filter(|m| m.0 != gone).collect();
        let out = monitors(&l.keep(|p| p.targetInfo.id != gone));
        prop_assert_eq!(out.len(), kept.len());
        prop_assert!(out.iter().any(|m| (m.2, m.3) == (0, 0)), "{:?}", out);
        let (dx, dy) = (out[0].2 - kept[0].2, out[0].3 - kept[0].3);
        for (o, k) in out.iter().zip(&kept) {
            prop_assert_eq!((o.0, o.1, o.4, o.5), (k.0, k.1, k.4, k.5));
            prop_assert_eq!((o.2 - k.2, o.3 - k.3), (dx, dy));
        }
    }
}
