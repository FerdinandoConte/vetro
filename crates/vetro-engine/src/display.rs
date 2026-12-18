//! The virtual monitor's lifetime (ARCHITECTURE section 5.1): created for a session, kept for a
//! grace period after it, so a short Wi-Fi drop does not reshuffle the owner's windows.

use crate::log;
use std::fs::File;
use std::path::PathBuf;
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
    /// The last failed removal, so that each retry does not log the same line.
    failure: Option<Error>,
    /// A `create` worked and is not undone yet. Without it the monitor is not ours to touch.
    held: bool,
    /// This file exists while the engine has turned on a monitor that was off, so that after a
    /// crash the next engine knows the monitor is Vetro's and not the owner's.
    marker: Option<PathBuf>,
}

/// A session's hold on the monitor. Dropping it starts the grace period.
pub(crate) struct Lease {
    display: Display,
    holder: u64,
}

impl Display {
    pub fn new(vdd: Box<dyn VirtualDisplay>, grace: Duration, marker: Option<PathBuf>) -> Self {
        let state = Arc::new(Mutex::new(State {
            vdd,
            holder: 0,
            failure: None,
            held: false,
            marker,
        }));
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
        let created = state.create(mode);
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

    /// At engine start: takes off the monitor an engine that crashed left on, and no other.
    /// Blocks.
    pub fn recover(&self) {
        let mut state = self.lock();
        let left_by_us = state.marker.as_ref().is_some_and(|m| m.exists());
        match (state.vdd.is_on(), left_by_us) {
            // Also when the state cannot be read: the marker says it is ours, so keep trying.
            (Ok(true) | Err(_), true) => {
                log(format_args!(
                    "the last engine did not stop cleanly: removing its virtual monitor"
                ));
                state.held = true;
                if !state.remove() {
                    // As after a session: a lease that ends now keeps trying.
                    state.holder += 1;
                    let lease = Lease {
                        display: self.clone(),
                        holder: state.holder,
                    };
                    drop(state);
                    drop(lease);
                }
            }
            (Ok(true), false) => log(format_args!(
                "the virtual monitor is already on, not by Vetro: left as it is"
            )),
            (Ok(false), _) => state.unmark(),
            (Err(e), false) => log(format_args!("virtual monitor state unknown: {e}")),
        }
    }

    /// Removes the monitor without a grace period, at a clean stop. Blocks.
    pub fn remove_now(&self) {
        let mut state = self.lock();
        state.holder += 1;
        state.remove();
    }

    /// Removes the monitor unless another session took it since. `false`: it is still there and
    /// nobody else will remove it, so try again later (with the lid closed it can be the only
    /// screen, and then it has to stay).
    fn expire(&self, holder: u64) -> bool {
        let mut state = self.lock();
        state.holder != holder || state.remove()
    }
}

impl State {
    fn create(&mut self, mode: Mode) -> Result<Monitor, Error> {
        // A monitor that is on already is not Vetro's: no marker, and `remove` puts it back.
        let was_off = !self.held && !self.vdd.is_on()?;
        if was_off {
            self.mark()?;
        }
        let created = self.vdd.create(mode, self.held);
        if created.is_ok() {
            self.held = true;
        } else if was_off {
            // It can have come on before the failure, and stayed: then it is ours to remove.
            self.held = self.vdd.is_on() != Ok(false);
            if !self.held {
                self.unmark();
            }
        }
        created
    }

    /// `false`: the monitor is still there.
    fn remove(&mut self) -> bool {
        if !self.held {
            return true;
        }
        match self.vdd.remove() {
            Ok(()) => {
                self.held = false;
                self.failure = None;
                self.unmark();
            }
            Err(e) => {
                if self.failure.as_ref() != Some(&e) {
                    log(format_args!("virtual monitor not removed yet: {e}"));
                }
                self.failure = Some(e);
            }
        }
        !self.held
    }

    fn mark(&self) -> Result<(), Error> {
        let Some(m) = &self.marker else { return Ok(()) };
        // On disk before the desktop changes, so it also survives a power cut.
        File::create(m)
            .and_then(|f| f.sync_all())
            .map_err(|e| Error::Os(format!("{}: {e}", m.display())))
    }

