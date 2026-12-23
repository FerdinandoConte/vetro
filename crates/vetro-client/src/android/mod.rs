//! The JNI surface the Kotlin app calls (M1-6 owns the Kotlin side): starting and stopping a
//! stream, its touch and pen (`nativeInput`, M1-10), and the HUD's latency lines (`nativeHud`).
//! The mDNS browse (`nativeBrowse*`) is in [`browse`].
//!
//! ```kotlin
//! package dev.vetro.app
//!
//! object VetroCore {
//!     init { System.loadLibrary("vetro_client") }
//!
//!     /** Starts a session on its own thread. Returns a handle, or 0 if an argument is invalid. */
//!     @JvmStatic external fun nativeStart(
//!         surface: android.view.Surface, // the SurfaceView's surface; decoded frames go here
//!         host: String,                  // IP literal from the QR or mDNS, e.g. "192.168.1.20"
//!         port: Int,
//!         hostFingerprint: ByteArray,    // 32 bytes, SHA-256 of the host certificate (QR `fp`)
//!         pairToken: ByteArray?,         // 16 bytes on the first connection (QR `t`), else null
//!         identityPath: String,          // app-private file for this device's key, e.g. filesDir
//!         width: Int, height: Int,       // native panel mode
//!         refreshMhz: Int,               // e.g. 120000 for 120 Hz
//!         densityDpi: Int,
//!         reachedBefore: Boolean,        // nativePaired was true for this host and address in an
//!                                        // earlier session: retry from the first attempt on
//!     ): Long
//!
//!     /** One of the STATE_* values below. */
//!     @JvmStatic external fun nativeState(handle: Long): Int
//!
//!     /** The host sent `Configure` at some point in this session, or took this device in and
//!      *  then closed with code 4 or 5: on a first connection the pairing is confirmed, so
//!      *  persist the host. Stays true after the session ends. */
//!     @JvmStatic external fun nativePaired(handle: Long): Boolean
//!
//!     /** Stops the session and frees the handle. Call exactly once per handle, before the
//!      *  surface is destroyed. Waits for the session thread to end, at most 500 ms. */
//!     @JvmStatic external fun nativeStop(handle: Long)
//!
//!     /** Queues `count` records of 11 longs from `events` (layout: `input::RECORD`), timed by
//!      *  `nowNanos` (`System.nanoTime()` read just before). UI thread only; never blocks. */
//!     @JvmStatic external fun nativeInput(handle: Long, nowNanos: Long, events: LongArray, count: Int)
//!
//!     /** The PC's pointer and the secure-desktop flag in one word (`overlay` module docs);
//!      *  cheap, poll it once per vsync. 0 for handle 0. */
//!     @JvmStatic external fun nativeOverlay(handle: Long): Long
//!
//!     /** The newest pointer shape: width, height, hotspot x, hotspot y, then width × height
//!      *  ARGB colours row by row; null before the first. Call it when the word's shape
//!      *  generation changes. */
//!     @JvmStatic external fun nativeCursorShape(handle: Long): IntArray?
//!
//!     /** Frame rate, lost frames and per-stage latency of the last 5 s, two lines (`hud`).
//!      *  Computed on the calling thread: call it only while the HUD shows. Null for handle 0. */
//!     @JvmStatic external fun nativeHud(handle: Long): String?
//! }
//! ```
//!
//! States: `0` connecting, `1` streaming (the host sent `Configure`), `2` ended (stopped, or the
//! host said `Bye`), `3` not paired (wrong, used or expired token; also when the host closes with
//! code 2 right after connecting), `4` failed (anything else, a panic included), `5` host error
//! (the host closed with code 4: its encoder kept failing, and the reconnects below failed too),
//! `6` reconnecting (after a host error the session reconnects by itself with a bounded back-off,
//! `session::Reconnect`; it reads as streaming again once the host sends `Configure`), `7`
//! stalled (for 2 s the session was stuck or the decoder put no frame out,
//! `telemetry::StatsSnapshot::stalled`; it reads as streaming again if frames come), `8` PC
//! setup (the host closed with code 5: its virtual display driver is missing or does not offer
//! this mode; never retried, the owner fixes the PC first), `9` network lost (the connection of an
//! established session ended without a word from the host; it reconnects by itself until that
//! works or `nativeStop`, and then reads as streaming again).
//!
//! `nativeStart` returns 0 for: a non-IP `host`, port 0 or out of range, a fingerprint that is
//! not 32 bytes, a token that is not null or 16 bytes, a path that is not valid UTF-8, a mode
//! outside the protocol limits (1..=16384 pixels, 1..=1000 Hz) or density 0, a null surface.
//!
//! `nativeInput` ignores a call whose `count` is negative, over 256 or past the array's end, and
//! drops each record with a field out of range (`input::event`).
//!
//! The session thread runs a current-thread tokio runtime at `THREAD_PRIORITY_URGENT_DISPLAY`
//! (ARCHITECTURE section 10): it is the thread that queues every access unit.

