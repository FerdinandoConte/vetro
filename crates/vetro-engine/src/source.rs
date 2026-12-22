//! The seam between "something that makes encoded frames" and the session that sends them.
//!
//! The real pipeline implements [`VideoSource`] with capture and encode inside it: [`Desktop`]
//! (M1-9) encodes the virtual monitor whenever its picture changes, through any
//! [`vetro_encode::Capture`] and [`vetro_encode::Encoder`] (Windows: DDA and FFmpeg on one GPU,
//! zero-copy). [`Encoded`] drives the encoder with a painter instead (the GPU test pattern of
//! `--test-pattern gpu-bars`). The synthetic [`MovingBars`] implements it directly, with no
//! codec. The engine runs the source on its own thread (`pump`), so a source may block.

use crate::overlay::Overlay;
use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};
use vetro_encode::{Capture, Encoder, Pointer, Tick};
use vetro_protocol::messages::CaptureState;

/// The host clock: microseconds since engine start, monotonic (QPC on Windows). Every host
/// timestamp (frame headers, telemetry, clock-sync answers) comes from one `Clock`.
#[derive(Debug, Clone, Copy)]
pub struct Clock(Instant);

impl Clock {
    pub fn new() -> Self {
        Self(Instant::now())
    }

    pub fn now_us(&self) -> u64 {
        u64::try_from(self.0.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

/// What the source reports about one encoded frame (host clock, microseconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameMeta {
    pub keyframe: bool,
    pub capture_us: u64,
    pub encode_start_us: u64,
    pub encode_end_us: u64,
    /// Bitrate the frame was encoded at (rate control's target once the encoder took it).
    pub bitrate_kbps: u32,
}

/// Longest a [`VideoSource::next_frame`] call may block, so stopping a session or the engine
/// waits at most this long for the source thread.
pub const MAX_BLOCK: Duration = Duration::from_millis(20);

/// A producer of encoded frames (one access unit each), in order.
pub trait VideoSource: Send + 'static {
    /// Waits for the next frame and writes its encoded bytes into `out` (cleared first; the
    /// buffer is reused, so steady state allocates nothing). `force_keyframe` asks for a frame
    /// the decoder can start from. Returns `None` when no frame came within [`MAX_BLOCK`] (a
    /// still screen, a slow refresh), so the caller can check for shutdown; it must never block
    /// longer than that (DDA: `AcquireNextFrame` with a timeout of at most `MAX_BLOCK`).
    fn next_frame(
        &mut self,
        force_keyframe: bool,
        clock: &Clock,
        out: &mut Vec<u8>,
    ) -> Option<FrameMeta>;

    /// Rate control's new target for the next frames.
    fn set_bitrate(&mut self, kbps: u32);

    /// The source cannot make frames any more (checked after a `None`); the session ends with
    /// a host error, and reconnecting may succeed.
    fn fatal(&self) -> bool {
        false
    }

    /// Where the source reports the pointer and the capture state, if it captures a screen.
    fn overlay(&self) -> Option<Arc<Overlay>> {
        None
    }
}

/// Consecutive failed encodes after which a source gives up (a GPU reset or a removed device
/// does not heal). Each failure but the last rebuilds the encoder, about 200 ms each for QSV, so
/// the session ends with a host error within about half a second.
pub const MAX_ENCODE_FAILURES: u32 = 3;

/// Paces frames at the refresh rate; a missed tick is skipped, never made up with a burst.
struct Pacer {
    interval: Duration,
    next: Option<Instant>,
}

impl Pacer {
    fn new(refresh_mhz: u32) -> Self {
        Self {
            interval: Duration::from_nanos(1_000_000_000_000 / u64::from(refresh_mhz.max(1))),
            next: None,
        }
    }

