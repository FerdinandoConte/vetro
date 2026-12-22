//! Checks of the client invariants (`docs/quality/invariants.md`, ids `C-*`).

use crate::clock::{ClockSync, MAX_RTT_US, WINDOW};
use crate::input::{Sender, channel};
use proptest::prelude::*;
use std::collections::HashMap;
use vetro_protocol::messages::{ClockSyncResponse, PointerAction, PointerEvent, PointerTool};

/// `n` cases, or `PROPTEST_CASES` when set (a deep run: `PROPTEST_CASES=100000`).
fn cases(n: u32) -> ProptestConfig {
    let d = ProptestConfig::default();
    match std::env::var_os("PROPTEST_CASES") {
        Some(_) => d,
        None => ProptestConfig { cases: n, ..d },
    }
}

/// One exchange on a path with true offset `o` (`host = client + o`): `up` µs to the host,
/// `hold` there, `down` back. Returns the estimate's error against `o` and the RTT.
fn exchange(
    c: &mut ClockSync,
    t1: u64,
    o: i64,
    up: u64,
    hold: u64,
    down: u64,
) -> Option<(i64, u64)> {
    let req = c.request(t1);
    let t2 = (i128::from(t1 + up) + i128::from(o)) as u64;
    let r = ClockSyncResponse {
        seq: req.seq,
        client_send_us: t1,
        host_recv_us: t2,
        host_send_us: t2 + hold,
    };
    let e = c.on_response(&r, t1 + up + hold + down)?;
    let _ = e;
    let newest = c.newest().expect("just accepted");
    Some((newest.offset_us - o, newest.rtt_us))
}

/// C-1 counterexample (#137): the offset error is not bounded by `rtt_us / 2` as the
/// docs said: with RTT 1 µs (0 up, 1 down) it is 1 µs. No integer estimate can do better, since
/// the true offset is then one of two neighbouring integers; the bound is `⌈rtt / 2⌉`.
#[test]
fn c1_offset_error_can_exceed_rtt_over_two_by_rounding() {
    let mut c = ClockSync::new();
    let (err, rtt) = exchange(&mut c, 1_000, 5_000_000, 0, 0, 1).unwrap();
    assert_eq!((err.unsigned_abs(), rtt), (1, 1));
    assert!(
        err.unsigned_abs() > rtt / 2,
        "the old documented bound fails"
    );
    assert!(
        err.unsigned_abs() <= rtt.div_ceil(2),
        "the corrected bound holds"
    );
}