mod browse;
mod codec;

use crate::clock::Clock;
use crate::input::{self, RECORD};
use crate::session::{self, Config, Error};
use crate::telemetry::Stats;
use codec::{MediaCodecDecoder, Window};
use jni_sys::{
    JNI_FALSE, JNI_TRUE, JNIEnv, jboolean, jbyte, jbyteArray, jclass, jint, jintArray, jlong,
    jlongArray, jobject, jstring,
};
use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use tokio::sync::oneshot;
use vetro_protocol::messages::{
    Display, MAX_DIMENSION, MAX_INPUT_EVENTS, MAX_REFRESH_MHZ, PairToken,
};
use vetro_transport::{Client, Fingerprint, Identity};

const STATE_CONNECTING: i32 = 0;
const STATE_STREAMING: i32 = 1;
const STATE_ENDED: i32 = 2;
const STATE_NOT_PAIRED: i32 = 3;
const STATE_FAILED: i32 = 4;
const STATE_HOST_ERROR: i32 = 5;
const STATE_RECONNECTING: i32 = 6;
const STATE_STALLED: i32 = 7;
const STATE_HOST_SETUP: i32 = 8;
const STATE_NETWORK_LOST: i32 = 9;

/// How long the session thread waits for the close packet to leave.
const CLOSE_FLUSH: Duration = Duration::from_millis(100);

/// How long `nativeStop` holds the app's main thread (normally the close packet's wait plus the
/// codec's stop). Past it the codec or its driver hangs: the app must not hang with it.
const STOP_WAIT: Duration = Duration::from_millis(500);

/// Android `THREAD_PRIORITY_URGENT_DISPLAY`.
const URGENT_DISPLAY: libc::c_int = -8;

/// Raises the calling thread to `THREAD_PRIORITY_URGENT_DISPLAY`, best effort.
fn urgent_display() {
    // SAFETY: a plain syscall; `who = 0` is the calling thread on Linux.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, URGENT_DISPLAY) };
}

struct Handle {
    stop: oneshot::Sender<()>,
    /// Disconnects when the session thread has ended and its decoder is gone.
    ended: mpsc::Receiver<()>,
    clock: Clock,
    /// `STATE_CONNECTING` while running, then the final state.
    state: Arc<AtomicI32>,
    stats: Arc<Stats>,
    /// Only the UI thread locks it (`nativeInput`): never shared with the session thread.
    input: Mutex<Input>,
}

struct Input {
    tx: input::Sender,
    /// `nativeInput`'s copy of the records, kept so a call allocates nothing.
    buf: Vec<i64>,
}

