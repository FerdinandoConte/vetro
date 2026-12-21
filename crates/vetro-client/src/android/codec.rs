//! [`Decoder`] on NDK `AMediaCodec` in async mode, decoding straight to the `SurfaceView`'s
//! `ANativeWindow` (zero-copy, ARCHITECTURE section 6.2, ADR-0010).
//!
//! - Low-latency configuration: `low-latency = 1`, `priority = 0` (real time),
//!   `operating-rate = i16::MAX` (as fast as possible), and on Qualcomm codecs
//!   `vendor.qti-ext-dec-low-latency.enable = 1`.
//! - Input: the codec announces free input buffers on its own thread; their indices go through
//!   a bounded channel. [`Decoder::decode`] never waits for one: with none free, the access unit
//!   is dropped and the session requests a keyframe.
//! - Output: every decoded buffer is released for rendering at once (latency-first
//!   presentation), by a thread that does only that. The presentation time carries the frame id,
//!   so output and render events map back to frames.
//! - Callbacks make no codec call. The NDK runs them on the looper thread that also serves every
//!   synchronous call (`createAMediaCodec` gives `MediaCodec` and `CodecHandler` one `ALooper`),
//!   so `AMediaCodec_releaseOutputBuffer` in a callback waits for itself forever (#91).
//! - Render times come from `AMediaCodec_setOnFrameRenderedCallback` (API 33), looked up at run
//!   time because `minSdk` is 30; below API 33 `rendered_us` stays 0 (unknown). A buffer to show
//!   is released with an explicit render time (now): without one the platform reports the
//!   presentation time, here the frame id, as the render time (#93).

use crate::decoder::{Decoder, DecoderError, DecoderEvent, DecoderEvents, render_time_us};
use crate::release::{self, Output, ReleaseQueue};
use ndk_sys as sys;
use std::ffi::{CStr, c_char, c_void};
use std::ptr::{NonNull, null_mut};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::thread::JoinHandle;
use vetro_protocol::datagram::FrameInfo;
use vetro_protocol::messages::{Configure, Profile};

/// More than any codec has input or output buffers, so an announced index always fits. One that
/// does not fails the stream: without it the codec would starve in silence.
const BUFFER_SLOTS: usize = 256;

/// One reference to an `ANativeWindow`, released on drop.
pub(crate) struct Window(NonNull<sys::ANativeWindow>);

// SAFETY: ANativeWindow is reference counted and safe to use from any thread; this type only
// hands the pointer to AMediaCodec_configure and releases its one reference once.
unsafe impl Send for Window {}

impl Window {
    /// # Safety
    /// `env` is the current thread's valid `JNIEnv` and `surface` a live reference to an
    /// `android.view.Surface`.
    pub(crate) unsafe fn from_surface(
        env: *mut jni_sys::JNIEnv,
        surface: jni_sys::jobject,
    ) -> Option<Self> {
        // SAFETY: guaranteed by the caller; the returned window carries a reference we own.
        NonNull::new(unsafe { sys::ANativeWindow_fromSurface(env, surface) }).map(Self)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: releases the one reference ANativeWindow_fromSurface gave us.
        unsafe { sys::ANativeWindow_release(self.0.as_ptr()) }
    }
}

pub(crate) struct MediaCodecDecoder {
    // Field order: the codec is deleted before the window it renders to is released.
    codec: Option<Codec>,
    window: Window,
}

impl MediaCodecDecoder {
    pub(crate) fn new(window: Window) -> Self {
        Self {
            codec: None,
            window,
        }
    }
}

/// What the codec's callback thread and the release thread may touch.
struct Shared {
    inputs: mpsc::SyncSender<usize>,
    outputs: ReleaseQueue,
    events: DecoderEvents,
    render_events: bool,
    /// The codec's async error status, 0 while healthy. Sticky, because the error event can be
    /// dropped when the event queue is full: `decode` fails from then on.
    error: AtomicI32,
}

