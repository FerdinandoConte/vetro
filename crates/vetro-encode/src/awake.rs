//! Keeps the processor from idling deeply while frames are being encoded (#131).
//!
//! On the reference PC about 10 % of QSV encodes take over 12 ms (median 7) while the CPU is
//! otherwise idle. One thread spinning under EcoQoS removes nearly all of them, for about 4 W of
//! package power (measured in PR #150). [`Awake`] is that thread. It spins only while frames keep
//! coming and the PC is on AC power, and sleeps otherwise.
//!
//! It is off unless the engine starts with `VETRO_KEEP_AWAKE=1`, and only for processors with more
//! than one kind of core, like the one PC it was measured on.

use crate::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadInformation, SetThreadPriority,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_IDLE, ThreadPowerThrottling,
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
    thread: JoinHandle<()>,
}

impl Awake {
    /// `None` if it is not switched on, the processor has one kind of core only, or the thread
    /// does not start (logged): the encoder then only has a longer tail.
    pub fn start() -> Option<Self> {
        if std::env::var_os("VETRO_KEEP_AWAKE").is_none_or(|v| v != "1") {
            return None;
        }
        if !hybrid() {
            eprintln!("vetro-encode: VETRO_KEEP_AWAKE ignored: not a hybrid processor");
            return None;
        }
        eprintln!("vetro-encode: keep-awake thread on");
        Self::start_with(on_ac)
            .inspect_err(|e| eprintln!("vetro-encode: {e}"))
            .ok()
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
        Ok(Self { shared, thread })
    }

    /// Call it before every encode. Never blocks.
    pub fn frame(&self) {
        let until = self.shared.now_us() + HOLD.as_micros() as u64;
        self.shared.until_us.store(until, Ordering::Release);
        self.thread.thread().unpark();
    }
}

impl Drop for Awake {
    /// Does not wait for the thread: at idle priority it may not run for a long time on a busy
    /// PC, and it owns all it uses.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.thread.thread().unpark();
    }
}

fn run(s: &Shared, on_ac: fn() -> bool) {
    // At normal quality of service the thread takes a performance core at full clock: more power
    // for a worse result (same measurements). Then better not to spin at all.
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
/// is one, at a low clock. EcoQoS does not lower the scheduling priority, so that is set too: any
/// other thread that wants the core gets it. Idle, not lowest: lowest follows the process's class
/// and would equal an ordinary program's priority with `VETRO_ABOVE_NORMAL=1` (#180).
fn efficient() -> windows::core::Result<()> {
    // SAFETY: the pseudo-handle of the calling thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE) }?;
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

/// Whether the processor has more than one kind of core.
fn hybrid() -> bool {
    let mut bytes = 0;
    // SAFETY: no buffer, only the size asked for.
    let _ = unsafe { GetSystemCpuSetInformation(None, 0, &mut bytes, None, None) };
    let mut buf = vec![0u64; (bytes as usize).div_ceil(8)];
    let all = buf.as_mut_ptr().cast::<SYSTEM_CPU_SET_INFORMATION>();
    // SAFETY: a live buffer of at least `bytes` bytes, aligned for the struct.
    if !unsafe { GetSystemCpuSetInformation(Some(all), bytes, &mut bytes, None, None) }.as_bool() {
        return false;
    }
    let (mut at, mut classes) = (0, None);
    while at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a whole entry inside the filled part of the buffer; entries start at multiples
        // of 8 bytes, and Windows 10 and 11 have this one entry type.
        let (size, class) = unsafe {
            let e = &*all.byte_add(at);
            (e.Size as usize, e.Anonymous.CpuSet.EfficiencyClass)
        };
        if *classes.get_or_insert(class) != class {
            return true;
        }
        at += size.max(8);
    }
    false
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
        let h = HANDLE(a.thread.as_raw_handle());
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
        assert!(streaming > Duration::from_millis(50), "{streaming:?}");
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

    /// Unplugged in the middle of a stream it stops, and plugged in again it goes on.
    #[test]
    fn stops_when_the_pc_is_unplugged() {
        static AC: AtomicBool = AtomicBool::new(true);
        let a = Awake::start_with(|| AC.load(Ordering::Relaxed)).unwrap();
        frames(&a, 400);
        assert!(used(&a) > Duration::from_millis(25), "{:?}", used(&a));
        AC.store(false, Ordering::Relaxed);
        frames(&a, POWER_CHECK.as_millis() as u64 + 200);
        let before = used(&a);
        frames(&a, 500);
        assert!(used(&a) - before < Duration::from_millis(40), "on battery");
        AC.store(true, Ordering::Relaxed);
        frames(&a, POWER_CHECK.as_millis() as u64 + 700);
        assert!(
            used(&a) - before > Duration::from_millis(50),
            "plugged in again"
        );
    }

    /// The answer depends on the PC; this only walks the real list.
    #[test]
    fn the_core_query_runs() {
        eprintln!("hybrid: {}", hybrid());
    }

    /// The thread of a dropped helper ends, spinning or asleep, and the drop does not wait for it.
    #[test]
    fn drop_ends_the_thread() {
        for streaming in [false, true] {
            let a = Awake::start_with(|| true).unwrap();
            if streaming {
                a.frame();
            }
            let shared = Arc::downgrade(&a.shared);
            let t = Instant::now();
            drop(a);
            // The thread holds the last reference.
            while shared.strong_count() > 0 {
                assert!(t.elapsed() < Duration::from_secs(10), "still running");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}
