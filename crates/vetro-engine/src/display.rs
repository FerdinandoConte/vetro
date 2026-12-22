//! The virtual monitor's lifetime (ARCHITECTURE section 5.1): created for a session, kept for a
//! grace period after it, so a short Wi-Fi drop does not reshuffle the owner's windows.

use crate::log;
use crate::marker::Marker;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use vetro_display::{Error, Mode, Monitor, Preset, Snapshot, VirtualDisplay};

/// How long a missing driver gets to come back before the session ends with code 5 (#88): the
/// driver host restarting after a crash (ADR-0021) hides the device for a moment.
/// shortcut: one second, not measured; lengthen it if a driver-host restart is seen to take longer.
const DRIVER_RECHECK: Duration = Duration::from_secs(1);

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
    /// The desktop as Vetro found it, while it has not been put back yet. Without it the monitor
    /// is not ours to touch.
    before: Option<Snapshot>,
    /// Where the owner's monitors were after Vetro's last change; elsewhere now means that the
    /// owner moved them (ADR-0024). `None`: not known.
    placed: Option<Vec<(u32, i32, i32)>>,
    /// The same for the next engine, if this one is killed ([`Marker`]).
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
            before: None,
            placed: None,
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
        let mut created = state.create(mode);
        if matches!(created, Err(Error::DriverMissing)) {
            // Under the lock, so no other session or timer changes the monitor meanwhile.
            log(format_args!(
                "virtual display driver not found; looking again"
            ));
            std::thread::sleep(DRIVER_RECHECK);
            created = state.create(mode);
        }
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

    /// At engine start: undoes what an engine that was killed left, and nothing else. Blocks.
    pub fn recover(&self) {
        let mut state = self.lock();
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
        self.adopt()?;
        self.keep_moves()?;
        let first = self.before.is_none();
        let before = match &self.before {
            Some(b) => b.clone(),
            None => self.vdd.state()?,
        };
        self.mark(&before, None)?;
        self.before = Some(before.clone());
        let created = self.vdd.create(mode);
        let same = |now: Snapshot| now.layout == before.layout;
        if created.is_err() && first && self.vdd.state().is_ok_and(same) {
            self.release();
        } else {
            self.record();
        }
        created
    }

    /// Puts the monitor back to how it was. `false`: that failed, try again later.
    fn remove(&mut self) -> bool {
        let from_marker = self.before.is_none();
        let ready = self.adopt().and_then(|()| self.keep_moves());
        let removed = ready.and_then(|()| match &self.before {
            Some(b) => self.vdd.remove(b),
            None => Ok(()),
        });
        let Err(e) = removed else {
            self.failure = None;
            self.release();
            return true;
        };
        if self.failure.as_ref() != Some(&e) {
            log(format_args!("virtual monitor not put back yet: {e}"));
        }
        // With the virtual monitor as the only screen nothing was changed: the marker keeps the
        // layout to compare with once there is another screen.
        if e != Error::OnlyDisplay {
            self.record();
        }
        self.failure = Some(e);
        if from_marker {
            // The next try compares again: the owner may change the layout until then.
            self.before = None;
        }
        false
    }

    /// Takes over the monitor an engine that was killed left on, if the marker says so and the
    /// layout is still the one that engine made. Any other layout is somebody's choice, and
    /// then the monitor counts as the owner's.
    fn adopt(&mut self) -> Result<(), Error> {
        let (None, Some(path)) = (&self.before, &self.marker) else {
            return Ok(());
        };
        let marker = match Marker::load(path) {
            Ok(None) => return Ok(()),
            Ok(Some(m)) => m,
            Err(e) if e.kind() == ErrorKind::InvalidData => {
                log(format_args!(
                    "{}: {e}; the screens stay as they are",
                    path.display()
                ));
                self.unmark();
                return Ok(());
            }
            Err(e) => return Err(Error::Os(format!("{}: {e}", path.display()))),
        };
        let now = self.vdd.state()?;
        // Vetro always leaves the monitor extended. Killed in the middle of a change it could not
        // note the layout: then that has to be enough. As the only screen (lid closed) it cannot be
        // compared yet: `remove` fails then, and the next try compares again.
        let noted = marker.left.as_ref().map(|l| *l == now.layout);
        let left_by_vetro = noted.unwrap_or(true);
        if now.only || (now.preset == Preset::Extend && left_by_vetro) {
            if self.failure.is_none() {
                log(format_args!(
                    "the last engine did not stop cleanly: its virtual monitor was {:?} before",
                    marker.before
                ));
            }
            let mut before = Snapshot::new(marker.before, "");
            // Without a layout to compare with, the owner may have moved a monitor since.
            if noted == Some(true) {
                before.places = marker.places;
            }
            self.before = Some(before);
            self.note(&now);
        } else {
            log(format_args!(
                "the screens changed since the last engine was killed: they stay as they are"
            ));
            self.unmark();
        }
        Ok(())
    }

    /// What the owner moved since Vetro's last change stays where it is (ADR-0024).
    fn keep_moves(&mut self) -> Result<(), Error> {
        let Some(before) = &mut self.before else {
            return Ok(());
        };
        let now = self.vdd.state()?;
        // REVERT #162 review: the owner's moves are not noticed.
        const REVERT: bool = true;
        if REVERT || now.only || self.placed.as_ref() == Some(&now.places) {
            return Ok(());
        }
        log(format_args!(
            "a monitor was moved during the session: it stays where it is"
        ));
        // Not the exact earlier layout either: it would move the monitor back.
        *before = Snapshot::new(before.preset, "");
        // With the virtual monitor as the primary one these places mean nothing without it.
        if now.places.iter().any(|&(_, x, y)| (x, y) == (0, 0)) {
            before.places = now.places;
        }
        Ok(())
    }

    /// The only screen (lid closed) says nothing about the owner's monitors.
    fn note(&mut self, now: &Snapshot) {
        if !now.only {
            self.placed = Some(now.places.clone());
        }
    }

    /// Notes the layout Vetro made.
    fn record(&mut self) {
        let Ok(now) = self.vdd.state() else {
            self.placed = None;
            return;
        };
        self.note(&now);
        if let Some(before) = &self.before
            && let Err(e) = self.mark(before, Some(now.layout))
        {
            log(format_args!("{e}"));
        }
    }

    fn release(&mut self) {
        self.before = None;
        self.placed = None;
        self.unmark();
    }

    /// On disk before the desktop changes, so it also survives a power cut.
    fn mark(&self, before: &Snapshot, left: Option<String>) -> Result<(), Error> {
        let Some(path) = &self.marker else {
            return Ok(());
        };
        let mut marker = Marker::new(before.preset, left);
        marker.places.clone_from(&before.places);
        marker
            .save(path)
            .map_err(|e| Error::Os(format!("{}: {e}", path.display())))
    }

    fn unmark(&self) {
        if let Some(m) = &self.marker
            && let Err(e) = std::fs::remove_file(m)
            && e.kind() != ErrorKind::NotFound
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

    /// Waits for what a timer does: a loaded machine makes the test slower, never wrong (#104).
    fn eventually(done: impl Fn() -> bool) {
        let limit = GRACE * 100;
        let deadline = Instant::now() + limit;
        while !done() {
            assert!(
                Instant::now() < deadline,
                "the timer did not act within {limit:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn mode(refresh_hz: u32) -> Mode {
        Mode {
            width: 2960,
            height: 1848,
            refresh_hz,
        }
    }

    const DUPLICATE: &str = "duplicate";
    /// The layout with the lid closed.
    const ONLY: &str = "only";

    /// A desktop: how the monitor is, and the layout text.
    #[derive(Clone)]
    struct Fake {
        now: Arc<Mutex<(Preset, String)>>,
        calls: Arc<Mutex<Vec<String>>>,
        fail: Arc<Mutex<bool>>,
        /// How many creates find no driver (it restarts), then it is back.
        missing: Arc<Mutex<u32>>,
        /// How many removals fail.
        stuck: Arc<Mutex<u32>>,
        /// A `create` that fails has turned the monitor on and leaves it on.
        half: Arc<Mutex<bool>>,
        /// How many reads of the state fail.
        blind: Arc<Mutex<u32>>,
        blind_after_create: Arc<Mutex<bool>>,
        /// Where the owner's monitors are, and where Windows puts them when it extends the
        /// desktop (empty: they stay).
        places: Arc<Mutex<Vec<(u32, i32, i32)>>>,
        extended: Arc<Mutex<Vec<(u32, i32, i32)>>>,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                now: Arc::new(Mutex::new((Preset::PanelOnly, "off".into()))),
                calls: Arc::default(),
                fail: Arc::default(),
                missing: Arc::default(),
                stuck: Arc::default(),
                half: Arc::default(),
                blind: Arc::default(),
                blind_after_create: Arc::default(),
                places: Arc::default(),
                extended: Arc::default(),
            }
        }
    }

    impl VirtualDisplay for Fake {
        fn state(&self) -> Result<Snapshot, Error> {
            let mut blind = self.blind.lock().unwrap();
            if *blind > 0 {
                *blind -= 1;
                return Err(Error::Os("unreadable".into()));
            }
            let (preset, layout) = self.now();
            let mut now = Snapshot::new(preset, layout);
            now.only = now.layout == ONLY;
            now.places = self.places.lock().unwrap().clone();
            Ok(now)
        }

        fn create(&mut self, mode: Mode) -> Result<Monitor, Error> {
            let mut missing = self.missing.lock().unwrap();
            if *missing > 0 {
                *missing -= 1;
                self.calls.lock().unwrap().push("missing".into());
                return Err(Error::DriverMissing);
            }
            drop(missing);
            if *self.fail.lock().unwrap() {
                if *self.half.lock().unwrap() {
                    self.set(Preset::Extend, "half way");
                }
                *self.blind.lock().unwrap() = (*self.blind_after_create.lock().unwrap()).into();
                return Err(Error::DriverMissing);
            }
            self.calls.lock().unwrap().push(mode.to_string());
            let extended = self.extended.lock().unwrap();
            if self.now().0 != Preset::Extend && !extended.is_empty() {
                self.places.lock().unwrap().clone_from(&extended);
            }
            self.set(Preset::Extend, &mode.to_string());
            Ok(Monitor {
                name: "fake".into(),
                adapter_luid: 7,
            })
        }

        fn remove(&mut self, before: &Snapshot) -> Result<(), Error> {
            let mut stuck = self.stuck.lock().unwrap();
            if *stuck > 0 {
                *stuck -= 1;
                return Err(Error::Os("stuck".into()));
            }
            if self.now().1 == ONLY && before.preset != Preset::Extend {
                return Err(Error::OnlyDisplay);
            }
            self.calls.lock().unwrap().push("remove".into());
            if !before.places.is_empty() {
                self.places.lock().unwrap().clone_from(&before.places);
            }
            match before.preset {
                // Seen by this process, so exactly; after a crash it stays as it is.
                Preset::Extend if before.layout.is_empty() => {}
                Preset::Extend => self.set(Preset::Extend, &before.layout),
                Preset::Duplicate => self.set(Preset::Duplicate, DUPLICATE),
                Preset::PanelOnly => self.set(Preset::PanelOnly, "off"),
            }
            Ok(())
        }
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn now(&self) -> (Preset, String) {
            self.now.lock().unwrap().clone()
        }

        fn set(&self, preset: Preset, layout: &str) {
            *self.now.lock().unwrap() = (preset, layout.into());
        }

        fn is_off(&self) -> bool {
            self.now().0 == Preset::PanelOnly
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
        eventually(|| fake.calls().len() == 2);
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
        eventually(|| fake.calls().len() == 3);
        assert_eq!(fake.calls().last().unwrap(), "remove");
    }

    #[test]
    fn a_driver_missing_for_a_moment_is_looked_for_again() {
        // The driver host restarting after a crash: not a PC to fix, so not code 5 (#88).
        let (fake, d) = display();
        *fake.missing.lock().unwrap() = 1;
        let t = Instant::now();
        let (_lease, _) = d.acquire(mode(120)).unwrap();
        assert!(t.elapsed() >= DRIVER_RECHECK, "{:?}", t.elapsed());
        assert_eq!(fake.calls(), ["missing", "2960x1848@120"]);
    }

    #[test]
    fn a_driver_still_missing_after_the_second_look_is_missing() {
        let (fake, d) = display();
        *fake.missing.lock().unwrap() = 2;
        assert_eq!(d.acquire(mode(120)).err(), Some(Error::DriverMissing));
        assert_eq!(
            fake.calls(),
            ["missing", "missing"],
            "looked for twice, not more"
        );
    }

    #[test]
    fn a_failed_create_still_removes_the_earlier_monitor() {
        let (fake, d) = display();
        drop(d.acquire(mode(120)).unwrap());
        *fake.fail.lock().unwrap() = true;
        assert_eq!(d.acquire(mode(60)).err(), Some(Error::DriverMissing));
        eventually(|| fake.calls().len() == 2);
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

    /// The engine is killed: nothing of it runs any more. The next one has the same desktop and
    /// marker file.
    fn kill(fake: &Fake, d: Display, marker: &std::path::Path) -> Display {
        d.lock().holder += 1; // its timers do nothing
        Display::new(Box::new(fake.clone()), GRACE, Some(marker.into()))
    }

    /// The owner changes the desktop between two of the timer's tries, never in the middle of
    /// one: a try reads the fake more than once, and a change in between would mix two desktops.
    fn change(fake: &Fake, d: &Display, preset: Preset, layout: &str) {
        let _between_tries = d.lock();
        fake.set(preset, layout);
    }

    #[test]
    fn the_marker_is_there_exactly_while_the_monitor_is_not_as_it_was() {
        let (fake, d, marker) = marked("marker");
        for (preset, layout) in [
            (Preset::PanelOnly, "off"),
            (Preset::Duplicate, DUPLICATE),
            (Preset::Extend, "the owner's"),
        ] {
            fake.set(preset, layout);
            *fake.fail.lock().unwrap() = true;
            assert!(d.acquire(mode(120)).is_err());
            assert!(!marker.exists(), "nothing was changed");
            *fake.fail.lock().unwrap() = false;
            let lease = d.acquire(mode(120)).unwrap();
            let m = Marker::load(&marker).unwrap().unwrap();
            assert_eq!(m, Marker::new(preset, Some("2960x1848@120".into())));
            d.remove_now();
            assert!(!marker.exists());
            assert_eq!(fake.now(), (preset, layout.into()));
            drop(lease);
        }
    }

    #[test]
    fn a_kill_never_changes_what_the_monitor_goes_back_to() {
        for (preset, layout) in [(Preset::PanelOnly, "off"), (Preset::Duplicate, DUPLICATE)] {
            let (fake, mut d, marker) = marked(&format!("kill-{preset:?}"));
            fake.set(preset, layout);
            // Twice: the second engine must not take the first one's layout for the owner's.
            for _ in 0..2 {
                let lease = d.acquire(mode(120)).unwrap();
                d = kill(&fake, d, &marker);
                drop(lease);
                d.recover();
                assert_eq!(fake.now(), (preset, layout.into()), "at the next start");
                assert!(!marker.exists());
            }
            drop(d.acquire(mode(60)).unwrap());
            eventually(|| !marker.exists());
            assert_eq!(fake.now(), (preset, layout.into()), "after a full session");

            // The same when the next start could not put it back and a session came first.
            let lease = d.acquire(mode(120)).unwrap();
            d = kill(&fake, d, &marker);
            drop(lease);
            // Every removal fails until the session comes, also the timer's retries.
            *fake.stuck.lock().unwrap() = u32::MAX;
            d.recover();
            assert!(marker.exists());
            *fake.stuck.lock().unwrap() = 0;
            drop(d.acquire(mode(60)).unwrap());
            eventually(|| !marker.exists());
            assert_eq!(fake.now(), (preset, layout.into()));
        }
    }

    #[test]
    fn after_a_kill_the_owners_monitors_go_back_to_where_they_were_before_vetro() {
        let found = vec![(1, 0, 0), (2, -1920, -900)];
        let (fake, d, marker) = marked("places");
        let moved = vec![(1, 0, 0), (2, 1920, 0)];
        fake.places.lock().unwrap().clone_from(&found);
        fake.extended.lock().unwrap().clone_from(&moved);
        let _first = d.acquire(mode(120)).unwrap();
        assert_eq!(*fake.places.lock().unwrap(), moved);
        // Killed twice, with a session in between.
        let d = kill(&fake, d, &marker);
        let _second = d.acquire(mode(60)).unwrap();
        kill(&fake, d, &marker).recover();
        assert!(fake.is_off());
        assert_eq!(*fake.places.lock().unwrap(), found);

        // Killed before it could note the layout: the owner may have moved them since.
        let (fake, d, marker) = marked("places-unnoted");
        fake.set(Preset::Extend, "on the way, or the owner's");
        fake.places.lock().unwrap().clone_from(&moved);
        let mut m = Marker::new(Preset::PanelOnly, None);
        m.places = found;
        m.save(&marker).unwrap();
        d.recover();
        assert!(fake.is_off());
        assert_eq!(*fake.places.lock().unwrap(), moved);
    }

    /// The owner moves a monitor during a session. Then a normal stop, or the tablet reconnects,
    /// so that the engine notes the layout with the move in it, and the engine is killed.
    fn owner_moves_a_monitor(killed: bool) {
        let found = vec![(1, 0, 0), (2, -1920, -900)];
        let chosen = vec![(1, 0, 0), (2, 0, -1080)];
        for (preset, layout) in [
            (Preset::PanelOnly, "off"),
            (Preset::Duplicate, DUPLICATE),
            (Preset::Extend, "the owner's"),
        ] {
            let (fake, d, marker) = marked(&format!("moved-{preset:?}-{killed}"));
            fake.set(preset, layout);
            fake.places.lock().unwrap().clone_from(&found);
            *fake.extended.lock().unwrap() = vec![(1, 0, 0), (2, 1920, 0)];
            let _first = d.acquire(mode(120)).unwrap();
            fake.set(Preset::Extend, "moved by hand");
            fake.places.lock().unwrap().clone_from(&chosen);
            if killed {
                let _second = d.acquire(mode(60)).unwrap();
                kill(&fake, d, &marker).recover();
            } else {
                d.remove_now();
            }
            assert_eq!(*fake.places.lock().unwrap(), chosen, "{preset:?}");
            assert_ne!(fake.now().1, "the owner's", "not the exact earlier layout");
            assert_eq!(fake.now().0, preset);
            assert!(!marker.exists());
        }
    }

    #[test]
    fn a_monitor_the_owner_moved_stays_there_at_a_normal_stop() {
        owner_moves_a_monitor(false);
    }

    #[test]
    fn a_monitor_the_owner_moved_stays_there_after_a_kill() {
        owner_moves_a_monitor(true);
    }

    #[test]
    fn places_around_a_primary_virtual_monitor_are_not_kept() {
        let (fake, d, marker) = marked("moved-primary");
        *fake.places.lock().unwrap() = vec![(1, 0, 0)];
        let _first = d.acquire(mode(120)).unwrap();
        *fake.places.lock().unwrap() = vec![(1, -1920, 0)];
        let _second = d.acquire(mode(60)).unwrap();
        assert!(Marker::load(&marker).unwrap().unwrap().places.is_empty());
        d.remove_now();
    }

    #[test]
    fn a_closed_lid_is_not_a_move() {
        let found = vec![(1, 0, 0), (2, -1920, -900)];
        let (fake, d, _marker) = marked("moved-lid");
        fake.places.lock().unwrap().clone_from(&found);
        *fake.extended.lock().unwrap() = vec![(1, 0, 0), (2, 1920, 0)];
        let _first = d.acquire(mode(120)).unwrap();
        let on = fake.places.lock().unwrap().split_off(0);
        fake.set(Preset::Extend, ONLY);
        d.remove_now();
        *fake.places.lock().unwrap() = on;
        fake.set(Preset::Extend, "2960x1848@120");
        d.remove_now();
        assert!(fake.is_off());
        assert_eq!(*fake.places.lock().unwrap(), found);
    }

    #[test]
    fn after_a_kill_a_monitor_that_was_extended_stays_on() {
        let (fake, d, marker) = marked("kill-extended");
        fake.set(Preset::Extend, "the owner's");
        let _lease = d.acquire(mode(120)).unwrap();
        kill(&fake, d, &marker).recover();
        assert_eq!(fake.now().0, Preset::Extend);
        assert!(!marker.exists());
    }

    #[test]
    fn a_layout_the_owner_chose_after_a_kill_is_never_changed() {
        let chosen = [
            (Preset::PanelOnly, "off"),
            (Preset::Duplicate, DUPLICATE),
            (Preset::Extend, "moved by hand"),
        ];
        for (preset, layout) in chosen {
            // Before the next start, and while that start keeps trying.
            for trying in [false, true] {
                let (fake, d, marker) = marked(&format!("chosen-{preset:?}-{trying}"));
                let _lease = d.acquire(mode(120)).unwrap();
                let d = kill(&fake, d, &marker);
                if trying {
                    // Every removal fails, also a retry that comes before the owner's change.
                    *fake.stuck.lock().unwrap() = u32::MAX;
                    d.recover();
                }
                change(&fake, &d, preset, layout);
                if trying {
                    eventually(|| !marker.exists());
                    *fake.stuck.lock().unwrap() = 0;
                } else {
                    d.recover();
                }
                assert_eq!(fake.calls(), ["2960x1848@120"]);
                assert!(!marker.exists());
                // From now on it is the owner's: a session puts it back.
                drop(d.acquire(mode(60)).unwrap());
                d.remove_now();
                assert_eq!(fake.now(), (preset, layout.into()));
            }
        }
    }

    #[test]
    fn with_the_lid_closed_the_marker_waits_for_another_screen() {
        // The lid opens on the layout Vetro made, or on another one.
        for (opened, end) in [
            ("2960x1848@120", Preset::PanelOnly),
            ("another", Preset::Extend),
        ] {
            let (fake, d, marker) = marked(&format!("lid-{end:?}"));
            let _lease = d.acquire(mode(120)).unwrap();
            let d = kill(&fake, d, &marker);
            let noted = Marker::load(&marker).unwrap().unwrap();
            fake.set(Preset::Extend, ONLY);
            d.recover();
            std::thread::sleep(GRACE * 2);
            assert_eq!(Marker::load(&marker).unwrap(), Some(noted), "untouched");
            change(&fake, &d, Preset::Extend, opened);
            eventually(|| !marker.exists());
            assert_eq!(fake.now().0, end);
        }
        // A session with the lid still closed works, and the monitor is still Vetro's.
        let (fake, d, marker) = marked("lid-session");
        let _lease = d.acquire(mode(120)).unwrap();
        let d = kill(&fake, d, &marker);
        fake.set(Preset::Extend, ONLY);
        drop(d.acquire(mode(60)).unwrap());
        d.remove_now();
        assert!(fake.is_off() && !marker.exists());
    }

    #[test]
    fn killed_in_the_middle_of_a_change() {
        let (fake, d, marker) = marked("middle");
        let save = |before| Marker::new(before, None).save(&marker).unwrap();
        // Nothing had changed yet.
        save(Preset::PanelOnly);
        d.recover();
        assert!(fake.calls().is_empty() && !marker.exists());
        // Extended, in a layout the engine could not note any more.
        fake.set(Preset::Extend, "on the way");
        save(Preset::Duplicate);
        d.recover();
        assert_eq!(fake.now().0, Preset::Duplicate);
        assert!(!marker.exists());
    }

    #[test]
    fn without_a_marker_that_can_be_read_the_desktop_is_left_alone() {
        let (fake, d, marker) = marked("bad");
        fake.set(Preset::Extend, "2960x1848@120");
        d.recover();
        for old in ["", r#"{"v":2}"#] {
            std::fs::write(&marker, old).unwrap();
            d.recover();
            assert!(!marker.exists());
        }
        d.remove_now();
        assert!(fake.calls().is_empty());
        assert_eq!(fake.now().0, Preset::Extend);
    }

    #[test]
    fn a_removal_that_fails_is_tried_again_until_it_works_or_a_session_comes() {
        let (fake, d, marker) = marked("retry");
        *fake.stuck.lock().unwrap() = 2;
        drop(d.acquire(mode(120)).unwrap());
        eventually(|| !marker.exists());
        assert_eq!(fake.calls(), ["2960x1848@120", "remove"]);

        // The lid is still closed when the tablet comes back: the timer lets go.
        *fake.stuck.lock().unwrap() = u32::MAX;
        drop(d.acquire(mode(120)).unwrap());
        eventually(|| *fake.stuck.lock().unwrap() < u32::MAX);
        assert!(marker.exists(), "still on, still ours");
        let _held = d.acquire(mode(120)).unwrap();
        *fake.stuck.lock().unwrap() = 0;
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
        // The timer's removals fail until the marker has been seen.
        *fake.stuck.lock().unwrap() = u32::MAX;
        fail_half_way(&fake, &d);
        assert!(marker.exists());
        *fake.stuck.lock().unwrap() = 0;
        eventually(|| !marker.exists());
        assert!(fake.is_off(), "by the timer");

        fail_half_way(&fake, &d);
        d.remove_now();
        assert!(fake.is_off(), "by a clean stop");
        assert!(!marker.exists());

        // Unknown after the failure: it may be on, so it stays ours until it is put back.
        *fake.blind_after_create.lock().unwrap() = true;
        *fake.stuck.lock().unwrap() = u32::MAX;
        fail_half_way(&fake, &d);
        assert!(marker.exists());
        *fake.stuck.lock().unwrap() = 0;
        eventually(|| !marker.exists());
        assert!(fake.is_off());

        // A session first.
        fail_half_way(&fake, &d);
        let lease = d.acquire(mode(120)).unwrap();
        assert!(marker.exists());
        drop(lease);
        eventually(|| !marker.exists());
        assert!(fake.is_off(), "not taken for the owner's");
    }

    #[test]
    fn a_recovery_that_fails_is_tried_again() {
        for blind in [false, true] {
            let (fake, d, marker) = marked(&format!("recover-retry-{blind}"));
            let _lease = d.acquire(mode(120)).unwrap();
            let d = kill(&fake, d, &marker);
            // Every try fails until the marker has been seen, also the timer's retries.
            let fault = if blind { &fake.blind } else { &fake.stuck };
            *fault.lock().unwrap() = u32::MAX;
            d.recover();
            assert!(marker.exists() && !fake.is_off());
            *fault.lock().unwrap() = 0;
            eventually(|| !marker.exists());
            assert!(fake.is_off());
        }
    }

    #[test]
    fn a_monitor_that_was_never_created_is_never_removed() {
        let (fake, d) = display();
        fake.set(Preset::Extend, "the owner's");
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