impl Shared {
    fn fail(&self, what: &'static str, code: i32) {
        self.error.store(code, Ordering::Release);
        // Wakes the session if it is idle; `decode` reports it otherwise.
        self.events
            .send(DecoderEvent::Error(DecoderError { what, code }));
    }
}

/// A started codec. Drop ends the release thread, then stops and deletes the codec, before
/// `shared`, which its callbacks read, is freed.
struct Codec {
    ptr: NonNull<sys::AMediaCodec>,
    inputs: mpsc::Receiver<usize>,
    shared: Arc<Shared>,
    releaser: Option<JoinHandle<()>>,
}

// SAFETY: AMediaCodec may be called from any thread, also from several at once: `Codec` is used
// by one thread at a time (`&mut self`) while the release thread releases buffers, and that
// thread is joined before the codec is deleted. Callbacks only read `Shared`, which is `Sync`.
unsafe impl Send for Codec {}

impl Drop for Codec {
    fn drop(&mut self) {
        // First, so that no other thread uses the codec below. Its calls are served by the
        // looper thread, which never waits for this one.
        if let Some(t) = self.releaser.take() {
            self.shared.outputs.close();
            let _ = t.join();
        }
        // SAFETY: `ptr` is a codec we own. AMediaCodec_delete stops its looper, so no callback
        // runs after it returns and `shared` (dropped after this body) is no longer read.
        unsafe {
            sys::AMediaCodec_stop(self.ptr.as_ptr());
            sys::AMediaCodec_delete(self.ptr.as_ptr());
        }
    }
}

/// The codec pointer, for the release thread.
struct ReleasePtr(NonNull<sys::AMediaCodec>);

// SAFETY: AMediaCodec may be called from any thread, and `Codec` joins the release thread before
// it deletes the codec.
unsafe impl Send for ReleasePtr {}

impl ReleasePtr {
    /// The codec's status, 0 when released.
    fn release(&self, out: Output) -> i32 {
        let c = self.0.as_ptr();
        // SAFETY: the codec is alive (see above) and `out.index` is an output buffer it handed
        // us, released once. A render time of now (not in the past) still shows it at once.
        unsafe {
            if out.render {
                sys::AMediaCodec_releaseOutputBufferAtTime(c, out.index, monotonic_ns())
            } else {
                sys::AMediaCodec_releaseOutputBuffer(c, out.index, false)
            }
        }
        .0
    }
}

fn mime(p: Profile) -> Option<&'static CStr> {
    match p {
        Profile::HevcMain => Some(c"video/hevc"),
        Profile::H264ConstrainedBaseline | Profile::H264Main | Profile::H264High => {
            Some(c"video/avc")
        }
        // Main10 and AV1 (experimental, ADR-0005) are not offered until verified on devices.
        Profile::HevcMain10 | Profile::Av1Main => None,
    }
}

fn status(s: sys::media_status_t, what: &'static str) -> Result<(), DecoderError> {
    if s.0 == 0 {
        Ok(())
    } else {
        Err(DecoderError { what, code: s.0 })
    }
}

/// Creates a decoder for `mime`; the caller owns it.
fn create(mime: &CStr) -> Option<NonNull<sys::AMediaCodec>> {
    // SAFETY: `mime` is NUL-terminated; the result is null or a codec the caller now owns.
    NonNull::new(unsafe { sys::AMediaCodec_createDecoderByType(mime.as_ptr()) })
}

fn probe_profiles() -> Vec<Profile> {
    let has = |mime: &CStr| {
        create(mime).is_some_and(|c| {
            // SAFETY: a probe codec we own and never use again.
            unsafe { sys::AMediaCodec_delete(c.as_ptr()) };
            true
        })
    };
    let mut out = Vec::new();
    if has(c"video/hevc") {
        out.push(Profile::HevcMain);
    }
    if has(c"video/avc") {
        out.extend([
            Profile::H264High,
            Profile::H264Main,
            Profile::H264ConstrainedBaseline,
        ]);
    }
    out
}