/// # Safety
/// Called by the JVM: `env` is valid for this thread and every reference argument is a live
/// local reference (or null where Kotlin allows it).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeStart(
    env: *mut JNIEnv,
    _class: jclass,
    surface: jobject,
    host: jstring,
    port: jint,
    host_fingerprint: jbyteArray,
    pair_token: jbyteArray,
    identity_path: jstring,
    width: jint,
    height: jint,
    refresh_mhz: jint,
    density_dpi: jint,
    reached_before: jboolean,
) -> jlong {
    // Arguments come from the app; check every one before anything starts.
    let parsed = (|| {
        // SAFETY: guaranteed by the JVM (see above), for every helper call below.
        let ip: IpAddr = unsafe { string(env, host) }?.parse().ok()?;
        let port = u16::try_from(port).ok().filter(|&p| p != 0)?;
        // SAFETY: as above.
        let fp = Fingerprint(unsafe { bytes::<32>(env, host_fingerprint) }?);
        let token = if pair_token.is_null() {
            None
        } else {
            // SAFETY: as above.
            Some(PairToken(unsafe { bytes::<16>(env, pair_token) }?))
        };
        // SAFETY: as above.
        let path = PathBuf::from(unsafe { string(env, identity_path) }?);
        let display = Display {
            width: u32::try_from(width).ok()?,
            height: u32::try_from(height).ok()?,
            refresh_mhz: u32::try_from(refresh_mhz).ok()?,
            density_dpi: u16::try_from(density_dpi).ok()?,
        };
        // The protocol's limits, so `Capabilities` cannot fail to encode later.
        let size = 1..=MAX_DIMENSION;
        if !size.contains(&display.width)
            || !size.contains(&display.height)
            || !(1..=MAX_REFRESH_MHZ).contains(&display.refresh_mhz)
            || display.density_dpi == 0
            || surface.is_null()
        {
            return None;
        }
        // SAFETY: as above; `surface` is a non-null android.view.Surface.
        let window = unsafe { Window::from_surface(env, surface) }?;
        let (tx, rx) = input::channel();
        let cfg = Config {
            host: SocketAddr::new(ip, port),
            host_fingerprint: fp,
            pair_token: token,
            reached_before: reached_before != JNI_FALSE,
            display,
            clock: Clock::new(),
            input: Some(rx),
        };
        Some((cfg, path, window, tx))
    })();
    let Some((cfg, path, window, tx)) = parsed else {
        return 0;
    };

    let state = Arc::new(AtomicI32::new(STATE_CONNECTING));
    let stats = Arc::new(Stats::default());
    let (stop, stop_rx) = oneshot::channel();
    let (st, ss) = (state.clone(), stats.clone());
    let clock = cfg.clock;
    let (running, ended) = mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("vetro-session".into())
        .spawn(move || {
            let _running = running; // dropped last, after the decoder
            let decoder = MediaCodecDecoder::new(window);
            // A panic must still end in a final state, or the app polls "connecting" forever.
            let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                session_thread(cfg, &path, decoder, &ss, stop_rx)
            }));
            st.store(end.unwrap_or(STATE_FAILED), Ordering::Release);
        });
    match thread {
        Ok(_) => Box::into_raw(Box::new(Handle {
            stop,
            ended,
            clock,
            state,
            stats,
            input: Mutex::new(Input {
                tx,
                buf: vec![0; MAX_INPUT_EVENTS * RECORD],
            }),
        })) as jlong,
        Err(_) => 0,
    }
}

/// # Safety
/// `handle` is 0 or a value from `nativeStart` not yet passed to `nativeStop`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeState(
    _env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) -> jint {
    if handle == 0 {
        return STATE_FAILED;
    }
    // SAFETY: guaranteed by the caller: a live `Handle` from `nativeStart`.
    let h = unsafe { &*(handle as *const Handle) };
    match h.state.load(Ordering::Acquire) {
        STATE_CONNECTING => match h.stats.snapshot() {
            s if s.reconnecting && s.network_lost => STATE_NETWORK_LOST,
            s if s.reconnecting => STATE_RECONNECTING,
            s if s.stalled(h.clock.now_us()) => STATE_STALLED,
            s if s.streaming => STATE_STREAMING,
            _ => STATE_CONNECTING,
        },
        s => s,
    }
}

