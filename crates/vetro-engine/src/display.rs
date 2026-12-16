//! The virtual monitor's lifetime (ARCHITECTURE section 5.1): created for a session, kept for a
//! grace period after it, so a short Wi-Fi drop does not reshuffle the owner's windows.

use crate::log;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use vetro_display::{Error, Mode, Monitor, VirtualDisplay};

/// The one virtual monitor, shared by the sessions that follow each other.
#[derive(Clone)]
pub(crate) struct Display {
    state: Arc<Mutex<State>>,
    grace: Duration,
}

struct State {
    vdd: Box<dyn VirtualDisplay>,
    /// Bumped by every session that takes the monitor and by [`Display::remove_now`], so the
    /// removal timer of an earlier session does nothing.
    holder: u64,
}

/// A session's hold on the monitor. Dropping it starts the grace period.
pub(crate) struct Lease {
    display: Display,
    holder: u64,
}

impl Display {
    pub fn new(vdd: Box<dyn VirtualDisplay>, grace: Duration) -> Self {
        let state = Arc::new(Mutex::new(State { vdd, holder: 0 }));
        Self { state, grace }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The monitor in `mode`: created, or the one still there from the last session, switched
    /// if its mode differs. Blocks while Windows changes the desktop.
    pub fn acquire(&self, mode: Mode) -> Result<(Lease, Monitor), Error> {
        let start = Instant::now();
        let mut state = self.lock();
        state.holder += 1;
        // Before `create`: if that fails, an earlier session's monitor still gets its timer.
        let lease = Lease {
            display: self.clone(),
            holder: state.holder,
        };
        let created = state.vdd.create(mode);
        // `lease` locks when it drops on the error path below.
        drop(state);
        let monitor = created?;
        log(format_args!(
            "virtual monitor {} at {mode}, ready in {} ms",
            monitor.name,
            start.elapsed().as_millis()
        ));
        Ok((lease, monitor))
    }

    /// Removes the monitor without a grace period: at start (a crashed engine left it) and at a
    /// clean stop. Blocks.
    pub fn remove_now(&self) {
        let mut state = self.lock();
        state.holder += 1;
        remove(&mut state);
    }

    /// Removes the monitor unless another session took it since.
    fn expire(&self, holder: u64) {
        let mut state = self.lock();
        if state.holder == holder {
            remove(&mut state);
        }
    }
}

fn remove(state: &mut State) {
    if let Err(e) = state.vdd.remove() {
        log(format_args!("virtual monitor not removed: {e}"));
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let (display, holder) = (self.display.clone(), self.holder);
        // A thread, not a tokio task: the removal blocks, and the lease can drop anywhere.
        let timer = std::thread::Builder::new()
            .name("vdd-grace".into())
            .spawn(move || {
                std::thread::sleep(display.grace);
                display.expire(holder);
            });
        if timer.is_err() {
            self.display.expire(holder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRACE: Duration = Duration::from_millis(300);

    fn mode(refresh_hz: u32) -> Mode {
        Mode {
            width: 2960,
            height: 1848,
            refresh_hz,
        }
    }

    #[derive(Clone, Default)]
    struct Fake {
        calls: Arc<Mutex<Vec<String>>>,
        fail: Arc<Mutex<bool>>,
    }

    impl VirtualDisplay for Fake {
        fn create(&mut self, mode: Mode) -> Result<Monitor, Error> {
            if *self.fail.lock().unwrap() {
                return Err(Error::DriverMissing);
            }
            self.calls.lock().unwrap().push(mode.to_string());
            Ok(Monitor {
                name: "fake".into(),
                adapter_luid: 7,
            })
        }

        fn remove(&mut self) -> Result<(), Error> {
            self.calls.lock().unwrap().push("remove".into());
            Ok(())
        }
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    fn display() -> (Fake, Display) {
        let fake = Fake::default();
        (fake.clone(), Display::new(Box::new(fake), GRACE))
    }

    #[test]
    fn removed_once_the_grace_period_is_over_and_not_before() {
        let (fake, d) = display();
        let (lease, monitor) = d.acquire(mode(120)).unwrap();
        assert_eq!(monitor.adapter_luid, 7);
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls(), ["2960x1848@120"], "kept while in use");
        drop(lease);
        assert_eq!(fake.calls(), ["2960x1848@120"], "kept in the grace period");
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls(), ["2960x1848@120", "remove"]);
    }

    #[test]
    fn a_session_within_the_grace_period_keeps_the_monitor() {
        let (fake, d) = display();
        drop(d.acquire(mode(120)).unwrap());
        let held = d.acquire(mode(60)).unwrap();
        std::thread::sleep(GRACE * 2);
        assert_eq!(
            fake.calls(),
            ["2960x1848@120", "2960x1848@60"],
            "switched in place; the first session's timer does nothing"
        );
        drop(held);
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls().last().unwrap(), "remove");
    }

    #[test]
    fn a_failed_create_still_removes_the_earlier_monitor() {
        let (fake, d) = display();
        drop(d.acquire(mode(120)).unwrap());
        *fake.fail.lock().unwrap() = true;
        assert_eq!(d.acquire(mode(60)).err(), Some(Error::DriverMissing));
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls(), ["2960x1848@120", "remove"]);
    }

    #[test]
    fn a_clean_stop_removes_at_once_and_only_once() {
        let (fake, d) = display();
        drop(d.acquire(mode(120)).unwrap());
        d.remove_now();
        assert_eq!(fake.calls(), ["2960x1848@120", "remove"]);
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls().len(), 2, "the old timer does nothing");
    }
}
