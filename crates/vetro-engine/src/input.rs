//! Input injection for one session (ARCHITECTURE section 5.4, ADR-0009).
//!
//! The session's input stream is read on a thread of its own, never by the session loop, so input
//! never waits behind video. The thread decodes each batch, injects it through
//! [`vetro_input::Tracker`] into the virtual monitor's rectangle and records an
//! [`InputRecord`]. The rectangle is read again at the start of every gesture (no contact down),
//! from the monitor's name, so a monitor that moved or changed mode is followed from the next
//! touch; a contact keeps the pixels it started with.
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
                if t.idle() {
                    t.set_rect(monitor.as_deref().and_then(|m| i.monitor_rect(m)));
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
    use std::time::Duration;
    use vetro_input::{Pen, Phase, Rect, Touch};
    use vetro_protocol::messages::{PointerAction, PointerEvent, PointerTool};
    use vetro_transport::{Client, Host, Identity, PeerStream};

    const WAIT: Duration = Duration::from_secs(10);

    struct Fake(Arc<Mutex<Vec<Vec<Touch>>>>);

    impl Drop for Fake {
        /// Slow, so dropping [`Input`] without waiting for its thread shows.
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    impl Injector for Fake {
        fn monitor_rect(&mut self, _: &str) -> Option<vetro_input::Rect> {
            Some(Rect {
                left: 0,
                top: 0,
                width: 100,
                height: 100,
            })
        }
        fn touch(&mut self, frame: &[Touch]) -> Result<(), vetro_input::Error> {
            self.0.lock().unwrap().push(frame.to_vec());
            Ok(())
        }
        fn pen(&mut self, _: &Pen) -> Result<(), vetro_input::Error> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_new_target_cancels_the_contacts_that_are_down() {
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
        let down = PointerEvent {
            client_ts_us: 1,
            pointer_id: 5,
            tool: PointerTool::Finger,
            action: PointerAction::Down,
            x: 0,
            y: 0,
            pressure: 0,
            tilt_x: 0,
            tilt_y: 0,
            rotation_deg: 0,
            buttons: 0,
        };
        c.input_tx
            .send(&InputMessage::Batch(vec![down]))
            .await
            .unwrap();
        let rx = loop {
            let s = tokio::time::timeout(WAIT, h.accept_stream()).await.unwrap();
            if let PeerStream::Input(r) = s.unwrap() {
                break r;
            }
        };
        let log = Arc::new(Mutex::new(Vec::new()));
        let l = log.clone();
        let (target, target_rx) = watch::channel(Some(r"\\.\DISPLAY1".to_owned()));
        let (failed, _failed_rx) = mpsc::channel(1);
        let input = Input::start(
            rx,
            Context {
                factory: Some(Arc::new(move || {
                    Ok(Box::new(Fake(l.clone())) as Box<dyn Injector>)
                })),
                target: target_rx,
                failed,
                session: 0,
                clock: Clock::new(),
                rec: Telemetry::disabled().recorder(),
            },
        )
        .unwrap();
        // Declared after `input`, so a failing assert drops it first and the join cannot hang.
        let target = target;
        let wait_for = |done: &dyn Fn(&[Vec<Touch>]) -> bool| {
            let deadline = std::time::Instant::now() + WAIT;
            while !done(&log.lock().unwrap()) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "{:?}",
                    log.lock().unwrap()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&|f| f.first().is_some_and(|f| f[0].phase == Phase::Down));
        // The stream moved to another monitor: the finger is cancelled, not carried over.
        target.send(Some(r"\\.\DISPLAY2".to_owned())).unwrap();
        wait_for(&|f| f.last().is_some_and(|f| f[0].phase == Phase::Cancel));
        let n = log.lock().unwrap().len();
        drop(target);
        tokio::task::spawn_blocking(move || drop(input))
            .await
            .unwrap();
        assert_eq!(Arc::strong_count(&log), 1, "the injector is gone too");
        assert_eq!(
            log.lock().unwrap().len(),
            n,
            "nothing left to cancel at the end"
        );
    }
}
