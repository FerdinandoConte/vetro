//! Touch and pen from the app to the host (ARCHITECTURE sections 6.2 and 5.4, M1-10).
//!
//! The app's UI thread hands each sample to [`Sender::send`] (through `nativeInput`, whose records
//! [`event`] checks); the session's input writer drains the queue into `InputMessage::Batch`es of
//! at most 256 events. The queue is a bounded lock-free channel, so the UI thread never waits and
//! shares no lock with the session (section 10). When it is full, samples are dropped until there
//! is room for a `Cancel` of every pointer the host believes is down or hovering, which goes
//! first: a lost `Up` never leaves a contact stuck, and a lost `Down` never becomes a stray click.

use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};
use vetro_protocol::messages::{
    InputMessage, MAX_INPUT_EVENTS, PointerAction, PointerEvent, PointerTool,
};
use vetro_transport::MsgSender;

/// Samples waiting for the writer: two full batches, about 0.2 s of ten fingers at 240 Hz.
pub const QUEUE: usize = 512;

/// `i64`s per record of `nativeInput`: time (ns, `System.nanoTime` base), pointer id, tool
/// (0 finger, 1 pen, 2 eraser), action (0 down, 1 move, 2 up, 3 cancel, 4 hover move, 5 hover
/// exit), x, y, pressure (0..=65535), tilt x, tilt y (degrees, -90..=90), rotation (degrees,
/// 0..360), buttons (1 barrel, 2 secondary).
pub const RECORD: usize = 11;

/// The app's end of the input queue. One per `nativeStart`; it outlives reconnects.
pub struct Sender {
    tx: mpsc::Sender<PointerEvent>,
    /// What the host was sent as down or hovering and not yet up, cancelled or gone.
    active: Vec<Active>,
    /// The queue was full: drop samples until the cancels fit.
    lost: bool,
    last_ts: u64,
}

#[derive(Clone, Copy)]
struct Active {
    id: u32,
    tool: PointerTool,
    down: bool,
    x: u16,
    y: u16,
}

/// The session's end of the input queue; each connection's writer holds it in turn.
#[derive(Clone)]
pub struct Receiver(Arc<Mutex<mpsc::Receiver<PointerEvent>>>);

impl core::fmt::Debug for Receiver {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("input::Receiver")
    }
}

pub fn channel() -> (Sender, Receiver) {
    let (tx, rx) = mpsc::channel(QUEUE);
    let s = Sender {
        tx,
        active: Vec::new(),
        lost: false,
        last_ts: 0,
    };
    (s, Receiver(Arc::new(Mutex::new(rx))))
}

impl Sender {
    /// Queues one sample, never waiting. Timestamps are made monotonic (the host refuses time
    /// going back); a move, up or cancel for a pointer the host does not have is dropped.
    pub fn send(&mut self, mut e: PointerEvent) {
        e.client_ts_us = e.client_ts_us.max(self.last_ts);
        self.last_ts = e.client_ts_us;
        if self.lost {
            if self.tx.capacity() <= self.active.len() {
                return;
            }
            for a in self.active.drain(..) {
                let _ = self.tx.try_send(cancel(a, e.client_ts_us));
            }
            self.lost = false;
        }
        let i = self.active.iter().position(|a| a.id == e.pointer_id);
        let down = i.is_some_and(|i| self.active[i].down);
        let known = match e.action {
            PointerAction::Move | PointerAction::Up => down,
            PointerAction::Cancel => i.is_some(),
            // The host refuses a hover for a contact that is down and keeps it down, so taking
            // one would lose the contact here and drop its `Up` (#136).
            PointerAction::HoverExit => i.is_some() && !down,
            PointerAction::HoverMove => !down,
            PointerAction::Down => true,
        };
        if !known {
            return;
        }
        let now = Active {
            id: e.pointer_id,
            tool: e.tool,
            down: matches!(e.action, PointerAction::Down | PointerAction::Move),
            x: e.x,
            y: e.y,
        };
        let action = e.action;
        match self.tx.try_send(e) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.lost = true;
                return;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return,
        }
        match (action, i) {
            (PointerAction::Cancel | PointerAction::HoverExit, Some(i)) => {
                self.active.swap_remove(i);
            }
            // A pen that lifts also leaves range on the host; Android's hover enter brings it back.
            (PointerAction::Up, Some(i)) => {
                self.active.swap_remove(i);
            }
            (_, Some(i)) => self.active[i] = now,
            (_, None) => self.active.push(now),
        }
    }
}

#[cfg(test)]
impl Sender {
    /// `(pointer id, down)` of each pointer the host was sent as down or hovering.
    pub(crate) fn active_view(&self) -> impl Iterator<Item = (u32, bool)> + '_ {
        self.active.iter().map(|a| (a.id, a.down))
    }
}