    fn unmark(&self) {
        if let Some(m) = &self.marker
            && let Err(e) = std::fs::remove_file(m)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log(format_args!("{}: {e}", m.display()));
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let (display, holder) = (self.display.clone(), self.holder);
        // A thread, not a tokio task: the removal blocks, and the lease can drop anywhere.
        let timer = std::thread::Builder::new()
            .name("vdd-grace".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(display.grace);
                    if display.expire(holder) {
                        break;
                    }
                }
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
        on: Arc<Mutex<bool>>,
        /// How many removals fail, as with the lid closed.
        stuck: Arc<Mutex<u32>>,
        /// A `create` that fails has turned the monitor on and leaves it on.
        half: Arc<Mutex<bool>>,
        /// How many reads of the state fail.
        blind: Arc<Mutex<u32>>,
        blind_after_create: Arc<Mutex<bool>>,
        /// What `remove` goes back to, as `Vdd` keeps it.
        found_on: Arc<Mutex<Option<bool>>>,
    }

    impl VirtualDisplay for Fake {
        fn is_on(&self) -> Result<bool, Error> {
            let mut blind = self.blind.lock().unwrap();
            if *blind > 0 {
                *blind -= 1;
                return Err(Error::Os("unreadable".into()));
            }
            Ok(*self.on.lock().unwrap())
        }

        fn create(&mut self, mode: Mode, ours: bool) -> Result<Monitor, Error> {
            if *self.fail.lock().unwrap() {
                if *self.half.lock().unwrap() {
                    *self.on.lock().unwrap() = true;
                }
                *self.blind.lock().unwrap() = (*self.blind_after_create.lock().unwrap()).into();
                return Err(Error::DriverMissing);
            }
            self.calls.lock().unwrap().push(mode.to_string());
            let was_on = std::mem::replace(&mut *self.on.lock().unwrap(), true);
            (self.found_on.lock().unwrap()).get_or_insert(was_on && !ours);
            Ok(Monitor {
                name: "fake".into(),
                adapter_luid: 7,
            })
        }