proptest! {
    #![proptest_config(cases(1024))]

    /// C-1: for any true offset and any physical path (delays ≥ 0, RTT within the limit), the
    /// sample is accepted, its RTT is exactly `up + down` (host time excluded) and its offset
    /// is within `⌈rtt / 2⌉` of the truth.
    #[test]
    fn c1_offset_error_is_within_half_the_rtt_rounded_up(
        // Client times past 2^52 µs, so any offset within ±2^52 keeps host times positive.
        t1 in 1u64 << 52..1 << 53,
        o in -(1i64 << 52)..(1i64 << 52),
        (up, down) in (0u64..=MAX_RTT_US).prop_flat_map(|up| (Just(up), 0..=MAX_RTT_US - up)),
        hold in 0u64..10_000_000,
    ) {
        let mut c = ClockSync::new();
        let (err, rtt) = exchange(&mut c, t1, o, up, hold, down).expect("a physical sample is accepted");
        prop_assert_eq!(rtt, up + down);
        prop_assert!(err.unsigned_abs() <= rtt.div_ceil(2), "err {} rtt {}", err, rtt);
    }

    /// C-2: arbitrary responses never panic; an accepted one has its times in order, an RTT
    /// within the limit, and answers a pending request exactly once.
    #[test]
    fn c2_any_response_is_safe_and_answers_once(
        sends in proptest::collection::vec(0u64..1 << 40, 1..20),
        resp in proptest::collection::vec((0u32..24, any::<u64>(), any::<u64>(), any::<u64>(), any::<u64>(), any::<bool>()), 0..40),
    ) {
        let mut c = ClockSync::new();
        let reqs: Vec<_> = sends.iter().map(|&t| c.request(t)).collect();
        let mut answered = HashMap::new();
        for (seq, a, b, d, now, echo) in resp {
            let sent = reqs.iter().find(|r| r.seq == seq).map(|r| r.client_send_us);
            let client_send_us = match (echo, sent) {
                (true, Some(t)) => t,
                _ => a,
            };
            let r = ClockSyncResponse { seq, client_send_us, host_recv_us: b, host_send_us: d };
            if c.on_response(&r, now).is_some() {
                let s = c.newest().unwrap();
                prop_assert!(s.rtt_us <= MAX_RTT_US);
                prop_assert!(now >= client_send_us && d >= b);
                prop_assert_eq!(Some(client_send_us), sent, "answers a request we sent");
                // Only the last WINDOW requests can be answered.
                prop_assert!(seq as usize + WINDOW >= reqs.len());
                *answered.entry(seq).or_insert(0) += 1;
                prop_assert_eq!(answered[&seq], 1, "once");
            }
        }
    }

    /// C-3: the estimate is always the minimum-RTT sample of the last `WINDOW` accepted ones.
    #[test]
    fn c3_estimate_is_the_window_minimum(
        rtts in proptest::collection::vec((0u64..=MAX_RTT_US / 2, 0u64..=MAX_RTT_US / 2), 1..40),
    ) {
        let mut c = ClockSync::new();
        let mut accepted = Vec::new();
        for (i, (up, down)) in rtts.into_iter().enumerate() {
            let t1 = 10_000_000 * (i as u64 + 1);
            exchange(&mut c, t1, 1_000_000_000, up, 50, down).unwrap();
            accepted.push(up + down);
            let window = &accepted[accepted.len().saturating_sub(WINDOW)..];
            prop_assert_eq!(c.estimate().unwrap().rtt_us, *window.iter().min().unwrap());
        }
    }
}