#[cfg(test)]
impl Receiver {
    pub(crate) fn queue(&self) -> &Mutex<mpsc::Receiver<PointerEvent>> {
        &self.0
    }
}

fn cancel(a: Active, ts: u64) -> PointerEvent {
    PointerEvent {
        client_ts_us: ts,
        pointer_id: a.id,
        tool: a.tool,
        action: PointerAction::Cancel,
        x: a.x,
        y: a.y,
        pressure: 0,
        tilt_x: 0,
        tilt_y: 0,
        rotation_deg: 0,
        buttons: 0,
    }
}

/// One `nativeInput` record as an event on the session clock, or `None` if any field is out of
/// the protocol's range. `now_us` (session clock) and `now_ns` (the record's clock) are read
/// together, so the record's age moves it back from `now_us`.
pub fn event(r: &[i64; RECORD], now_us: u64, now_ns: i64) -> Option<PointerEvent> {
    let age_us = u64::try_from(now_ns.saturating_sub(r[0]) / 1000).unwrap_or(0);
    let tool = match r[2] {
        0 => PointerTool::Finger,
        1 => PointerTool::Pen,
        2 => PointerTool::Eraser,
        _ => return None,
    };
    let action = match r[3] {
        0 => PointerAction::Down,
        1 => PointerAction::Move,
        2 => PointerAction::Up,
        3 => PointerAction::Cancel,
        4 => PointerAction::HoverMove,
        5 => PointerAction::HoverExit,
        _ => return None,
    };
    let tilt = |v: i64| i8::try_from(v).ok().filter(|t| (-90..=90).contains(t));
    let buttons = u8::try_from(r[10])
        .ok()
        .filter(|b| b & !(PointerEvent::BUTTON_BARREL | PointerEvent::BUTTON_SECONDARY) == 0)?;
    Some(PointerEvent {
        client_ts_us: now_us.saturating_sub(age_us),
        pointer_id: u32::try_from(r[1]).ok()?,
        tool,
        action,
        x: u16::try_from(r[4]).ok()?,
        y: u16::try_from(r[5]).ok()?,
        pressure: u16::try_from(r[6]).ok()?,
        tilt_x: tilt(r[7])?,
        tilt_y: tilt(r[8])?,
        rotation_deg: u16::try_from(r[9]).ok().filter(|&d| d < 360)?,
        buttons,
    })
}