    /// Sleeps until the next tick. `false` when it is more than [`MAX_BLOCK`] away: one slice
    /// was slept and the caller should return `None`.
    fn wait(&mut self) -> bool {
        let now = Instant::now();
        let due = *self.next.get_or_insert(now);
        if due > now + MAX_BLOCK {
            std::thread::sleep(MAX_BLOCK);
            return false;
        }
        if due > now {
            std::thread::sleep(due - now);
        }
        self.next = Some((due + self.interval).max(Instant::now()));
        true
    }
}

/// Synthetic source for `--no-vdd --test-pattern moving-bars`.
///
/// There is no codec: each "encoded" frame is opaque bytes of a realistic size (bitrate /
/// refresh for a P-frame, 4× that for a keyframe) filled with [`moving_bars`] for its sequence
/// number, so a test can check every byte. The size follows rate control's bitrate.
pub struct MovingBars {
    pacer: Pacer,
    refresh_mhz: u32,
    bitrate_kbps: u32,
    seq: u32,
    p_bytes: usize,
    key_bytes: usize,
}

/// Largest synthetic keyframe; leaves room for FEC parity under the 8 MiB frame limit.
const MAX_SYNTHETIC_FRAME: usize = vetro_protocol::MAX_FRAME_BYTES / 2;

impl MovingBars {
    pub fn new(refresh_mhz: u32, bitrate_kbps: u32) -> Self {
        let mut s = Self {
            pacer: Pacer::new(refresh_mhz),
            refresh_mhz: refresh_mhz.max(1),
            bitrate_kbps: 0,
            seq: 0,
            p_bytes: 0,
            key_bytes: 0,
        };
        s.set_bitrate(bitrate_kbps);
        s
    }
}

impl VideoSource for MovingBars {
    fn next_frame(
        &mut self,
        force_keyframe: bool,
        clock: &Clock,
        out: &mut Vec<u8>,
    ) -> Option<FrameMeta> {
        if !self.pacer.wait() {
            return None;
        }
        let capture_us = clock.now_us();
        let keyframe = force_keyframe || self.seq == 0;
        let len = if keyframe {
            self.key_bytes
        } else {
            self.p_bytes
        };
        out.clear();
        moving_bars(self.seq, len, out);
        self.seq = self.seq.wrapping_add(1);
        Some(FrameMeta {
            keyframe,
            capture_us,
            encode_start_us: capture_us,
            encode_end_us: clock.now_us(),
            bitrate_kbps: self.bitrate_kbps,
        })
    }

    fn set_bitrate(&mut self, kbps: u32) {
        // bytes per frame = kbit/s × 1000 / 8 / (mHz / 1000)
        let p = u64::from(kbps) * 125_000 / u64::from(self.refresh_mhz);
        self.p_bytes = usize::try_from(p)
            .unwrap_or(usize::MAX)
            .clamp(1, MAX_SYNTHETIC_FRAME);
        self.key_bytes = (self.p_bytes * 4).min(MAX_SYNTHETIC_FRAME);
        self.bitrate_kbps = kbps;
    }
}

/// Appends `len` bytes of frame `seq`: eight bars, 32 bytes wide, that move one bar per frame.
pub fn moving_bars(seq: u32, len: usize, out: &mut Vec<u8>) {
    // Truncation is the point: only the bar index modulo 8 matters.
    let shift = (seq % 8) as usize;
    out.extend((0..len).map(|i| ((((i % 256) / 32 + shift) % 8) * 32) as u8));
}

/// Length of each phase of `--test-pattern scripted` (`tools/hil` keeps a copy and a test
/// checks they agree).
pub const SCRIPT_PHASE_US: u64 = 10_000_000;

/// The schedule of `--test-pattern scripted`, `elapsed_us` after the session's first frame:
/// moving for [`SCRIPT_PHASE_US`], then still for as long, repeated.
pub fn script_moving(elapsed_us: u64) -> bool {
    (elapsed_us / SCRIPT_PHASE_US).is_multiple_of(2)
}

/// `--test-pattern scripted`: `inner` (gpu-bars) during the moving phases of [`script_moving`];
/// during the still phases no frame at all, as damage-driven capture gives for a still desktop
/// (ARCHITECTURE section 5.2), except a forced keyframe, which `inner` makes (one bar step on).
/// A moving phase stops [`SCRIPT_STOP_EARLY`] before its end, so no frame is captured after it.
pub struct Scripted {
    inner: Box<dyn VideoSource>,
    /// `capture_us` of the first frame: the schedule's zero, as `tools/hil` replays it.
    start_us: Option<u64>,
}

/// `inner` captures up to [`MAX_BLOCK`] after the call (its pacer's wait), plus the sleep's
/// overshoot: twice that is the margin.
pub const SCRIPT_STOP_EARLY: Duration = Duration::from_millis(2 * MAX_BLOCK.as_millis() as u64);

impl Scripted {
    pub fn new(inner: Box<dyn VideoSource>) -> Self {
        Self {
            inner,
            start_us: None,
        }
    }
}

impl VideoSource for Scripted {
    fn next_frame(
        &mut self,
        force_keyframe: bool,
        clock: &Clock,
        out: &mut Vec<u8>,
    ) -> Option<FrameMeta> {
        let elapsed = self
            .start_us
            .map_or(0, |s| clock.now_us().saturating_sub(s));
        let ahead = elapsed.saturating_add(SCRIPT_STOP_EARLY.as_micros() as u64);
        if force_keyframe || (script_moving(elapsed) && script_moving(ahead)) {
            let meta = self.inner.next_frame(force_keyframe, clock, out)?;
            self.start_us.get_or_insert(meta.capture_us);
            return Some(meta);
        }
        // Still: wait like a capture that saw no damage, waking at the next phase.
        let to_next = SCRIPT_PHASE_US - elapsed % SCRIPT_PHASE_US;
        std::thread::sleep(MAX_BLOCK.min(Duration::from_micros(to_next)));
        None
    }