/// # Safety
/// `handle` is 0 or a value from `nativeStart` not yet passed to `nativeStop`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativePaired(
    _env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) -> jboolean {
    if handle == 0 {
        return JNI_FALSE;
    }
    // SAFETY: guaranteed by the caller: a live `Handle` from `nativeStart`.
    let h = unsafe { &*(handle as *const Handle) };
    if h.stats.snapshot().paired() {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

/// # Safety
/// `handle` is 0 or a value from `nativeStart`, passed here exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeStop(
    _env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: guaranteed by the caller: we take back the `Box` from `nativeStart`, once.
    let h = unsafe { Box::from_raw(handle as *mut Handle) };
    let _ = h.stop.send(());
    // The decoder (and with it the window reference) is dropped on that thread before this
    // returns, so the app may destroy the surface afterwards. If it takes too long the thread is
    // left to finish alone: it owns all it uses, and its window reference keeps the surface's
    // memory valid (the codec then only gets errors from it).
    let _ = h.ended.recv_timeout(STOP_WAIT);
}

/// # Safety
/// `handle` is 0 or a value from `nativeStart` not yet passed to `nativeStop`; `env` is valid
/// for this thread and `events` is null or a live `long[]` reference.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeInput(
    env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
    now_nanos: jlong,
    events: jlongArray,
    count: jint,
) {
    let Ok(n) = usize::try_from(count) else {
        return;
    };
    if handle == 0 || events.is_null() || n == 0 || n > MAX_INPUT_EVENTS {
        return;
    }
    // SAFETY: guaranteed by the caller: a live `Handle` from `nativeStart`.
    let h = unsafe { &*(handle as *const Handle) };
    let now_us = h.clock.now_us();
    let Ok(mut inp) = h.input.lock() else {
        return;
    };
    let Input { tx, buf } = &mut *inp;
    let len = n * RECORD;
    // SAFETY: `env` is valid; every JNI version has these table entries.
    let iface = unsafe { &**env };
    let (Some(alen), Some(region)) = (iface.GetArrayLength, iface.GetLongArrayRegion) else {
        return;
    };
    // SAFETY: valid env and a non-null array reference.
    if !usize::try_from(unsafe { alen(env, events) }).is_ok_and(|a| a >= len) {
        return;
    }
    // SAFETY: the array holds at least `len` longs (checked above) and `buf` has room for
    // `MAX_INPUT_EVENTS * RECORD`; `len` fits a jint since it is at most 256 * 11.
    unsafe { region(env, events, 0, len as jint, buf.as_mut_ptr()) };
    for r in buf[..len].as_chunks::<RECORD>().0 {
        if let Some(e) = input::event(r, now_us, now_nanos) {
            tx.send(e);
        }
    }
}

/// # Safety
/// `handle` is 0 or a value from `nativeStart` not yet passed to `nativeStop`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeOverlay(
    _env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) -> jlong {
    if handle == 0 {
        return 0;
    }
    // SAFETY: guaranteed by the caller: a live `Handle` from `nativeStart`.
    let h = unsafe { &*(handle as *const Handle) };
    // The same 64 bits; Kotlin reads them back from its signed Long.
    h.stats.overlay.word() as jlong
}

/// # Safety
/// Called by the JVM: `env` is valid for this thread; `handle` is 0 or a value from
/// `nativeStart` not yet passed to `nativeStop`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeCursorShape(
    env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) -> jintArray {
    if handle == 0 {
        return null_mut();
    }
    // SAFETY: guaranteed by the caller: a live `Handle` from `nativeStart`.
    let h = unsafe { &*(handle as *const Handle) };
    let Some(shape) = h.stats.overlay.shape() else {
        return null_mut();
    };
    let ints = crate::overlay::shape_ints(&shape);
    // At most 4 + 256 × 256 entries (`MAX_CURSOR_SIDE`).
    let len = ints.len() as jint;
    // SAFETY: `env` is valid; every JNI version has these table entries.
    let iface = unsafe { &**env };
    let (Some(new), Some(set)) = (iface.NewIntArray, iface.SetIntArrayRegion) else {
        return null_mut();
    };
    // SAFETY: valid env; null means an OutOfMemoryError is pending, which the caller sees.
    let array = unsafe { new(env, len) };
    if !array.is_null() {
        // SAFETY: the array has `len` entries and `ints` holds as many.
        unsafe { set(env, array, 0, len, ints.as_ptr()) };
    }
    array
}

