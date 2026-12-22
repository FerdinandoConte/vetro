//! Keeps the processor from idling deeply while frames are being encoded (#131).
//!
//! On the reference PC about 10 % of QSV encodes take over 12 ms (median 7) while the CPU is
//! otherwise idle. One thread spinning under EcoQoS removes nearly all of them, for 5 to 6 W of
//! package power (docs/performance/attempts.md). [`Awake`] is that thread. It spins only while frames keep
//! coming and the PC is on AC power, and sleeps otherwise.

use crate::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, THREAD_POWER_THROTTLING_CURRENT_VERSION,
    THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
};

/// How long after a frame the thread keeps spinning: longer than the gap between the frames of a
/// 24 fps film, so a moving picture never lets the processor idle.
const HOLD: Duration = Duration::from_millis(50);

/// How often the power source is read.
const POWER_CHECK: Duration = Duration::from_secs(1);

struct Shared {
    epoch: Instant,
    /// Spin until this time (µs after `epoch`).
    until_us: AtomicU64,
    stop: AtomicBool,
}

impl Shared {
    fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }
}

/// The thread that keeps the processor awake; dropping it ends the thread.
pub struct Awake {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Awake {
    pub fn start() -> Result<Self, Error> {
        Self::start_with(on_ac)
    }

    fn start_with(on_ac: fn() -> bool) -> Result<Self, Error> {
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            until_us: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("vetro-awake".into())
            .spawn(move || run(&s, on_ac))
            .map_err(|e| Error(format!("keep-awake thread: {e}")))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Call it before every encode. Never blocks.
    pub fn frame(&self) {
        let until = self.shared.now_us() + HOLD.as_micros() as u64;
        self.shared.until_us.store(until, Ordering::Release);
        if let Some(t) = &self.thread {
            t.thread().unpark();
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

fn run(s: &Shared, on_ac: fn() -> bool) {
    // At normal quality of service the thread takes a performance core at full clock: 5 W more
    // for a worse result (measured, same page). Then better not to spin at all.
    if let Err(e) = efficient() {
        eprintln!("vetro-encode: keep-awake thread not used: {e}");
        return;
    }
    let (mut ac, mut checked) = (on_ac(), Instant::now());
    while !s.stop.load(Ordering::Acquire) {
        if checked.elapsed() >= POWER_CHECK {
            (ac, checked) = (on_ac(), Instant::now());
        }
        if ac && s.now_us() < s.until_us.load(Ordering::Acquire) {
            // About 10 µs between two looks at the clock.
            (0..256).for_each(|_| std::hint::spin_loop());
        } else {
            std::thread::park();
        }
    }
}

/// Asks Windows to run the calling thread for efficiency (EcoQoS): an efficiency core where there
/// is one, at a low clock.
fn efficient() -> windows::core::Result<()> {
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: a live struct of the size given, for the calling thread.
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of_val(&state) as u32,
        )
    }
}

/// Whether the PC runs on AC power. A desktop (status unknown) counts as AC; a failed query does
/// not.
fn on_ac() -> bool {
    let mut p = SYSTEM_POWER_STATUS::default();
    // SAFETY: a live out-parameter.
    unsafe { GetSystemPowerStatus(&mut p) }.is_ok() && p.ACLineStatus != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::GetThreadTimes;

    /// CPU time the helper used so far.
    fn used(a: &Awake) -> Duration {
        let mut t = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut t;
        let h = HANDLE(a.thread.as_ref().unwrap().as_raw_handle());
        // SAFETY: a live thread handle and four live out-parameters.
        unsafe { GetThreadTimes(h, created, exited, kernel, user) }.unwrap();
        let ticks = |f: &FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        Duration::from_nanos(100 * (ticks(kernel) + ticks(user)))
    }

    /// Sends frames at about 120 Hz for `ms`.
    fn frames(a: &Awake, ms: u64) {
        for _ in 0..ms / 8 {
            a.frame();
            std::thread::sleep(Duration::from_millis(8));
        }
    }

    #[test]
    fn spins_only_while_frames_come() {
        let a = Awake::start_with(|| true).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            used(&a) < Duration::from_millis(40),
            "idle before the first frame"
        );
        frames(&a, 800);
        let streaming = used(&a);
        assert!(streaming > Duration::from_millis(100), "{streaming:?}");
        std::thread::sleep(2 * HOLD);
        let after = used(&a);
        std::thread::sleep(Duration::from_millis(500));
        assert!(used(&a) - after < Duration::from_millis(40), "still screen");
    }

    #[test]
    fn never_spins_on_battery() {
        let a = Awake::start_with(|| false).unwrap();
        frames(&a, 800);
        assert!(used(&a) < Duration::from_millis(40), "{:?}", used(&a));
    }

    /// A dropped helper ends at once, spinning or asleep.
    #[test]
    fn drop_ends_the_thread() {
        for streaming in [false, true] {
            let a = Awake::start_with(|| true).unwrap();
            if streaming {
                a.frame();
            }
            let t = Instant::now();
            drop(a);
            assert!(t.elapsed() < Duration::from_secs(2));
        }
    }
}