    fn set_bitrate(&mut self, kbps: u32) {
        self.inner.set_bitrate(kbps);
    }

    fn fatal(&self) -> bool {
        self.inner.fatal()
    }
}

/// One encoder call per frame, with the bookkeeping every encoded source shares: a failed frame
/// rebuilds the encoder and makes the next one a keyframe, and [`MAX_ENCODE_FAILURES`] in a row
/// are fatal.
struct Coder<E: Encoder> {
    encoder: E,
    /// Consecutive failed encodes.
    failures: u32,
}

impl<E: Encoder> Coder<E> {
    /// Encodes what `fill` draws. Encode time in [`FrameMeta`] is the encoder call (fill, submit,
    /// bitstream out), the stage of ARCHITECTURE section 4.
    fn encode(
        &mut self,
        fill: &mut dyn FnMut(&E::Surface),
        force_keyframe: bool,
        capture_us: u64,
        clock: &Clock,
        out: &mut Vec<u8>,
    ) -> Option<FrameMeta> {
        // After a failure the next frame must restart the decoder.
        let force = force_keyframe || self.failures > 0;
        let res = match self.encoder.encode(fill, force, out) {
            // An empty access unit is no frame.
            Ok(_) if out.is_empty() => Err(vetro_encode::Error("empty access unit".into())),
            r => r,
        };
        match res {
            Ok(keyframe) => {
                if self.failures > 0 {
                    eprintln!(
                        "vetro-engine: encoding again after {} failed frames",
                        self.failures
                    );
                }
                self.failures = 0;
                Some(FrameMeta {
                    keyframe,
                    capture_us,
                    encode_start_us: capture_us,
                    encode_end_us: clock.now_us(),
                    bitrate_kbps: self.encoder.bitrate_kbps(),
                })
            }
            Err(e) => {
                // Cold: only on a failure, logged once until a frame succeeds again.
                if self.failures == 0 {
                    eprintln!("vetro-engine: encode failed: {e}");
                }
                self.failures = self.failures.saturating_add(1);
                // Its state is unknown after a failure: a fresh encoder, whose first frame is an IDR.
                if !self.fatal()
                    && let Err(e) = self.encoder.reset()
                {
                    // Never encode on the failed one again: QSV hangs in the next call (#130).
                    eprintln!("vetro-engine: encoder rebuild failed: {e}");
                    self.failures = MAX_ENCODE_FAILURES;
                }
                None
            }
        }
    }

    fn set_bitrate(&mut self, kbps: u32) {
        if let Err(e) = self.encoder.set_bitrate(kbps) {
            eprintln!("vetro-engine: bitrate {kbps} kbit/s not applied: {e}");
        }
    }

    fn fatal(&self) -> bool {
        self.failures >= MAX_ENCODE_FAILURES
    }
}

/// Fills an encoder surface with frame `seq` (on the GPU).
pub type Painter<S> = Box<dyn FnMut(&S, u32) + Send>;

/// A real encoder fed by a painter, paced at the refresh rate.
pub struct Encoded<E: Encoder> {
    coder: Coder<E>,
    paint: Painter<E::Surface>,
    pacer: Pacer,
    seq: u32,
}

impl<E: Encoder + 'static> Encoded<E> {
    pub fn new(encoder: E, paint: Painter<E::Surface>, refresh_mhz: u32) -> Self {
        Self {
            coder: Coder {
                encoder,
                failures: 0,
            },
            paint,
            pacer: Pacer::new(refresh_mhz),
            seq: 0,
        }
    }
}

impl<E: Encoder + 'static> VideoSource for Encoded<E> {
    fn next_frame(
        &mut self,
        force_keyframe: bool,
        clock: &Clock,
        out: &mut Vec<u8>,
    ) -> Option<FrameMeta> {
        if !self.pacer.wait() {
            return None;
        }
        let capture_us = clock.now_us();
        let (paint, seq) = (&mut self.paint, self.seq);
        let meta = self.coder.encode(
            &mut |s| paint(s, seq),
            force_keyframe,
            capture_us,
            clock,
            out,
        )?;
        self.seq = self.seq.wrapping_add(1);
        Some(meta)
    }

    fn set_bitrate(&mut self, kbps: u32) {
        self.coder.set_bitrate(kbps);
    }

    fn fatal(&self) -> bool {
        self.coder.fatal()
    }
}

/// How long after the last frame, or the last pointer move, the source repeats it once
/// (ARCHITECTURE section 5.2): if the last datagram of a burst was lost, nothing newer would
/// ever reveal it, and the client would keep a wrong picture or pointer on a still screen.
pub const TRAIL_US: u64 = 100_000;