        fn remove(&mut self) -> Result<(), Error> {
            let mut stuck = self.stuck.lock().unwrap();
            if *stuck > 0 {
                *stuck -= 1;
                return Err(Error::OnlyDisplay);
            }
            self.calls.lock().unwrap().push("remove".into());
            *self.on.lock().unwrap() = self.found_on.lock().unwrap().take().unwrap_or(false);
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
        (fake.clone(), Display::new(Box::new(fake), GRACE, None))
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

    /// Each test has its own marker file.
    fn marked(test: &str) -> (Fake, Display, PathBuf) {
        let marker = std::env::temp_dir().join(format!("vetro-{test}-{}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let fake = Fake::default();
        let d = Display::new(Box::new(fake.clone()), GRACE, Some(marker.clone()));
        (fake, d, marker)
    }

    #[test]
    fn the_marker_is_there_exactly_while_vetro_has_turned_the_monitor_on() {
        let (fake, d, marker) = marked("marker");
        *fake.fail.lock().unwrap() = true;
        assert!(d.acquire(mode(120)).is_err());
        assert!(!marker.exists(), "nothing was turned on");
        *fake.fail.lock().unwrap() = false;
        let lease = d.acquire(mode(120)).unwrap();
        assert!(marker.exists());
        d.remove_now();
        assert!(!marker.exists());
        drop(lease);

        // Turned on by the owner: never marked, so a crash here leaves it on.
        *fake.on.lock().unwrap() = true;
        let _lease = d.acquire(mode(120)).unwrap();
        assert!(!marker.exists());
    }

    #[test]
    fn at_start_only_a_marked_monitor_is_removed() {
        let (fake, d, marker) = marked("recover");
        *fake.on.lock().unwrap() = true;
        d.recover();
        d.remove_now();
        assert!(fake.calls().is_empty(), "on, no marker: left alone");

        File::create(&marker).unwrap();
        d.recover();
        assert_eq!(fake.calls(), ["remove"]);
        assert!(!marker.exists());

        // The owner switched it off after the crash: only the marker goes.
        File::create(&marker).unwrap();
        d.recover();
        assert_eq!(fake.calls().len(), 1);
        assert!(!marker.exists());
    }

    #[test]
    fn a_removal_that_fails_is_tried_again_until_it_works_or_a_session_comes() {
        let (fake, d, marker) = marked("retry");
        drop(d.acquire(mode(120)).unwrap());
        *fake.stuck.lock().unwrap() = 2;
        std::thread::sleep(GRACE * 5);
        assert_eq!(fake.calls(), ["2960x1848@120", "remove"]);
        assert!(!marker.exists());

        // The lid is still closed when the tablet comes back: the timer lets go.
        drop(d.acquire(mode(120)).unwrap());
        *fake.stuck.lock().unwrap() = 1;
        std::thread::sleep(GRACE * 3 / 2);
        assert!(marker.exists(), "still on, still ours");
        let _held = d.acquire(mode(120)).unwrap();
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls().last().unwrap(), "2960x1848@120");
    }

    /// Fails with the monitor left on, as when Windows also refuses the restore.
    fn fail_half_way(fake: &Fake, d: &Display) {
        *fake.fail.lock().unwrap() = true;
        *fake.half.lock().unwrap() = true;
        assert!(d.acquire(mode(120)).is_err());
        *fake.fail.lock().unwrap() = false;
    }

    #[test]
    fn a_create_that_fails_with_the_monitor_on_is_cleaned_up() {
        let (fake, d, marker) = marked("half");
        fail_half_way(&fake, &d);
        assert!(marker.exists());
        std::thread::sleep(GRACE * 2);
        assert!(!*fake.on.lock().unwrap(), "by the timer");
        assert!(!marker.exists());

        fail_half_way(&fake, &d);
        d.remove_now();
        assert!(!*fake.on.lock().unwrap(), "by a clean stop");
        assert!(!marker.exists());

        // Unknown after the failure: it may be on, so it stays ours until it is known to be off.
        *fake.blind_after_create.lock().unwrap() = true;
        fail_half_way(&fake, &d);
        assert!(marker.exists());
        std::thread::sleep(GRACE * 2);
        assert!(!*fake.on.lock().unwrap());
        assert!(!marker.exists());
    }

    #[test]
    fn a_session_after_a_failed_removal_does_not_take_the_monitor_for_the_owners() {
        // After a create that failed half way, and after a crash whose clean-up failed.
        for crash in [false, true] {
            let (fake, d, marker) = marked(&format!("following-{crash}"));
            if crash {
                *fake.on.lock().unwrap() = true;
                *fake.stuck.lock().unwrap() = 1;
                File::create(&marker).unwrap();
                d.recover();
            } else {
                fail_half_way(&fake, &d);
            }
            let lease = d.acquire(mode(120)).unwrap();
            assert!(marker.exists());
            drop(lease);
            std::thread::sleep(GRACE * 2);
            assert!(!*fake.on.lock().unwrap(), "off again, crash: {crash}");
            assert!(!marker.exists());
        }
    }

    #[test]
    fn a_monitor_the_owner_turned_on_is_put_back_on() {
        let (fake, d) = display();
        *fake.on.lock().unwrap() = true;
        drop(d.acquire(mode(120)).unwrap());
        drop(d.acquire(mode(60)).unwrap());
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls().last().unwrap(), "remove");
        assert!(*fake.on.lock().unwrap());
    }

    #[test]
    fn recovery_with_an_unreadable_state_keeps_the_marker_and_tries_again() {
        let (fake, d, marker) = marked("blind");
        *fake.on.lock().unwrap() = true;
        *fake.blind.lock().unwrap() = 1;
        *fake.stuck.lock().unwrap() = 1;
        File::create(&marker).unwrap();
        d.recover();
        assert!(marker.exists());
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls(), ["remove"]);
        assert!(!marker.exists());
    }

    #[test]
    fn a_failed_recovery_is_tried_again() {
        let (fake, d, marker) = marked("recover-retry");
        *fake.on.lock().unwrap() = true;
        *fake.stuck.lock().unwrap() = 1;
        File::create(&marker).unwrap();
        d.recover();
        assert!(fake.calls().is_empty());
        std::thread::sleep(GRACE * 2);
        assert_eq!(fake.calls(), ["remove"]);
        assert!(!marker.exists());
    }

    #[test]
    fn a_monitor_that_was_never_created_is_never_removed() {
        let (fake, d) = display();
        *fake.on.lock().unwrap() = true;
        *fake.fail.lock().unwrap() = true;
        assert!(d.acquire(mode(120)).is_err());
        std::thread::sleep(GRACE * 2);
        d.remove_now();
        assert!(fake.calls().is_empty(), "the owner's monitor stays on");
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