/// C-4 counterexample (#136), minimal: a hover sample (or a hover exit) while the pen is down
/// made the client forget the contact the host still has down, so the `Up` was dropped and the
/// contact stayed down on the PC until the session ended.
#[test]
fn c4_a_hover_while_down_never_strands_the_contact() {
    use PointerAction::*;
    for (stray, tool) in [(HoverMove, PointerTool::Pen), (HoverExit, PointerTool::Pen)] {
        let (mut s, rx) = channel();
        let ev = |ts, action| PointerEvent {
            client_ts_us: ts,
            pointer_id: 7,
            tool,
            action,
            x: 1,
            y: 1,
            pressure: 1,
            tilt_x: 0,
            tilt_y: 0,
            rotation_deg: 0,
            buttons: 0,
        };
        for (ts, a) in [(1, Down), (2, stray), (3, Up)] {
            s.send(ev(ts, a));
        }
        let mut rx = rx.queue().try_lock().unwrap();
        let mut host = HashMap::new();
        while let Ok(e) = rx.try_recv() {
            host_step(&mut host, &e).unwrap_or_else(|w| panic!("{stray:?}: the host refuses {w}"));
        }
        assert!(
            host.is_empty(),
            "{stray:?}: the contact stays down on the host: {host:?}"
        );
        assert_eq!(sender_view(&s).len(), 0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Host {
    Hover,
    Down,
}

/// What the host's tracker does with a client event's lifecycle (vetro-input `Tracker`):
/// `Err` is a refusal. One tool per pointer id, as Android assigns them, and at most one pen id
/// (the tracker has a single pen slot, which this per-id model matches only for one pen).
fn host_step(state: &mut HashMap<u32, Host>, e: &PointerEvent) -> Result<(), String> {
    use PointerAction::*;
    let cur = state.get(&e.pointer_id).copied();
    let pen = e.tool != PointerTool::Finger;
    let next = match (e.action, cur) {
        (Down, None) | (Down, Some(Host::Hover)) => Some(Host::Down),
        // A second down: refused and harmless, the contact stays down on both sides.
        (Down, Some(Host::Down)) => Some(Host::Down),
        (Move, Some(Host::Down)) => Some(Host::Down),
        (Up | Cancel, Some(Host::Down)) => None,
        (HoverMove, None | Some(Host::Hover)) if pen => Some(Host::Hover),
        (HoverExit | Cancel, Some(Host::Hover)) if pen => None,
        _ => return Err(format!("{:?} for {:?} in {cur:?}", e.action, e.pointer_id)),
    };
    match next {
        Some(s) => state.insert(e.pointer_id, s),
        None => state.remove(&e.pointer_id),
    };
    Ok(())
}

/// The sender's own view: which pointers it believes the host has, and how.
fn sender_view(s: &Sender) -> HashMap<u32, Host> {
    s.active_view()
        .map(|(id, down)| (id, if down { Host::Down } else { Host::Hover }))
        .collect()
}

#[derive(Debug, Clone)]
enum Op {
    Send(u32, PointerAction, u64),
    /// The session's writer takes this many queued events.
    Drain(usize),
}

fn op() -> impl Strategy<Value = Op> {
    use PointerAction::*;
    let action = prop_oneof![
        Just(Down),
        Just(Move),
        Just(Up),
        Just(Cancel),
        Just(HoverMove),
        Just(HoverExit)
    ];
    prop_oneof![
        8 => (0u32..3, action, 0u64..5).prop_map(|(id, a, dt)| Op::Send(id, a, dt)),
        1 => (0usize..700).prop_map(Op::Drain),
    ]
}

proptest! {
    #![proptest_config(cases(128))]

    /// C-4: whatever the app sends and however full the queue gets, every event the client
    /// queues is one the host's tracker accepts (a repeated down aside, which it refuses and which
    /// changes nothing), client time never goes back, and the client's view of the host's
    /// contacts equals what the queued events leave on the host. So no contact is left down on
    /// the host by the client. Ids 0–1 are fingers, 2 the pen (the host has one pen slot).
    #[test]
    fn c4_the_host_accepts_every_queued_event(ops in proptest::collection::vec(op(), 0..1500)) {
        let (mut s, rx) = channel();
        let mut rx = rx.queue().try_lock().expect("unshared");
        let mut host = HashMap::new();
        let (mut ts, mut last) = (0u64, 0u64);
        let take = |rx: &mut tokio::sync::mpsc::Receiver<PointerEvent>,
                        n: usize,
                        host: &mut HashMap<u32, Host>,
                        last: &mut u64|
         -> Result<(), TestCaseError> {
            for _ in 0..n {
                let Ok(e) = rx.try_recv() else { break };
                prop_assert!(e.client_ts_us >= *last, "time went back");
                *last = e.client_ts_us;
                if let Err(why) = host_step(host, &e) {
                    prop_assert!(false, "the host refuses {}", why);
                }
            }
            Ok(())
        };
        for op in ops {
            match op {
                Op::Send(id, action, dt) => {
                    // The app's clock jitters back by up to 2 µs, as two event sources can.
                    ts += dt;
                    let tool = if id < 2 { PointerTool::Finger } else { PointerTool::Pen };
                    // A finger never hovers (touch screens report no hover for it).
                    let action = match action {
                        PointerAction::HoverMove | PointerAction::HoverExit if id < 2 => PointerAction::Move,
                        a => a,
                    };
                    s.send(PointerEvent {
                        client_ts_us: ts.saturating_sub(2),
                        pointer_id: id,
                        tool,
                        action,
                        x: 1,
                        y: 2,
                        pressure: 3,
                        tilt_x: 0,
                        tilt_y: 0,
                        rotation_deg: 0,
                        buttons: 0,
                    });
                }
                Op::Drain(n) => take(&mut rx, n, &mut host, &mut last)?,
            }
        }
        take(&mut rx, usize::MAX, &mut host, &mut last)?;
        prop_assert_eq!(&sender_view(&s), &host);
        // One more sample after everything drained: a queue that had overflowed now sends its
        // cancels, after which the two views agree too.
        s.send(PointerEvent {
            client_ts_us: ts,
            pointer_id: 99,
            tool: PointerTool::Finger,
            action: PointerAction::Move,
            x: 0, y: 0, pressure: 0, tilt_x: 0, tilt_y: 0, rotation_deg: 0, buttons: 0,
        });
        take(&mut rx, usize::MAX, &mut host, &mut last)?;
        prop_assert_eq!(sender_view(&s), host);
    }
}
