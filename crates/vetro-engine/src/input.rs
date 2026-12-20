//! Input injection for one session (ARCHITECTURE section 5.4, ADR-0009).
//!
//! The session's input stream is read on a thread of its own, never by the session loop, so input
//! never waits behind video. The thread decodes each batch, injects it through
//! [`vetro_input::Tracker`] into the virtual monitor's rectangle and records an
//! [`InputRecord`]. The rectangle is read again at the start of every gesture (no contact down),
//! from the monitor's name, so a monitor that moved or changed mode is followed from the next
//! touch; a contact keeps the pixels it started with.
//!
//! Bounds: the thread reads the next batch only after injecting the last one, so what a client
//! can queue is the input stream's flow-control window (one 16 KiB message, section 8), and the
//! rate is what injection takes. Every field was checked when the batch was decoded (section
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
    // Made with the first batch that has a monitor to go to, so a session without one (--no-vdd)
    // never creates the platform's pointer devices.
    let mut factory = cx.factory.take();
    let mut inj: Option<Box<dyn Injector>> = None;
    let mut t = Tracker::new();
    let mut monitor: Option<String> = None;
    // A held touch frame (`Counts::held`) is repeated this late unless another came meanwhile.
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