/// The virtual monitor, encoded only when its picture changes (ARCHITECTURE section 5.2,
/// ADR-0004): a still desktop makes no frame, except one repeat of the last picture
/// [`TRAIL_US`] after it, and the pointer travels apart, through [`Overlay`]. A keyframe asked
/// for on a still screen re-encodes the last picture. There is no pacer: Windows composes the
/// monitor at its refresh rate, which is the client's.
///
/// Times: `capture_us` when the wait for a picture returned, `encode_start_us` once the picture is
/// in the encoder's surface (the capture stage of section 4), `encode_end_us` with the bitstream.
pub struct Desktop<C: Capture, E: Encoder<Surface = C::Surface>> {
    capture: C,
    coder: Coder<E>,
    pointer: Pointer,
    overlay: Arc<Overlay>,
    /// A picture was captured, so a keyframe can be made from it.
    have_picture: bool,
    state: CaptureState,
    /// Capture failed for good.
    broken: bool,
    /// When to repeat the last frame, if nothing else came by then.
    trail_at: Option<u64>,
    /// When to repeat the last pointer position, if it did not move by then.
    pointer_trail_at: Option<u64>,
}

impl<C: Capture, E: Encoder<Surface = C::Surface>> Desktop<C, E> {
    pub fn new(capture: C, encoder: E) -> Self {
        Self {
            capture,
            coder: Coder {
                encoder,
                failures: 0,
            },
            pointer: Pointer::default(),
            overlay: Arc::default(),
            have_picture: false,
            state: CaptureState::Live,
            broken: false,
            trail_at: None,
            pointer_trail_at: None,
        }
    }

    /// Hands the pointer and state changes of the last wait to the session.
    fn report(&mut self, tick: Tick, now_us: u64) {
        let p = &mut self.pointer;
        let moved = std::mem::take(&mut p.moved);
        let repeat = !moved && self.pointer_trail_at.is_some_and(|t| now_us >= t);
        if moved || repeat {
            self.pointer_trail_at = moved.then_some(now_us + TRAIL_US);
        }
        let position = (moved || repeat).then_some((p.x, p.y, p.visible));
        let shape = std::mem::take(&mut p.shape_changed).then_some(&p.shape);
        let state = match tick {
            Tick::Unavailable => CaptureState::SecureDesktop,
            Tick::Frame | Tick::Idle => CaptureState::Live,
        };
        let changed = (state != self.state).then_some(state);
        self.state = state;
        self.overlay.set(position, shape, changed);
    }
}