impl Decoder for MediaCodecDecoder {
    fn profiles(&self) -> Vec<Profile> {
        // Probing creates codecs (tens of ms each) on the session thread, where `stop` cannot
        // interrupt it: do it once per process.
        static PROFILES: OnceLock<Vec<Profile>> = OnceLock::new();
        PROFILES.get_or_init(probe_profiles).clone()
    }

    fn configure(&mut self, cfg: &Configure, events: DecoderEvents) -> Result<(), DecoderError> {
        // One hardware decoder at a time: the old one goes first.
        self.codec = None;
        let mime = mime(cfg.profile).ok_or(DecoderError {
            what: "profile not supported",
            code: 0,
        })?;
        let ptr = create(mime).ok_or(DecoderError {
            what: "no decoder for the profile",
            code: 0,
        })?;
        let set_rendered = frame_rendered_setter();
        let (tx, inputs) = mpsc::sync_channel(BUFFER_SLOTS);
        let (outputs, to_release) = ReleaseQueue::new(BUFFER_SLOTS);
        let mut codec = Codec {
            ptr,
            inputs,
            shared: Arc::new(Shared {
                inputs: tx,
                outputs,
                events,
                render_events: set_rendered.is_some(),
                error: AtomicI32::new(0),
            }),
            releaser: None,
        };
        let (to, shared) = (ReleasePtr(ptr), codec.shared.clone());
        let releaser = std::thread::Builder::new()
            .name("vetro-release".into())
            .spawn(move || {
                super::urgent_display();
                // A failure during teardown goes nowhere: the session then no longer reads this
                // codec's events, nor its status.
                let failed = |code| shared.fail("releaseOutputBuffer", code);
                release::run(to_release, |out| to.release(out), failed);
            })
            .map_err(|_| DecoderError {
                what: "release thread",
                code: 0,
            })?;
        codec.releaser = Some(releaser);
        let userdata = Arc::as_ptr(&codec.shared).cast_mut().cast::<c_void>();
        let c = ptr.as_ptr();

        let format = Format::new()?;
        format.set_str(c"mime", mime);
        // Mode fields are validated by the protocol (at most 16 384, refresh at most 1000 Hz).
        format.set_i32(c"width", cfg.width as i32);
        format.set_i32(c"height", cfg.height as i32);
        format.set_i32(c"low-latency", 1);
        format.set_i32(c"priority", 0);
        format.set_i32(c"operating-rate", i32::from(i16::MAX));
        if is_qualcomm(c) {
            format.set_i32(c"vendor.qti-ext-dec-low-latency.enable", 1);
        }

        let callbacks = sys::AMediaCodecOnAsyncNotifyCallback {
            onAsyncInputAvailable: Some(on_input),
            onAsyncOutputAvailable: Some(on_output),
            onAsyncFormatChanged: Some(on_format_changed),
            onAsyncError: Some(on_error),
        };
        // SAFETY: `c` is our codec, not started yet; `userdata` points to `Shared`, which lives
        // until the codec is deleted (see `Codec`).
        let s = unsafe { sys::AMediaCodec_setAsyncNotifyCallback(c, callbacks, userdata) };
        status(s, "setAsyncNotifyCallback")?;
        if let Some(set) = set_rendered {
            // SAFETY: as above; `set` is the NDK function with this exact signature.
            let s = unsafe { set(c, Some(on_rendered), userdata) };
            status(s, "setOnFrameRenderedCallback")?;
        }
        let window = self.window.0.as_ptr();
        // SAFETY: `c` and `format` are valid; the window outlives the codec (field order of
        // `MediaCodecDecoder`); no crypto.
        let s = unsafe { sys::AMediaCodec_configure(c, format.0.as_ptr(), window, null_mut(), 0) };
        status(s, "configure")?;
        // SAFETY: configured codec we own.
        status(unsafe { sys::AMediaCodec_start(c) }, "start")?;
        self.codec = Some(codec);
        Ok(())
    }

