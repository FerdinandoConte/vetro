//! Input injection for one session (ARCHITECTURE section 5.4, ADR-0009).
//!
//! The session's input stream is read on a thread of its own, never by the session loop, so input
//! never waits behind video. The thread decodes each batch, injects it through
//! [`vetro_input::Tracker`] into the virtual monitor's rectangle and records an
//! [`InputRecord`]. The rectangle is read again before every batch, from the monitor's name (1.5 µs
//! at p50, #175). If the monitor moved or changed mode, everything that is down is cancelled: the
//! next touch, and a pen that only hovers, follow the new place.
//!
//! Pairing is checked before every batch too: an unpaired device's input stops at once, also
//! while the session loop is busy and closes the session later (#175).
//!
//! Bounds: the thread reads the next batch only after injecting the last one, so the rate is
//! what injection takes and what a client can queue is the input stream's receive window
//! (`4 + 512 KiB`, the size `vetro-transport` gives every stream): about 30 full batches, some
//! 8000 events. shortcut: after a network stall that backlog arrives at once and is injected
//! late, in order; drop or coalesce stale batches if device tests show late strokes. Every field was checked when the batch was decoded (section
//! 7.1); the tracker refuses what decoding cannot see (contact counts, unknown contacts, client
//! times that go back).
//!
//! The thread ends when the session loop drops the target sender (session end), when the client
//! finishes the stream, or on a stream error; it then cancels every contact still down. A
//! protocol error goes back to the session loop, which closes the session with code 1.

use crate::log;
use crate::source::Clock;
use crate::telemetry::{InputRecord, Record, Recorder};
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use vetro_input::{HOLD_REFRESH, Injector, Tracker};
use vetro_protocol::messages::InputMessage;
use vetro_transport::{Error, MsgReceiver};

/// Makes the platform's injector; called on the input thread, once per session.
pub type InjectorFactory =
    Arc<dyn Fn() -> Result<Box<dyn Injector>, vetro_input::Error> + Send + Sync>;

/// The monitor input maps to (`\\.\DISPLAYn`), set by the session loop when a stream starts.
pub(crate) type Target = watch::Receiver<Option<String>>;

/// Whether the session's device is still paired; asked before every batch, so it must be cheap.
pub(crate) type Paired = Box<dyn FnMut() -> bool + Send>;

/// A session's input thread. Dropping it waits for the thread (it blocks: off the async
/// workers), so every contact is cancelled before the next session starts.
pub(crate) struct Input(Option<JoinHandle<()>>);

impl Drop for Input {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            let _ = t.join();
        }
    }
}

pub(crate) struct Context {
    pub factory: Option<InjectorFactory>,
    pub target: Target,
    pub paired: Paired,
    pub failed: mpsc::Sender<Error>,
    pub session: u32,
    pub clock: Clock,
    pub rec: Recorder,
}

impl Input {
    /// Starts the thread; call inside the engine's runtime.
    pub fn start(rx: MsgReceiver<InputMessage>, cx: Context) -> std::io::Result<Self> {
        let rt = Handle::current();
        std::thread::Builder::new()
            .name("vetro-input".into())
            .spawn(move || run(rx, cx, &rt))
            .map(|t| Self(Some(t)))
    }
}

enum Next {
    Msg(Result<Option<InputMessage>, Error>),
    Target(bool),
    Refresh,
}