impl<C, E> VideoSource for Desktop<C, E>
where
    C: Capture + 'static,
    E: Encoder<Surface = C::Surface> + 'static,
{
    fn next_frame(
        &mut self,
        force_keyframe: bool,
        clock: &Clock,
        out: &mut Vec<u8>,
    ) -> Option<FrameMeta> {
        let tick = match self.capture.next(MAX_BLOCK, &mut self.pointer) {
            Ok(t) => t,
            Err(e) => {
                // Cold: once, then the session ends.
                if !self.broken {
                    eprintln!("vetro-engine: capture failed: {e}");
                }
                self.broken = true;
                return None;
            }
        };
        let capture_us = clock.now_us();
        self.report(tick, capture_us);
        self.have_picture |= tick == Tick::Frame;
        let trail = self.trail_at.is_some_and(|t| capture_us >= t);
        // A failed encode is retried at once, still screen or not: nothing else would (#130).
        let retry = self.coder.failures > 0;
        let repeat = tick != Tick::Frame && !force_keyframe && !retry;
        if (repeat && !trail) || !self.have_picture {
            return None;
        }
        let (capture, filled_us, failed) =
            (&mut self.capture, Cell::new(capture_us), Cell::new(false));
        let mut fill = |s: &C::Surface| {
            failed.set(capture.fill(s).is_err());
            filled_us.set(clock.now_us());
        };
        let meta = self
            .coder
            .encode(&mut fill, force_keyframe, capture_us, clock, out);
        if failed.get() {
            // The GPU refused the conversion (a reset): what was encoded is not the desktop.
            eprintln!("vetro-engine: capture conversion failed");
            self.broken = true;
            return None;
        }
        let meta = meta?;
        // Every frame but the repeat itself is repeated once, if it stays the last one.
        self.trail_at = (!repeat).then_some(capture_us + TRAIL_US);
        Some(FrameMeta {
            encode_start_us: filled_us.get(),
            ..meta
        })
    }

    fn set_bitrate(&mut self, kbps: u32) {
        self.coder.set_bitrate(kbps);
    }

    fn fatal(&self) -> bool {
        self.broken || self.coder.fatal()
    }

    fn overlay(&self) -> Option<Arc<Overlay>> {
        Some(self.overlay.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vetro_encode::Error;

    #[test]
    fn sizes_follow_bitrate_and_refresh() {
        let mut s = MovingBars::new(120_000, 50_000);
        assert_eq!(s.p_bytes, 52_083);
        assert_eq!(s.key_bytes, 4 * 52_083);
        assert_eq!(s.pacer.interval, Duration::from_nanos(8_333_333));
        s.set_bitrate(25_000);
        assert_eq!((s.p_bytes, s.bitrate_kbps), (26_041, 25_000));
        // Absurd inputs stay inside the frame limit and above zero.
        assert_eq!(MovingBars::new(1, u32::MAX).key_bytes, MAX_SYNTHETIC_FRAME);
        assert_eq!(MovingBars::new(u32::MAX, 1).p_bytes, 1);
        assert!(s.overlay().is_none(), "it captures no screen");
    }

    #[test]
    fn first_and_forced_frames_are_keyframes_and_bars_move() {
        let clock = Clock::new();
        let mut s = MovingBars::new(1_000_000, 8_000); // 1000 Hz keeps the test fast
        let mut buf = Vec::new();
        let mut last_capture = 0;
        for seq in 0..6u32 {
            let meta = s.next_frame(seq == 4, &clock, &mut buf).unwrap();
            assert_eq!(meta.keyframe, seq == 0 || seq == 4);
            assert_eq!(buf.len(), if meta.keyframe { 4000 } else { 1000 });
            let mut want = Vec::new();
            moving_bars(seq, buf.len(), &mut want);
            assert_eq!(buf, want);
            assert!(meta.capture_us >= last_capture);
            assert!(meta.encode_end_us >= meta.encode_start_us);
            assert_eq!(meta.bitrate_kbps, 8_000);
            last_capture = meta.capture_us;
        }
    }

    #[test]
    fn a_slow_refresh_never_blocks_past_max_block() {
        let clock = Clock::new();
        let mut s = MovingBars::new(1, 8_000); // one frame per 1000 s
        let mut buf = Vec::new();
        assert!(s.next_frame(false, &clock, &mut buf).is_some());
        let t = Instant::now();
        assert!(s.next_frame(false, &clock, &mut buf).is_none());
        assert!(
            t.elapsed() < MAX_BLOCK * 5,
            "returned after {:?}",
            t.elapsed()
        );
    }

    #[test]
    fn bars_shift_by_one_per_frame() {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        moving_bars(0, 256, &mut a);
        moving_bars(1, 256, &mut b);
        assert_eq!(a[0], 0);
        assert_eq!(a[32], 32);
        assert_eq!(b[0], a[32]);
        assert_eq!(&b[..224], &a[32..]);
    }

    #[test]
    fn script_alternates_moving_and_still_from_the_first_frame() {
        let p = SCRIPT_PHASE_US;
        for (t, moving) in [
            (0, true),
            (p - 1, true),
            (p, false),
            (2 * p - 1, false),
            (2 * p, true),
            (3 * p, false),
            (u64::MAX, (u64::MAX / p).is_multiple_of(2)),
        ] {
            assert_eq!(script_moving(t), moving, "{t} µs");
        }
    }

    /// Frames captured while calling for `ms` from `elapsed_us` into the schedule.
    fn scripted_captures(elapsed_us: u64, ms: u64) -> Vec<u64> {
        let clock = Clock(
            Instant::now()
                .checked_sub(Duration::from_secs(30))
                .expect("uptime above 30 s"),
        );
        let mut s = Scripted::new(Box::new(MovingBars::new(60_000, 8_000)));
        let start = clock.now_us() - elapsed_us;
        s.start_us = Some(start);
        let (mut buf, mut out) = (Vec::new(), Vec::new());
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(ms) {
            if let Some(m) = s.next_frame(false, &clock, &mut buf) {
                out.push(m.capture_us - start);
            }
        }
        out
    }

    #[test]
    fn scripted_frames_are_captured_inside_moving_phases() {
        // Across moving → still (10 s) and still → moving (20 s), at 60 Hz.
        for (from, before, after) in [(9_900_000, true, false), (19_900_000, false, true)] {
            let c = scripted_captures(from, 300);
            assert!(c.iter().all(|t| script_moving(*t)), "{c:?}");
            assert_eq!(
                c.iter().any(|t| t % SCRIPT_PHASE_US > 9_000_000),
                before,
                "{c:?}"
            );
            assert_eq!(
                c.iter().any(|t| t % SCRIPT_PHASE_US < 1_000_000),
                after,
                "{c:?}"
            );
        }
    }

    #[test]
    fn scripted_sends_nothing_while_still_except_forced_keyframes() {
        // A clock 30 s old, so the phase can be moved by setting `start_us`.
        let clock = Clock(
            Instant::now()
                .checked_sub(Duration::from_secs(30))
                .expect("uptime above 30 s"),
        );
        let mut s = Scripted::new(Box::new(MovingBars::new(1_000_000, 8_000)));
        let mut buf = Vec::new();
        let m = s.next_frame(false, &clock, &mut buf).unwrap();
        assert!(m.keyframe, "moving first: the opening frame comes at once");
        assert_eq!(
            s.start_us,
            Some(m.capture_us),
            "the schedule starts at the first capture"
        );
        assert!(s.next_frame(false, &clock, &mut buf).is_some());

        // 15 s in: still.
        s.start_us = Some(clock.now_us() - 15_000_000);
        let t = Instant::now();
        assert!(s.next_frame(false, &clock, &mut buf).is_none());
        assert!(t.elapsed() < MAX_BLOCK * 5, "blocked {:?}", t.elapsed());
        let m = s.next_frame(true, &clock, &mut buf).unwrap();
        assert!(m.keyframe, "a forced keyframe still comes");
        assert!(s.next_frame(false, &clock, &mut buf).is_none());

        // 25 s in: moving again; the bitrate reaches the inner source.
        s.start_us = Some(clock.now_us() - 25_000_000);
        s.set_bitrate(4_000);
        let m = s.next_frame(false, &clock, &mut buf).unwrap();
        assert!(!m.keyframe && m.bitrate_kbps == 4_000);
        assert!(!s.fatal());
        // A forced keyframe from a dead encoder: the script reports it.
        let dead = Encoded::new(Broken { empty: false }, Box::new(|_, _| {}), 1_000_000);
        let mut s = Scripted::new(Box::new(dead));
        assert!(s.next_frame(true, &clock, &mut buf).is_none());
        assert!(s.fatal());
    }

    /// Writes the painted sequence number as the "bitstream"; the next `fail` encodes fail.
    struct Fake {
        kbps: u32,
        fail: u32,
        forced: Vec<bool>,
        resets: u32,
    }

    impl Encoder for Fake {
        type Surface = std::cell::Cell<u32>;

        fn encode(
            &mut self,
            fill: &mut dyn FnMut(&Self::Surface),
            force_keyframe: bool,
            out: &mut Vec<u8>,
        ) -> Result<bool, Error> {
            if self.fail > 0 {
                self.fail -= 1;
                return Err(Error("Invalid FrameType:0".into()));
            }
            let surface = std::cell::Cell::new(u32::MAX);
            fill(&surface);
            out.clear();
            out.extend_from_slice(&surface.get().to_le_bytes());
            self.forced.push(force_keyframe);
            Ok(force_keyframe)
        }

        fn set_bitrate(&mut self, kbps: u32) -> Result<(), Error> {
            self.kbps = kbps;
            Ok(())
        }

        fn bitrate_kbps(&self) -> u32 {
            self.kbps
        }

        fn reset(&mut self) -> Result<(), Error> {
            self.resets += 1;
            Ok(())
        }
    }

    #[test]
    fn encoded_source_drives_the_encoder() {
        let clock = Clock::new();
        let fake = Fake {
            kbps: 9_000,
            fail: 0,
            forced: Vec::new(),
            resets: 0,
        };
        let paint: Painter<std::cell::Cell<u32>> = Box::new(|s, seq| s.set(seq));
        let mut src = Encoded::new(fake, paint, 1_000_000);
        let mut buf = Vec::new();
        let m = src.next_frame(true, &clock, &mut buf).unwrap();
        assert!(m.keyframe && m.bitrate_kbps == 9_000);
        assert_eq!(buf, 0u32.to_le_bytes());
        src.set_bitrate(4_000);
        let m = src.next_frame(false, &clock, &mut buf).unwrap();
        assert!(!m.keyframe && m.bitrate_kbps == 4_000);
        assert_eq!(buf, 1u32.to_le_bytes());
        assert!(m.encode_end_us >= m.encode_start_us && m.encode_start_us >= m.capture_us);
        // A failed frame yields nothing, and the next one restarts the decoder.
        src.coder.encoder.fail = 1;
        assert!(src.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(src.coder.encoder.resets, 1, "a failed encoder is rebuilt");
        let m = src.next_frame(false, &clock, &mut buf).unwrap();
        assert!(m.keyframe);
        assert_eq!(buf, 2u32.to_le_bytes());
        assert_eq!(src.coder.encoder.forced, [true, false, true]);
        assert!(!src.fatal());
    }

    /// Always fails, or yields an empty access unit.
    struct Broken {
        empty: bool,
    }

    impl Encoder for Broken {
        type Surface = ();

        fn encode(
            &mut self,
            _fill: &mut dyn FnMut(&()),
            _force_keyframe: bool,
            out: &mut Vec<u8>,
        ) -> Result<bool, Error> {
            out.clear();
            if self.empty {
                Ok(true)
            } else {
                Err(Error("device removed".into()))
            }
        }

        fn set_bitrate(&mut self, _kbps: u32) -> Result<(), Error> {
            Ok(())
        }

        fn bitrate_kbps(&self) -> u32 {
            1
        }

        fn reset(&mut self) -> Result<(), Error> {
            Err(Error("device removed".into()))
        }
    }

    #[test]
    fn a_dead_encoder_becomes_fatal_and_empty_frames_count_as_failures() {
        let clock = Clock::new();
        for empty in [false, true] {
            let paint: Painter<()> = Box::new(|_, _| {});
            let mut src = Encoded::new(Broken { empty }, paint, 1_000_000);
            let mut buf = Vec::new();
            assert!(!src.fatal());
            assert!(src.next_frame(false, &clock, &mut buf).is_none());
            // Its rebuild fails too: the failed encoder is never used again.
            assert!(src.fatal(), "fatal after one failure");
        }
    }

    /// How long [`Screen`] takes to convert a picture.
    const FILL: Duration = Duration::from_millis(2);

    /// A screen that plays a script of waits; its "picture" is the number of frames seen.
    struct Screen {
        script: std::collections::VecDeque<Result<Tick, Error>>,
        pictures: u32,
        fill_fails: bool,
        /// How many more waits move the pointer.
        moves: u32,
    }

    impl Capture for Screen {
        type Surface = std::cell::Cell<u32>;

        fn next(&mut self, _: Duration, p: &mut Pointer) -> Result<Tick, Error> {
            let tick = self.script.pop_front().unwrap_or(Ok(Tick::Idle))?;
            if tick == Tick::Frame {
                self.pictures += 1;
            }
            // Each wait moves the pointer one pixel (`moves` of them); the first brings a shape.
            if self.moves > 0 {
                self.moves -= 1;
                p.x += 1;
                p.moved = true;
            }
            if p.shape.width == 0 {
                p.shape.width = 1;
                p.shape.height = 1;
                p.shape.rgba = vec![1, 2, 3, 4];
                p.shape_changed = true;
            }
            Ok(tick)
        }

        fn fill(&mut self, s: &Self::Surface) -> Result<(), Error> {
            if self.fill_fails {
                return Err(Error("GPU reset".into()));
            }
            std::thread::sleep(FILL);
            s.set(self.pictures);
            Ok(())
        }
    }

    fn desktop(script: Vec<Result<Tick, Error>>) -> Desktop<Screen, Fake> {
        let screen = Screen {
            script: script.into(),
            pictures: 0,
            fill_fails: false,
            moves: u32::MAX,
        };
        let fake = Fake {
            kbps: 5_000,
            fail: 0,
            forced: Vec::new(),
            resets: 0,
        };
        Desktop::new(screen, fake)
    }

    #[tokio::test]
    async fn a_still_desktop_makes_no_frames_and_the_pointer_travels_apart() {
        use Tick::{Frame, Idle};
        let clock = Clock::new();
        let mut d = desktop(vec![Ok(Idle), Ok(Frame), Ok(Idle), Ok(Idle), Ok(Frame)]);
        let overlay = d.overlay().unwrap();
        let mut buf = Vec::new();
        // No picture yet: neither a still screen nor a keyframe request makes a frame.
        assert!(d.next_frame(true, &clock, &mut buf).is_none());
        let c = overlay.changes().await;
        assert_eq!(c.position, Some((1, 0, false)));
        assert_eq!(
            c.shape.unwrap().rgba,
            [1, 2, 3, 4],
            "the first shape is sent"
        );
        assert_eq!(c.state, None, "live from the start: nothing to say");

        let m = d.next_frame(false, &clock, &mut buf).unwrap();
        assert_eq!(buf, 1u32.to_le_bytes(), "the new picture is encoded");
        assert!(
            m.capture_us + FILL.as_micros() as u64 <= m.encode_start_us
                && m.encode_start_us <= m.encode_end_us,
            "the conversion counts as capture, not as encode: {m:?}"
        );
        // Still: nothing, though the pointer moved; a keyframe request re-encodes the picture.
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        let c = overlay.changes().await;
        assert_eq!((c.position, c.shape.is_none()), (Some((3, 0, false)), true));
        let m = d.next_frame(true, &clock, &mut buf).unwrap();
        assert!(m.keyframe);
        assert_eq!(buf, 1u32.to_le_bytes());
        d.set_bitrate(4_000);
        let m = d.next_frame(false, &clock, &mut buf).unwrap();
        assert!(!m.keyframe && m.bitrate_kbps == 4_000);
        assert_eq!(buf, 2u32.to_le_bytes());
        assert_eq!(d.coder.encoder.forced, [false, true, false]);
        assert!(!d.fatal());
    }

    #[tokio::test]
    async fn the_secure_desktop_is_reported_once_each_way() {
        use Tick::{Frame, Idle, Unavailable};
        let clock = Clock::new();
        let script = vec![
            Ok(Frame),
            Ok(Unavailable),
            Ok(Unavailable),
            Ok(Idle),
            Ok(Idle),
        ];
        let mut d = desktop(script);
        let overlay = d.overlay().unwrap();
        let mut buf = Vec::new();
        assert!(d.next_frame(false, &clock, &mut buf).is_some());
        let _ = overlay.changes().await;
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(
            overlay.changes().await.state,
            Some(CaptureState::SecureDesktop)
        );
        // Still behind the secure desktop: a keyframe comes from the last picture.
        assert!(d.next_frame(true, &clock, &mut buf).unwrap().keyframe);
        assert_eq!(overlay.changes().await.state, None);
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(overlay.changes().await.state, Some(CaptureState::Live));
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(overlay.changes().await.state, None);
    }

    /// Waits until the trailing repeats are due.
    fn after_trail() {
        std::thread::sleep(Duration::from_micros(TRAIL_US + 5_000));
    }

    #[test]
    fn the_last_picture_is_sent_once_more_after_a_pause_then_nothing() {
        use Tick::Frame;
        let clock = Clock::new();
        let mut buf = Vec::new();
        let mut d = desktop(vec![Ok(Frame), Ok(Frame)]);
        assert!(d.next_frame(false, &clock, &mut buf).is_some());
        assert!(d.next_frame(false, &clock, &mut buf).is_some());
        // Within the pause: nothing.
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        after_trail();
        let m = d.next_frame(false, &clock, &mut buf).unwrap();
        assert!(!m.keyframe, "an ordinary P-frame");
        assert_eq!(buf, 2u32.to_le_bytes(), "of the last picture");
        // A still desktop stays still after that one frame.
        after_trail();
        for _ in 0..3 {
            assert!(d.next_frame(false, &clock, &mut buf).is_none());
        }
        // A keyframe asked for on the still screen gets its own trailing frame.
        assert!(d.next_frame(true, &clock, &mut buf).unwrap().keyframe);
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        after_trail();
        assert!(!d.next_frame(false, &clock, &mut buf).unwrap().keyframe);
        after_trail();
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(d.coder.encoder.forced, [false, false, false, true, false]);
    }

    #[tokio::test]
    async fn the_last_pointer_position_is_sent_once_more_after_a_pause() {
        let clock = Clock::new();
        let mut buf = Vec::new();
        let mut d = desktop(vec![]);
        d.capture.moves = 2;
        let overlay = d.overlay().unwrap();
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(overlay.changes().await.position, Some((2, 0, false)));
        // It stopped: nothing new until the pause is over, then the same place once.
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        let none = tokio::time::timeout(Duration::from_millis(1), overlay.changes()).await;
        assert!(none.is_err(), "no change within the pause");
        after_trail();
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(overlay.changes().await.position, Some((2, 0, false)));
        after_trail();
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        let none = tokio::time::timeout(Duration::from_millis(1), overlay.changes()).await;
        assert!(none.is_err(), "only once");
    }

    /// #130: the first frame after a reconnect failed to encode on a still desktop, and nothing
    /// ever tried again: no frame, no fatal, a frozen tablet.
    #[test]
    fn a_failed_encode_is_retried_at_once_as_a_keyframe_even_on_a_still_desktop() {
        use Tick::Frame;
        let clock = Clock::new();
        let mut buf = Vec::new();
        let mut d = desktop(vec![Ok(Frame)]);
        d.coder.encoder.fail = 1;
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert_eq!(d.coder.encoder.resets, 1, "the encoder is rebuilt");
        // Still screen from here on: the retry needs no new picture.
        let m = d.next_frame(false, &clock, &mut buf).unwrap();
        assert!(m.keyframe, "the rebuilt encoder starts the decoder again");
        assert_eq!(buf, 1u32.to_le_bytes(), "of the newest picture");
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        // The retried frame is the last one, so it gets its trailing repeat.
        after_trail();
        assert!(!d.next_frame(false, &clock, &mut buf).unwrap().keyframe);
        assert!(!d.fatal());
    }

    #[test]
    fn an_encoder_that_keeps_failing_ends_the_session_within_a_bound() {
        let clock = Clock::new();
        let mut buf = Vec::new();
        let mut d = desktop(vec![Ok(Tick::Frame)]);
        d.coder.encoder.fail = u32::MAX;
        for i in 1..=MAX_ENCODE_FAILURES {
            assert!(!d.fatal(), "{i} failures");
            assert!(d.next_frame(false, &clock, &mut buf).is_none());
        }
        assert!(d.fatal(), "a still desktop does not hide a dead encoder");
        assert_eq!(
            d.coder.encoder.resets,
            MAX_ENCODE_FAILURES - 1,
            "rebuilt after each failure but the last"
        );
    }

    #[test]
    fn capture_failures_are_fatal() {
        let clock = Clock::new();
        let mut buf = Vec::new();
        let mut d = desktop(vec![Err(Error("monitor gone".into()))]);
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert!(d.fatal());
        let mut d = desktop(vec![Ok(Tick::Frame)]);
        d.capture.fill_fails = true;
        assert!(d.next_frame(false, &clock, &mut buf).is_none());
        assert!(
            d.fatal(),
            "a picture that cannot be converted ends the session"
        );
    }
}
