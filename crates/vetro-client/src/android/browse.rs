//! JNI for the mDNS browse (#43). The logic is in `crate::browse` (x86-tested); these functions
//! only convert, and keep panics on this side of the JNI boundary.
//!
//! ```kotlin
//! /** A browse handle, or 0 when the mDNS daemon could not start. Hold the MulticastLock. */
//! @JvmStatic external fun nativeBrowseStart(): Long
//!
//! /** Waits up to timeoutMs for the next event: null on timeout, else one line (BrowseEvent.parse).
//!  *  "E" once the browse is over: stopped, unknown handle, or the daemon ended. */
//! @JvmStatic external fun nativeBrowseNext(handle: Long, timeoutMs: Int): String?
//!
//! /** Stops the browse: from then on nativeBrowseNext returns "E", a blocked call included
//!  *  (it wakes up), even with an event already queued. Call once per
//!  *  handle; a second call, 0 or a stale handle do nothing. */
//! @JvmStatic external fun nativeBrowseStop(handle: Long)
//! ```
//!
//! Lines: `F\t<name>\t<fingerprint hex>\t<port>\t<ipv4>,...` and `L\t<name>` (see
//! `crate::browse::encode`). Unlike `nativeStart`, a handle is a key into a table, not a
//! pointer: a doubled or stale handle cannot reach freed memory.

use crate::browse;
use jni_sys::{JNIEnv, jclass, jint, jlong, jsize, jstring};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_vetro_app_VetroCore_nativeBrowseStart(
    _env: *mut JNIEnv,
    _class: jclass,
) -> jlong {
    catch_unwind(browse::browse_start).unwrap_or(0)
}

/// # Safety
/// Called by the JVM: `env` is valid for this thread.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeBrowseNext(
    env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
    timeout_ms: jint,
) -> jstring {
    // A panic ends the browse for the app instead of unwinding into the JVM.
    let line = catch_unwind(AssertUnwindSafe(|| browse::browse_next(handle, timeout_ms)))
        .unwrap_or_else(|_| Some(browse::END.into()));
    match line {
        // SAFETY: guaranteed by the JVM (see above).
        Some(s) => unsafe { new_string(env, &s) },
        None => null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_vetro_app_VetroCore_nativeBrowseStop(
    _env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) {
    let _ = catch_unwind(|| browse::browse_stop(handle));
}

/// A Java string from UTF-16, so names with any character arrive intact (`NewStringUTF` wants
/// modified UTF-8, and CheckJNI aborts on anything else). Null, with an exception pending, if
/// the JVM is out of memory.
///
/// # Safety
/// `env` is valid for this thread.
pub(super) unsafe fn new_string(env: *mut JNIEnv, s: &str) -> jstring {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    let Ok(len) = jsize::try_from(utf16.len()) else {
        return null_mut();
    };
    // SAFETY: `env` is valid; every JNI version has this table entry.
    let Some(new) = (unsafe { (**env).NewString }) else {
        return null_mut();
    };
    // SAFETY: valid env; `utf16` holds `len` UTF-16 units, which NewString copies.
    unsafe { new(env, utf16.as_ptr(), len) }
}
