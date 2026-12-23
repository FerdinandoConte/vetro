//! When the tray starts the engine, and what it says when the engine does not stay on
//! (ARCHITECTURE sections 5.5 and 14). Autostart runs only the tray, because the engine is a console
//! program that would flash a window at logon; the tray starts it hidden. `app` passes [`spawn`] with
//! the engine's exe; the tests pass a fake one.

use crate::conn::RETRY;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::sync::oneshot::{self, error::TryRecvError};
use tokio::time::Instant;
use vetro_ipc::ERROR_PREFIX;

/// Starts in a row before the tray gives up: at 0, 2, 8, 22 and 52 s for an engine that always fails.
pub const MAX_STARTS: u32 = 5;

/// An engine that served this tray for this long was fine: the count starts again.
pub const STABLE: Duration = Duration::from_secs(300);

/// An engine this tray started: why it ended, once it has.
pub type Running = oneshot::Receiver<String>;

/// Starts the engine again after an unexpected end. `start` gives `None` when this tray starts no
/// engine (a debug build, no exe).
///
/// Never two engines: `missing` is called only when the pipe does not exist, and starts nothing
/// while the last engine it started is alive. If another tray is faster, the pipe's first-instance
/// flag makes the second engine exit before it touches the port or a display (section 5.6).
pub struct Supervisor<S> {
    start: S,
    engine: Option<Running>,
    starts: u32,
    /// No start before this.
    next: Instant,
    reason: Option<String>,
    /// The last engine was told to stop.
    closed: bool,
}

impl<S: FnMut() -> Option<Running>> Supervisor<S> {
    pub fn new(start: S) -> Self {
        Self {
            start,
            engine: None,
            starts: 0,
            next: Instant::now(),
            reason: None,
            closed: false,
        }
    }

    /// The tray reached an engine. If its own has ended, this is another one (another tray was
    /// faster), so why its own ended explains nothing.
    pub fn connected(&mut self) {
        if let Some(engine) = &mut self.engine
            && !matches!(engine.try_recv(), Err(TryRecvError::Empty))
        {
            self.engine = None;
        }
    }

    /// The connection ended after `lasted`; `closed`: the engine had said that it was stopping.
    pub fn disconnected(&mut self, lasted: Duration, closed: bool) {
        self.closed = closed;
        if lasted >= STABLE {
            self.starts = 0;
            self.reason = None;
        }
    }

    /// There is no engine: starts one if it is time to. What to tell the owner, or `None` when
    /// starting the engine is up to them.
    pub fn missing(&mut self) -> Option<String> {
        if self.closed {
            return None;
        }
        if let Some(engine) = &mut self.engine {
            match engine.try_recv() {
                Err(TryRecvError::Empty) => {}
                ended => {
                    self.reason = ended.ok();
                    self.engine = None;
                }
            }
        }
        if self.engine.is_none() && self.starts < MAX_STARTS && Instant::now() >= self.next {
            self.engine = Some((self.start)()?);
            self.starts += 1;
            self.next = Instant::now() + RETRY * ((1 << self.starts) - 1);
        }
        let why = self.reason.as_deref();
        Some(if self.engine.is_none() && self.starts == MAX_STARTS {
            format!(
                "Vetro started the engine {MAX_STARTS} times and it did not stay on: {}. Fix that, \
                 then quit Vetro from its tray icon and open it again.",
                why.unwrap_or("it gave no reason")
            )
        } else if let Some(why) = why {
            format!("The engine stopped: {why}. Vetro is starting it again.")
        } else {
            "Vetro is starting the engine.".to_owned()
        })
    }
}

/// Runs the engine hidden and waits for its end on a thread of its own.
///
/// Its stderr is a log with network addresses, so it goes nowhere. Its stdout carries only the
/// reason of a failure (`vetro_ipc::ERRORS_FLAG`), as its last act, so the engine never waits for a
/// reader and does not notice a tray that has quit.
pub fn spawn(mut engine: Command) -> Running {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        engine.creation_flags(CREATE_NO_WINDOW);
    }
    let child = engine
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let why = match child.and_then(|c| c.wait_with_output()) {
            Ok(out) => reason(&out.stdout, out.status),
            Err(e) => format!("it could not be run ({e})"),
        };
        let _ = tx.send(why);
    });
    rx
}

/// Only a line marked as an error counts, so a pairing URI could not get through.
fn reason(stdout: &[u8], status: ExitStatus) -> String {
    String::from_utf8_lossy(stdout)
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix(ERROR_PREFIX))
        .map_or_else(|| format!("it gave no reason ({status})"), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why a fake engine ended: a shell that runs `script`, commands separated by `;`.
    fn end_of(script: &str) -> String {
        let shell = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", &script.replace(';', "&")]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            c
        };
        spawn(shell).blocking_recv().unwrap()
    }

    #[test]
    fn a_failed_engine_gives_its_own_reason_and_never_the_pairing_uri() {
        let why = end_of(
            "echo vetro://pair?t=secret;echo vetro-engine: port 47800 is busy;\
             echo vetro://pair?t=secret;exit 1",
        );
        assert_eq!(why, "port 47800 is busy");
    }

    #[test]
    fn an_engine_that_says_nothing_gives_its_exit_code() {
        let why = end_of("echo vetro://pair?t=secret;exit 3");
        assert!(
            why.starts_with("it gave no reason (") && why.contains('3') && !why.contains("secret"),
            "{why}"
        );
    }

    #[test]
    fn an_engine_that_cannot_be_run_says_so() {
        let why = spawn(Command::new("no-such-vetro-engine")).blocking_recv();
        assert!(why.unwrap().starts_with("it could not be run ("));
    }
}