/// # Safety
/// Called by the JVM: `env` is valid for this thread; `handle` is 0 or a value from
/// `nativeStart` not yet passed to `nativeStop`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_vetro_app_VetroCore_nativeHud(
    env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
) -> jstring {
    if handle == 0 {
        return null_mut();
    }
    // SAFETY: guaranteed by the caller: a live `Handle` from `nativeStart`.
    let h = unsafe { &*(handle as *const Handle) };
    let text = h.stats.hud.text(h.clock.now_us(), &h.stats.snapshot());
    // SAFETY: `env` is valid for this thread.
    unsafe { browse::new_string(env, &text) }
}

fn session_thread(
    cfg: Config,
    identity: &std::path::Path,
    mut decoder: MediaCodecDecoder,
    stats: &Stats,
    stop: oneshot::Receiver<()>,
) -> i32 {
    urgent_display();
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return STATE_FAILED;
    };
    let result = rt.block_on(async {
        let identity = Identity::load_or_generate(identity)?;
        let any = match cfg.host.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        };
        let client = Client::bind(SocketAddr::new(any, 0), &identity)?;
        let stop = async {
            let _ = stop.await;
        };
        let r = session::run_reconnecting(&client, &cfg, &mut decoder, stats, stop).await;
        // `run` closed the connection; let the close packet leave before the runtime is
        // dropped, or the host only notices after its idle timeout. Bounded, because
        // `nativeStop` holds the app's main thread meanwhile (at most `STOP_WAIT`; after that
        // this thread's own window reference keeps the window valid).
        let _ = tokio::time::timeout(CLOSE_FLUSH, client.wait_idle()).await;
        r
    });
    match result {
        Ok(_) => STATE_ENDED,
        Err(Error::NotPaired) => STATE_NOT_PAIRED,
        Err(Error::HostError) => STATE_HOST_ERROR,
        Err(Error::HostSetup) => STATE_HOST_SETUP,
        Err(_) => STATE_FAILED,
    }
}

/// A Java string as UTF-8. JNI gives modified UTF-8, which equals UTF-8 for every string
/// without NUL or characters outside the BMP; anything else is refused.
///
/// # Safety
/// `env` is valid for this thread and `s` is null or a live `java.lang.String` reference.
unsafe fn string(env: *mut JNIEnv, s: jstring) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: `env` is valid; every JNI version has these table entries.
    let iface = unsafe { &**env };
    let (get, release) = (iface.GetStringUTFChars?, iface.ReleaseStringUTFChars?);
    // SAFETY: valid env and string; null `isCopy` is allowed.
    let chars = unsafe { get(env, s, null_mut()) };
    if chars.is_null() {
        return None;
    }
    // SAFETY: JNI returns a NUL-terminated buffer, valid until released below.
    let out = unsafe { CStr::from_ptr(chars) }
        .to_str()
        .ok()
        .map(str::to_owned);
    // SAFETY: releases exactly the buffer `get` returned.
    unsafe { release(env, s, chars) };
    out
}

/// A Java `byte[]` of exactly `N` bytes.
///
/// # Safety
/// `env` is valid for this thread and `a` is null or a live `byte[]` reference.
unsafe fn bytes<const N: usize>(env: *mut JNIEnv, a: jbyteArray) -> Option<[u8; N]> {
    if a.is_null() {
        return None;
    }
    // SAFETY: `env` is valid; every JNI version has these table entries.
    let iface = unsafe { &**env };
    let (len, region) = (iface.GetArrayLength?, iface.GetByteArrayRegion?);
    // SAFETY: valid env and array.
    if usize::try_from(unsafe { len(env, a) }).ok()? != N {
        return None;
    }
    let mut out = [0u8; N];
    // SAFETY: the array holds exactly N bytes, so the region is in bounds and `out` has room.
    unsafe { region(env, a, 0, N as jint, out.as_mut_ptr().cast::<jbyte>()) };
    Some(out)
}