fn run(mut rx: MsgReceiver<InputMessage>, mut cx: Context, rt: &Handle) {
    // Declared first, so it is dropped last: reverted after the injector is gone.
    let _mmcss = crate::mmcss();
    // Made with the first batch that has a monitor to go to, so a session without one (--no-vdd)
    // never creates the platform's pointer devices.
    let mut factory = cx.factory.take();
    let mut inj: Option<Box<dyn Injector>> = None;
    let mut t = Tracker::new();
    let mut monitor: Option<String> = cx.target.borrow_and_update().clone();
    // A held touch frame (`Counts::held`) is repeated this late, even if another came meanwhile:
    // repeating the contacts where they are changes nothing.
    let mut refresh: Option<Instant> = None;
    loop {
        let next = rt.block_on(async {
            tokio::select! {
                biased;
                r = cx.target.changed() => Next::Target(r.is_ok()),
                m = rx.recv() => Next::Msg(m),
                () = tokio::time::sleep_until(refresh.unwrap_or_else(Instant::now)), if refresh.is_some() => Next::Refresh,
            }
        });
        match next {
            Next::Target(false) => break,
            Next::Target(true) => {
                monitor = cx.target.borrow_and_update().clone();
                if let Some(i) = inj.as_deref_mut() {
                    t.cancel_all(i);
                }
                t.set_rect(None);
            }
            Next::Refresh => {
                refresh = None;
                if let Some(i) = inj.as_deref_mut() {
                    t.refresh(i);
                }
            }
            Next::Msg(Ok(Some(InputMessage::Batch(events)))) => {
                let recv_us = cx.clock.now_us();
                if !(cx.paired)() {
                    // Still read, so the client sees the session's own close, not a broken stream.
                    if let Some(i) = inj.as_deref_mut() {
                        t.cancel_all(i);
                    }
                    continue;
                }
                if inj.is_none()
                    && monitor.is_some()
                    && let Some(f) = factory.take()
                {
                    inj = f()
                        .inspect_err(|e| {
                            log(format_args!("input injection off for this session: {e}"))
                        })
                        .ok();
                }
                // Without an injector (no monitor, or none on this platform) input is read and
                // dropped, so the stream's flow-control credit keeps moving (section 8).
                let Some(i) = inj.as_deref_mut() else {
                    continue;
                };
                let rect = monitor.as_deref().and_then(|m| i.monitor_rect(m));
                if rect != t.rect() {
                    t.cancel_all(i);
                    t.set_rect(rect);
                }
                let c = t.apply(&events, i);
                if c.held > 0 {
                    refresh = Some(Instant::now() + HOLD_REFRESH);
                }
                cx.rec.record(Record::Input(InputRecord {
                    session: cx.session,
                    client_us: events.last().map_or(0, |e| e.client_ts_us),
                    recv_us,
                    inject_us: cx.clock.now_us(),
                    events: events.len() as u32,
                    frames: c.frames,
                    rejected: c.rejected,
                    errors: c.errors,
                }));
            }
            Next::Msg(Ok(None)) => break,
            Next::Msg(Err(e)) => {
                // A closed connection is the session ending, not something to report.
                if !matches!(e, Error::Connection(_)) {
                    let _ = cx.failed.try_send(e);
                }
                break;
            }
        }
    }
    if let Some(i) = inj.as_deref_mut() {
        t.cancel_all(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::telemetry::Telemetry;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use vetro_input::{Pen, PenPhase, Phase, Rect, Touch};
    use vetro_protocol::messages::{PointerAction, PointerEvent, PointerTool};
    use vetro_transport::{Client, ClientSession, Host, HostSession, Identity, PeerStream};

    const WAIT: Duration = Duration::from_secs(10);
    const RECT: Rect = Rect {
        left: 0,
        top: 0,
        width: 100,
        height: 100,
    };

    /// What the injector was told, and what it and the engine answer.
    struct Seen {
        touches: Mutex<Vec<Vec<Touch>>>,
        pens: Mutex<Vec<Pen>>,
        rect: Mutex<Rect>,
        paired: AtomicBool,
    }

    impl Seen {
        fn wait_for(&self, done: impl Fn(&[Vec<Touch>], &[Pen]) -> bool) {
            let deadline = std::time::Instant::now() + WAIT;
            while !done(&self.touches.lock().unwrap(), &self.pens.lock().unwrap()) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{:?} {:?}",
                    self.touches.lock().unwrap(),
                    self.pens.lock().unwrap()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn wait_for_touch(&self, phase: Phase) {
            self.wait_for(|f, _| f.iter().any(|f| f[0].phase == phase));
        }
    }

    struct Fake(Arc<Seen>);

    impl Drop for Fake {
        /// Slow, so dropping [`Input`] without waiting for its thread shows.
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    impl Injector for Fake {
        fn monitor_rect(&mut self, _: &str) -> Option<Rect> {
            Some(*self.0.rect.lock().unwrap())
        }
        fn touch(&mut self, frame: &[Touch]) -> Result<(), vetro_input::Error> {
            self.0.touches.lock().unwrap().push(frame.to_vec());
            Ok(())
        }
        fn pen(&mut self, pen: &Pen) -> Result<(), vetro_input::Error> {
            self.0.pens.lock().unwrap().push(*pen);
            Ok(())
        }
    }

    /// An input thread fed by a real connection. Take it apart in this order: `target` is then
    /// dropped before `input`, so a failing assert ends the thread and its join cannot hang.
    struct Rig {
        input: Input,
        target: watch::Sender<Option<String>>,
        c: ClientSession,
        seen: Arc<Seen>,
        _open: (HostSession, Host, Client),
    }

    /// The stream only opens with something in it: `first`.
    async fn rig(first: PointerEvent) -> Rig {
        let local = "127.0.0.1:0".parse().unwrap();
        let (client_id, host_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let host = Host::bind(local, &host_id, Some(client_id.fingerprint())).unwrap();
        let client = Client::bind(local, &client_id).unwrap();
        let addr = host.local_addr().unwrap();
        let (h, mut c) = tokio::join!(
            async { host.accept().await.unwrap().establish().await.unwrap() },
            async {
                client
                    .connect(addr, host_id.fingerprint(), None)
                    .await
                    .unwrap()
            },
        );
        send(&mut c, first).await;
        let rx = loop {
            let s = tokio::time::timeout(WAIT, h.accept_stream()).await.unwrap();
            if let PeerStream::Input(r) = s.unwrap() {
                break r;
            }
        };
        let seen = Arc::new(Seen {
            touches: Mutex::default(),
            pens: Mutex::default(),
            rect: Mutex::new(RECT),
            paired: AtomicBool::new(true),
        });
        let (for_fake, for_check) = (seen.clone(), seen.clone());
        let (target, target_rx) = watch::channel(Some(r"\\.\DISPLAY1".to_owned()));
        let (failed, _failed_rx) = mpsc::channel(1);
        let input = Input::start(
            rx,
            Context {
                factory: Some(Arc::new(move || {
                    Ok(Box::new(Fake(for_fake.clone())) as Box<dyn Injector>)
                })),
                target: target_rx,
                paired: Box::new(move || for_check.paired.load(Ordering::SeqCst)),
                failed,
                session: 0,
                clock: Clock::new(),
                rec: Telemetry::disabled().recorder(),
            },
        )
        .unwrap();
        Rig {
            input,
            target,
            c,
            seen,
            _open: (h, host, client),
        }
    }

    fn event(ts: u64, tool: PointerTool, action: PointerAction, x: u16) -> PointerEvent {
        PointerEvent {
            client_ts_us: ts,
            pointer_id: 5,
            tool,
            action,
            x,
            y: 0,
            pressure: 0,
            tilt_x: 0,
            tilt_y: 0,
            rotation_deg: 0,
            buttons: 0,
        }
    }

    fn finger(ts: u64, action: PointerAction, x: u16) -> PointerEvent {
        event(ts, PointerTool::Finger, action, x)
    }

    async fn send(c: &mut ClientSession, e: PointerEvent) {
        c.input_tx
            .send(&InputMessage::Batch(vec![e]))
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_target_cancels_the_contacts_that_are_down() {
        let Rig {
            input,
            target,
            c: _c,
            seen,
            _open,
        } = rig(finger(1, PointerAction::Down, 0)).await;
        seen.wait_for_touch(Phase::Down);
        // The stream moved to another monitor: the finger is cancelled, not carried over.
        target.send(Some(r"\\.\DISPLAY2".to_owned())).unwrap();
        seen.wait_for_touch(Phase::Cancel);
        let n = seen.touches.lock().unwrap().len();
        drop(target);
        tokio::task::spawn_blocking(move || drop(input))
            .await
            .unwrap();
        assert_eq!(Arc::strong_count(&seen), 1, "the injector is gone too");
        assert_eq!(
            seen.touches.lock().unwrap().len(),
            n,
            "nothing left to cancel at the end"
        );
    }

    /// #175: the session loop, which closes an unpaired session, can be busy for a second or two.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unpaired_device_injects_nothing_more_and_its_contacts_are_cancelled() {
        let Rig {
            input: _input,
            target: _target,
            mut c,
            seen,
            _open,
        } = rig(finger(1, PointerAction::Down, 0)).await;
        seen.wait_for_touch(Phase::Down);
        seen.paired.store(false, Ordering::SeqCst);
        send(&mut c, finger(2, PointerAction::Move, u16::MAX)).await;
        seen.wait_for_touch(Phase::Cancel);
        let touches = seen.touches.lock().unwrap();
        assert!(touches.iter().all(|f| f[0].x == 0), "{touches:?}");
    }

    /// #175: a move after a layout change went to the old pixels, maybe on another monitor.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_monitor_that_moves_during_a_gesture_cancels_it() {
        let Rig {
            input: _input,
            target: _target,
            mut c,
            seen,
            _open,
        } = rig(finger(1, PointerAction::Down, 0)).await;
        seen.wait_for_touch(Phase::Down);
        let place = |left| *seen.rect.lock().unwrap() = Rect { left, ..RECT };
        place(1000);
        send(&mut c, finger(2, PointerAction::Move, u16::MAX)).await;
        seen.wait_for_touch(Phase::Cancel);
        {
            let touches = seen.touches.lock().unwrap();
            assert!(touches.iter().all(|f| f[0].x == 0), "{touches:?}");
        }
        send(&mut c, finger(3, PointerAction::Up, 0)).await;
        send(&mut c, finger(4, PointerAction::Down, 0)).await;
        seen.wait_for(|f, _| f.last().is_some_and(|f| f[0].x == 1000));
        send(&mut c, finger(5, PointerAction::Up, 0)).await;

        // A pen that hovers leaves the old place and goes on at the new one.
        let hover = |ts| event(ts, PointerTool::Pen, PointerAction::HoverMove, 0);
        send(&mut c, hover(6)).await;
        seen.wait_for(|_, p| p.len() == 1);
        place(2000);
        send(&mut c, hover(7)).await;
        seen.wait_for(|_, p| p.len() >= 2 && p.last().is_some_and(|p| p.x == 2000));
        let pens: Vec<_> = seen
            .pens
            .lock()
            .unwrap()
            .iter()
            .map(|p| (p.phase, p.x))
            .collect();
        assert_eq!(
            pens,
            [
                (PenPhase::Hover, 1000),
                (PenPhase::Leave, 1000),
                (PenPhase::Hover, 2000)
            ]
        );
    }
}
