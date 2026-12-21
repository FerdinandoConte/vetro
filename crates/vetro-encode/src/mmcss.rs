//! MMCSS registration for the host's hot-path threads (ARCHITECTURE section 10).
//!
//! [`Mmcss`] puts the calling thread in a Multimedia Class Scheduler task
//! (`AvSetMmThreadCharacteristicsW`) and takes it out again when dropped
//! (`AvRevertMmThreadCharacteristics`), on the same thread: the guard is not `Send`. No
//! administrator rights are needed. Callers treat a failure as non-fatal (the thread runs on at
//! its normal priority).

use crate::Error;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::core::HSTRING;

/// The MMCSS task of every host hot-path thread (capture/encode, input), a key under
/// `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks`.
///
/// "Capture" because it is a "Background Only" task, whose threads Windows does not change with
/// window focus: the engine never owns the foreground window ("Games", "Playback" and
/// "Pro Audio" are foreground tasks). Its Medium category runs above every normal-priority thread
/// but below the High tasks ("Pro Audio", "DisplayPostProcessing"), so Vetro never preempts the
/// PC's audio or DWM. One task for all hot threads keeps them equal, so neither starves the other.
pub const TASK: &str = "Capture";

/// The calling thread's MMCSS registration; dropping it reverts the thread.
pub struct Mmcss {
    handle: HANDLE,
    /// Revert on the registering thread only.
    _thread: PhantomData<*const ()>,
}

impl Mmcss {
    /// Registers the calling thread for `task`.
    pub fn register(task: &str) -> Result<Self, Error> {
        let mut index = 0u32;
        // SAFETY: a valid NUL-terminated name and a live `u32` for the task index (0 = new).
        unsafe { AvSetMmThreadCharacteristicsW(&HSTRING::from(task), &mut index) }
            .map(|handle| Self {
                handle,
                _thread: PhantomData,
            })
            .map_err(|e| Error(format!("MMCSS task {task:?}: {e}")))
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        // SAFETY: the handle `register` returned on this thread (the guard is not `Send`),
        // reverted once, here.
        let r = unsafe { AvRevertMmThreadCharacteristics(self.handle) };
        // Logged, never asserted: a panic here while unwinding would abort the process.
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if let Err(e) = r
            && !LOGGED.swap(true, Ordering::Relaxed)
        {
            eprintln!("vetro-encode: MMCSS revert failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};

    fn priority() -> i32 {
        // SAFETY: the pseudo-handle of the calling thread.
        unsafe { GetThreadPriority(GetCurrentThread()) }
    }

    /// On the real OS, as the (non-admin) test user: the thread is boosted while registered and
    /// back at its own priority once the guard is dropped. Skipped where MMCSS is unavailable
    /// (its service stopped or absent, as on some CI images).
    #[test]
    fn registers_and_reverts_a_thread() {
        std::thread::spawn(|| {
            let before = priority();
            let g = match Mmcss::register(TASK) {
                Ok(g) => g,
                Err(e) => return eprintln!("skipped: {e}"),
            };
            let during = priority();
            drop(g);
            assert!(during > before, "boosted: {before} -> {during}");
            assert_eq!(priority(), before);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn an_unknown_task_is_an_error() {
        let e = Mmcss::register("no such vetro task")
            .err()
            .expect("refused");
        assert!(e.0.contains("no such vetro task"), "{e}");
    }
}