    fn decode(&mut self, info: &FrameInfo, data: &[u8]) -> Result<bool, DecoderError> {
        let codec = self.codec.as_mut().ok_or(DecoderError {
            what: "not configured",
            code: 0,
        })?;
        let code = codec.shared.error.load(Ordering::Acquire);
        if code != 0 {
            return Err(DecoderError {
                what: "codec error",
                code,
            });
        }
        let Ok(idx) = codec.inputs.try_recv() else {
            return Ok(false);
        };
        let c = codec.ptr.as_ptr();
        let mut cap = 0usize;
        // SAFETY: `idx` was announced free by the codec and is ours until queued; the buffer is
        // valid for `cap` bytes until then.
        let buf = unsafe { sys::AMediaCodec_getInputBuffer(c, idx, &mut cap) };
        let fits = !buf.is_null() && data.len() <= cap;
        if fits {
            // SAFETY: `buf` holds at least `data.len()` bytes and is codec memory, so the
            // ranges cannot overlap.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
        }
        // A unit that does not fit is dropped, but the buffer must go back (empty).
        let len = if fits { data.len() } else { 0 };
        let pts = u64::from(info.frame_id);
        // SAFETY: `idx` is ours, `len <= cap`. The frame id is the presentation time.
        let s = unsafe { sys::AMediaCodec_queueInputBuffer(c, idx, 0, len, pts, 0) };
        status(s, "queueInputBuffer")?;
        Ok(fits)
    }
}

fn is_qualcomm(c: *mut sys::AMediaCodec) -> bool {
    let mut name: *mut c_char = null_mut();
    // SAFETY: `c` is a valid codec; on success `name` is a NUL-terminated string we release.
    if unsafe { sys::AMediaCodec_getName(c, &mut name) }.0 != 0 || name.is_null() {
        return false;
    }
    // SAFETY: as above.
    let n = unsafe { CStr::from_ptr(name) }.to_bytes();
    let qcom = n.starts_with(b"c2.qti.") || n.starts_with(b"OMX.qcom.");
    // SAFETY: releases the string AMediaCodec_getName gave us.
    unsafe { sys::AMediaCodec_releaseName(c, name) };
    qcom
}

/// An `AMediaFormat`, deleted on drop.
struct Format(NonNull<sys::AMediaFormat>);

impl Format {
    fn new() -> Result<Self, DecoderError> {
        // SAFETY: no arguments; the result is null or a format we own.
        NonNull::new(unsafe { sys::AMediaFormat_new() })
            .map(Self)
            .ok_or(DecoderError {
                what: "AMediaFormat_new",
                code: 0,
            })
    }

    fn set_i32(&self, key: &CStr, v: i32) {
        // SAFETY: valid format, NUL-terminated key (copied by the NDK).
        unsafe { sys::AMediaFormat_setInt32(self.0.as_ptr(), key.as_ptr(), v) }
    }

    fn set_str(&self, key: &CStr, v: &CStr) {
        // SAFETY: valid format, NUL-terminated key and value (both copied by the NDK).
        unsafe { sys::AMediaFormat_setString(self.0.as_ptr(), key.as_ptr(), v.as_ptr()) }
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: a format we own; the codec copied what it needs in configure.
        unsafe { sys::AMediaFormat_delete(self.0.as_ptr()) };
    }
}

type SetFrameRendered = unsafe extern "C" fn(
    *mut sys::AMediaCodec,
    sys::AMediaCodecOnFrameRendered,
    *mut c_void,
) -> sys::media_status_t;