/// Writes the queue to the input stream until the stream fails. What was queued before this
/// connection is stale (its host session is gone, or none existed) and is dropped.
pub(crate) async fn forward(rx: &Receiver, mut tx: MsgSender<InputMessage>) {
    let mut rx = rx.0.lock().await;
    while rx.try_recv().is_ok() {}
    let mut buf = Vec::with_capacity(MAX_INPUT_EVENTS);
    while rx.recv_many(&mut buf, MAX_INPUT_EVENTS).await > 0 {
        let msg = InputMessage::Batch(buf);
        if tx.send(&msg).await.is_err() {
            return;
        }
        let InputMessage::Batch(b) = msg;
        buf = b;
        buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vetro_protocol::messages::encode_framed;

    fn ev(ts: u64, id: u32, tool: PointerTool, action: PointerAction) -> PointerEvent {
        PointerEvent {
            client_ts_us: ts,
            pointer_id: id,
            tool,
            action,
            x: 100,
            y: 200,
            pressure: 0,
            tilt_x: 0,
            tilt_y: 0,
            rotation_deg: 0,
            buttons: 0,
        }
    }

    fn drain(rx: &Receiver) -> Vec<(u32, PointerAction, u64)> {
        let mut rx = rx.0.try_lock().unwrap();
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|e| (e.pointer_id, e.action, e.client_ts_us))
            .collect()
    }

    use PointerAction::*;
    use PointerTool::*;

    #[test]
    fn time_never_goes_back_and_unknown_pointers_are_dropped() {
        let (mut s, rx) = channel();
        s.send(ev(10, 1, Finger, Move)); // never went down
        s.send(ev(10, 1, Finger, Down));
        s.send(ev(5, 1, Finger, Move));
        s.send(ev(20, 1, Finger, Up));
        s.send(ev(30, 1, Finger, Up)); // already up
        s.send(ev(30, 2, Pen, HoverExit)); // never hovered
        assert_eq!(drain(&rx), [(1, Down, 10), (1, Move, 10), (1, Up, 20)]);
    }

    #[test]
    fn a_full_queue_cancels_what_is_down_before_anything_else() {
        let (mut s, rx) = channel();
        s.send(ev(1, 1, Finger, Down));
        s.send(ev(1, 9, Pen, HoverMove));
        for t in 2..=QUEUE as u64 {
            s.send(ev(t, 1, Finger, Move));
        }
        // The last move and these two find the queue full: the up is lost, so the host would
        // keep the finger down.
        s.send(ev(600, 1, Finger, Up));
        s.send(ev(601, 9, Pen, HoverMove));
        assert_eq!(drain(&rx).len(), QUEUE);
        s.send(ev(602, 2, Finger, Down));
        assert_eq!(
            drain(&rx),
            [(1, Cancel, 602), (9, Cancel, 602), (2, Down, 602)]
        );
        // The cancelled finger's later samples are dropped; the new one goes on.
        s.send(ev(603, 1, Finger, Move));
        s.send(ev(603, 2, Finger, Up));
        assert_eq!(drain(&rx), [(2, Up, 603)]);
    }

    #[test]
    fn a_pen_that_lifts_leaves_range_until_it_hovers_again() {
        let (mut s, rx) = channel();
        s.send(ev(1, 3, Pen, Down));
        s.send(ev(2, 3, Pen, Up));
        s.send(ev(3, 3, Pen, Move)); // not down any more
        s.send(ev(4, 3, Pen, HoverExit)); // not in range any more
        s.send(ev(5, 3, Pen, HoverMove)); // Android's hover enter
        s.send(ev(6, 3, Pen, HoverExit));
        assert_eq!(
            drain(&rx),
            [
                (3, Down, 1),
                (3, Up, 2),
                (3, HoverMove, 5),
                (3, HoverExit, 6)
            ]
        );
    }

    #[test]
    fn a_pen_lifted_away_quickly_is_not_cancelled_later() {
        let (mut s, rx) = channel();
        s.send(ev(1, 3, Pen, Down));
        s.send(ev(2, 3, Pen, Up));
        // Up, then nothing: an overflow later has no pen left to cancel.
        s.send(ev(3, 1, Finger, Down));
        for t in 0..=QUEUE as u64 {
            s.send(ev(4 + t, 1, Finger, Move));
        }
        drain(&rx);
        s.send(ev(1_000, 2, Finger, Down));
        assert_eq!(drain(&rx), [(1, Cancel, 1_000), (2, Down, 1_000)]);
    }

    #[test]
    fn records_map_to_events() {
        let r = [1_000_000, 7, 1, 0, 65_535, 0, 32_768, -90, 90, 359, 3];
        let e = event(&r, 10_000, 3_000_000).unwrap();
        assert_eq!(e.client_ts_us, 8_000, "2 ms old");
        assert_eq!((e.pointer_id, e.tool, e.action), (7, Pen, Down));
        assert_eq!((e.x, e.y, e.pressure), (65_535, 0, 32_768));
        assert_eq!(
            (e.tilt_x, e.tilt_y, e.rotation_deg, e.buttons),
            (-90, 90, 359, 3)
        );
        // The codes `InputMapper.kt` sends.
        for (code, tool) in [Finger, Pen, Eraser].into_iter().enumerate() {
            let mut r = r;
            r[2] = code as i64;
            assert_eq!(event(&r, 0, 0).unwrap().tool, tool);
        }
        for (code, action) in [Down, Move, Up, Cancel, HoverMove, HoverExit]
            .into_iter()
            .enumerate()
        {
            let mut r = r;
            r[3] = code as i64;
            assert_eq!(event(&r, 0, 0).unwrap().action, action);
        }
        // A record newer than "now" is now; one older than the session is its start.
        assert_eq!(event(&r, 10_000, 0).unwrap().client_ts_us, 10_000);
        assert_eq!(event(&r, 10, i64::MAX).unwrap().client_ts_us, 0);
        for (field, bad) in [
            (1, -1),
            (2, 3),
            (3, 6),
            (4, 65_536),
            (7, 91),
            (9, 360),
            (10, 4),
        ] {
            let mut b = r;
            b[field] = bad;
            assert_eq!(event(&b, 0, 0), None, "field {field} = {bad}");
        }
    }

    proptest! {
        /// Whatever the app passes, a record is refused or becomes an event the host accepts.
        #[test]
        fn any_record_is_refused_or_valid(
            r in proptest::array::uniform11(prop_oneof![any::<i64>(), -400i64..70_000]),
            now_us in any::<u64>(),
            now_ns in any::<i64>(),
        ) {
            if let Some(e) = event(&r, now_us, now_ns) {
                prop_assert!(e.client_ts_us <= now_us);
                let mut buf = Vec::new();
                prop_assert!(encode_framed(&InputMessage::Batch(vec![e]), &mut buf).is_ok());
            }
        }
    }
}