/// `AMediaCodec_setOnFrameRenderedCallback`, present from API 33. Linking it directly would
/// stop the library from loading on API 30–32.
fn frame_rendered_setter() -> Option<SetFrameRendered> {
    static SETTER: OnceLock<Option<SetFrameRendered>> = OnceLock::new();
    *SETTER.get_or_init(|| {
        // SAFETY: libmediandk is a system library this crate already links; the handle is
        // never closed, which keeps the symbol valid for the life of the process.
        let lib = unsafe { libc::dlopen(c"libmediandk.so".as_ptr(), libc::RTLD_NOW) };
        if lib.is_null() {
            return None;
        }
        // SAFETY: valid handle, NUL-terminated name.
        let sym = unsafe { libc::dlsym(lib, c"AMediaCodec_setOnFrameRenderedCallback".as_ptr()) };
        // SAFETY: NdkMediaCodec.h declares this symbol with exactly the `SetFrameRendered`
        // signature.
        (!sym.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, SetFrameRendered>(sym) })
    })
}

/// # Safety
/// `userdata` is the `Shared` registered in `configure`, alive while the codec exists.
unsafe fn shared<'a>(userdata: *mut c_void) -> &'a Shared {
    // SAFETY: guaranteed by the caller.
    unsafe { &*userdata.cast::<Shared>() }
}

unsafe extern "C" fn on_input(_: *mut sys::AMediaCodec, userdata: *mut c_void, index: i32) {
    // SAFETY: called by the codec with the userdata registered in `configure`.
    let s = unsafe { shared(userdata) };
    if let Ok(i) = usize::try_from(index)
        && let Err(mpsc::TrySendError::Full(_)) = s.inputs.try_send(i)
    {
        s.fail("input queue full", -1);
    }
}

unsafe extern "C" fn on_output(
    _: *mut sys::AMediaCodec,
    userdata: *mut c_void,
    index: i32,
    info: *mut sys::AMediaCodecBufferInfo,
) {
    // SAFETY: called by the codec with the userdata registered in `configure` and a buffer
    // info valid for the duration of the call.
    let (s, info) = unsafe { (shared(userdata), &*info) };
    let Ok(idx) = usize::try_from(index) else {
        return;
    };
    let config = info.flags & sys::AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG != 0;
    let render = info.size > 0 && !config;
    // Taken before the hand-off, so its delay counts as presentation time.
    let at_us = s.events.now_us();
    if !s.outputs.push(Output { index: idx, render }) {
        s.fail("output queue full", -1);
        return;
    }
    // The render callback runs on this same thread, so `Decoded` always comes before `Rendered`.
    if render {
        s.events.send(DecoderEvent::Decoded {
            frame_id: info.presentationTimeUs as u32,
            at_us,
            render_pending: s.render_events,
        });
    }
}

unsafe extern "C" fn on_format_changed(
    _: *mut sys::AMediaCodec,
    _: *mut c_void,
    _: *mut sys::AMediaFormat,
) {
}

unsafe extern "C" fn on_error(
    _: *mut sys::AMediaCodec,
    userdata: *mut c_void,
    error: sys::media_status_t,
    _action_code: i32,
    _detail: *const c_char,
) {
    // SAFETY: called by the codec with the userdata registered in `configure`.
    let s = unsafe { shared(userdata) };
    // Any status, even 0, marks the codec failed.
    s.fail("codec error", if error.0 == 0 { -1 } else { error.0 });
}

unsafe extern "C" fn on_rendered(
    _: *mut sys::AMediaCodec,
    userdata: *mut c_void,
    media_time_us: i64,
    system_nano: i64,
) {
    // SAFETY: called by the codec with the userdata registered in `configure`.
    let s = unsafe { shared(userdata) };
    // `system_nano` is CLOCK_MONOTONIC: the time the frame was shown or, on platforms without
    // render tracking, the render time it was released with.
    s.events.send(DecoderEvent::Rendered {
        frame_id: media_time_us as u32,
        at_us: render_time_us(s.events.now_us(), monotonic_ns(), system_nano),
    });
}

// `time_t` and `c_long` are i32 on 32-bit ARM.
#[allow(clippy::useless_conversion)]
fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out-pointer; CLOCK_MONOTONIC always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    i64::from(ts.tv_sec)
        .saturating_mul(1_000_000_000)
        .saturating_add(i64::from(ts.tv_nsec))
}
