//! One client session: connect, `Capabilities`, wait for `Configure`, then receive, reassemble
//! and decode video, request keyframes on loss, keep the clock aligned, report telemetry and
//! send `LinkFeedback` every 100 ms for the host's rate control (ARCHITECTURE sections 6.2, 7,
//! 11).
//!
//! Everything runs in one task. Stream writes go through small bounded queues to writer futures,
//! so a stalled stream never holds up the datagram path (section 10).

use crate::clock::{CLOCK_SYNC_INTERVAL, Clock, ClockSync};
use crate::decoder::{Decoder, DecoderError, DecoderEvent, DecoderEvents};
use crate::feedback::{self, LinkMeter};
use crate::hud::Record;
use crate::telemetry::{FrameTimes, Stats};
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tokio::time::MissedTickBehavior;
use vetro_protocol::datagram::{Datagram, FragmentHeader, FrameFlags, FrameInfo, decode_datagram};
use vetro_protocol::messages::{
    ByeReason, Capabilities, CaptureState, ClockSample, CodecSupport, Configure, ControlMessage,
    Display, KeyframeRequest, MAX_CODECS, PairToken, Profile, StreamMessage, TelemetryDrops,
    TelemetryMessage,
};
use vetro_protocol::{PushOutcome, Reassembler, ReassemblerConfig, warm_up_fec};
use vetro_transport::{Client, ClientLink, MsgSender, close_code};

/// What the session needs to know about the host and this device.
#[derive(Debug, Clone)]
pub struct Config {
    pub host: SocketAddr,
    /// From the pairing QR; the only certificate accepted.
    pub host_fingerprint: vetro_transport::Fingerprint,
    /// First connection only: the QR's one-time token.
    pub pair_token: Option<PairToken>,
    /// An earlier session got an answer from this host at this address
    /// ([`crate::telemetry::StatsSnapshot::paired`]): [`run_reconnecting`] takes a first
    /// connection that finds nobody for a lost network, not for a wrong address.
    pub reached_before: bool,
    /// The panel's native mode, sent in `Capabilities`.
    pub display: Display,
    /// The clock telemetry and decoder events are measured on.
    pub clock: Clock,
    /// Touch and pen to send ([`crate::input::channel`]), timed on `clock`.
    pub input: Option<crate::input::Receiver>,
}

/// How a session ended without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The caller stopped it.
    Stopped,
    /// The host said `Bye`.
    Bye(ByeReason),
}

#[derive(Debug)]
pub enum Error {
    /// The host refused the pairing (close code 2): missing, wrong, expired or used token. Also
    /// reported when the connection closes with code 2 right after a connect that looked fine,
    /// which happens when two devices race for one token (the host checks it again at the end
    /// of its setup).
    NotPaired,
    /// The host closed with code 4: it cannot go on streaming (its encoder kept failing, e.g.
    /// after a GPU reset). Reconnecting may succeed.
    HostError,
    /// The host closed with code 5: the PC needs fixing first (its virtual display driver is
    /// missing, or does not offer this tablet's mode). Never retried.
    HostSetup,
    Transport(vetro_transport::Error),
    Decoder(DecoderError),
    /// The host broke the protocol; the client closes with code 1.
    Protocol(&'static str),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotPaired => f.write_str("pairing refused by the host"),
            Self::HostError => f.write_str("the host cannot go on streaming"),
            Self::HostSetup => f.write_str("the host is not set up to stream to this device"),
            Self::Transport(e) => e.fmt(f),
            Self::Decoder(e) => e.fmt(f),
            Self::Protocol(s) => write!(f, "protocol violation: {s}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<vetro_transport::Error> for Error {
    fn from(e: vetro_transport::Error) -> Self {
        match e {
            vetro_transport::Error::NotPaired => Self::NotPaired,
            vetro_transport::Error::HostError => Self::HostError,
            vetro_transport::Error::HostSetup => Self::HostSetup,
            e => Self::Transport(e),
        }
    }
}

/// Control messages waiting for the stream (keyframe and clock-sync requests). Full only when
/// the control stream has stalled; a keyframe request that does not fit is retried.
const CONTROL_QUEUE: usize = 16;
/// Telemetry messages waiting for the stream (one per frame); dropped when full.
const TELEMETRY_QUEUE: usize = 64;

/// Why a session is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// Close code 4: a bounded number of attempts.
    HostError,
    /// The network went away, or the engine died, which looks the same from here (#128):
    /// attempts until it is back.
    NetworkLost,
}

/// Whether a session that ended with `e` is tried again. `configured`: it got its `Configure`;
/// `before`: the cause of the retry it was, `None` for the first session.
fn retry(e: &Error, configured: bool, before: Option<Cause>) -> Option<Cause> {
    match e {
        Error::HostError => Some(Cause::HostError),
        // A first connection that never worked is not a lost network: the address may be wrong.
        Error::Transport(e)
            if e.is_lost() && (configured || before == Some(Cause::NetworkLost)) =>
        {
            Some(Cause::NetworkLost)
        }
        // An answer, not a failing host: the same app would get it again.
        Error::Transport(e) if e.is_version_mismatch() => None,
        // The host is still failing: the engine restarts, or an older one closes with code 1
        // when its encoder does not open. A rejected handshake (the device was unpaired, or the
        // pin no longer matches) will not heal by retrying.
        Error::Transport(e)
            if !configured
                && before == Some(Cause::HostError)
                && !matches!(e, vetro_transport::Error::Handshake(_)) =>
        {
            Some(Cause::HostError)
        }
        _ => None,
    }
}

/// Back-off for reconnecting. After [`Error::HostError`] (close code 4: the host's encoder kept
/// failing, and a new session opens a new one): waits of 0.5, 1, 2, 4 and 8 s, then it gives
/// up. A session that streamed for [`Reconnect::STABLE`] starts the count again, so a rare
/// failure in a long session is retried while an encoder that fails at once is not, forever.
/// After a lost network: waits of 0.5, 1, 2, 2, ... s, without an end.
#[derive(Debug, Default)]
pub struct Reconnect {
    failures: u32,
    losses: u32,
}

impl Reconnect {
    pub const FIRST_WAIT: Duration = Duration::from_millis(500);
    pub const ATTEMPTS: u32 = 5;
    pub const STABLE: Duration = Duration::from_secs(30);

    /// A session ended with a host error `streamed` after its `Configure`: the wait before the
    /// next connection, or `None` to give up.
    pub fn after_host_error(&mut self, streamed: Duration) -> Option<Duration> {
        if streamed >= Self::STABLE {
            self.failures = 0;
        }
        if self.failures >= Self::ATTEMPTS {
            return None;
        }
        let wait = Self::FIRST_WAIT * (1 << self.failures);
        self.failures += 1;
        Some(wait)
    }

    /// The network was lost, in a session that was `configured` or in one more attempt to get
    /// it back: the wait before the next connection.
    pub fn after_network_loss(&mut self, configured: bool) -> Duration {
        if configured {
            self.losses = 0;
        }
        let wait = Self::FIRST_WAIT * (1 << self.losses);
        self.losses = (self.losses + 1).min(2);
        wait
    }
}

/// [`run`], reconnecting after [`Error::HostError`] and after a lost network as [`Reconnect`]
/// allows; `stop` is honoured while waiting too. Once retrying a host error, an attempt that
/// ends before `Configure` with a connection error counts as one more failure; a rejected TLS
/// handshake (unpaired) or another protocol version (close code 3 too) does not, and ends it
/// with that error. [`Error::HostSetup`] (code 5) ends it at once, also during the retries: the
/// PC needs fixing first. Gives [`Error::HostError`] once it gives up; a lost network is retried
/// until it is back, from the first connection on if the host was [`Config::reached_before`].
/// While waiting and until the next `Configure`, `stats` reads as reconnecting.
pub async fn run_reconnecting<D: Decoder>(
    client: &Client,
    cfg: &Config,
    decoder: &mut D,
    stats: &Stats,
    stop: impl Future<Output = ()>,
) -> Result<End, Error> {
    tokio::pin!(stop);
    let mut policy = Reconnect::default();
    let mut cfg = cfg.clone();
    let mut cause = cfg.reached_before.then_some(Cause::NetworkLost);
    loop {
        let mut configured = None;
        let r = run_session(client, &cfg, decoder, stats, &mut stop, &mut configured).await;
        cause = match &r {
            Err(e) => {
                // The host closes with these codes only once it has redeemed the token.
                if matches!(e, Error::HostError | Error::HostSetup) {
                    stats.set_accepted();
                }
                retry(e, configured.is_some(), cause)
            }
            Ok(_) => None,
        };
        let wait = match cause {
            None => return r,
            Some(Cause::NetworkLost) => policy.after_network_loss(configured.is_some()),
            Some(Cause::HostError) => {
                let streamed = configured.map_or(Duration::ZERO, |t: Instant| t.elapsed());
                match policy.after_host_error(streamed) {
                    Some(wait) => wait,
                    None => return Err(Error::HostError),
                }
            }
        };
        stats.set_reconnecting(cause == Some(Cause::NetworkLost));
        // The host redeemed the token when the first session was set up: retries are the
        // reconnects of a paired device.
        cfg.pair_token = None;
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = &mut stop => return Ok(End::Stopped),
        }
        // Best effort: without a new socket the old one may still work, or the next try does.
        let _ = client.reopen();
    }
}

/// Runs one session until `stop` resolves (`Ok(End::Stopped)`), the host says `Bye`, or
/// something fails. `stop` is honoured at every point, also while connecting. Updates `stats`
/// as it goes. On return the connection is closed: code 1 after [`Error::Protocol`], else 0.
/// Before dropping the runtime, give [`Client::wait_idle`] a moment so the close packet leaves.
pub async fn run<D: Decoder>(
    client: &Client,
    cfg: &Config,
    decoder: &mut D,
    stats: &Stats,
    stop: impl Future<Output = ()>,
) -> Result<End, Error> {
    run_session(client, cfg, decoder, stats, stop, &mut None).await
}

/// [`run`], also setting `configured` to when the host's `Configure` arrived.
async fn run_session<D: Decoder>(
    client: &Client,
    cfg: &Config,
    decoder: &mut D,
    stats: &Stats,
    stop: impl Future<Output = ()>,
    configured: &mut Option<Instant>,
) -> Result<End, Error> {
    tokio::pin!(stop);
    let setup = async {
        let mut session = client
            .connect(cfg.host, cfg.host_fingerprint, cfg.pair_token.clone())
            .await?;
        // The probe blocks this thread: a codec that hangs in it must read as a stall.
        stats.alive(cfg.clock.now_us());
        let caps = capabilities(&cfg.display, decoder.profiles());
        session.control_tx.send(&caps).await?;
        Ok::<_, Error>(session)
    };
    let session = tokio::select! {
        s = setup => s?,
        () = &mut stop => return Ok(End::Stopped),
    };
    let link = session.link();
    // `ClockSample` is minor 1: an older host would close the telemetry stream on it.
    let send_clock_samples = session.version.minor >= 1;
    // `Drops` is minor 3 (ADR-0018).
    let send_drops = session.version.minor >= 3;
    let vetro_transport::ClientSession {
        control_tx,
        mut control_rx,
        input_tx,
        telemetry_tx,
        ..
    } = session;

    let (ctl, ctl_rx) = mpsc::channel(CONTROL_QUEUE);
    let (tel, tel_rx) = mpsc::channel(TELEMETRY_QUEUE);
    let background = async {
        tokio::join!(
            forward(control_tx, ctl_rx),
            forward(telemetry_tx, tel_rx),
            host_telemetry(&link, stats),
            async {
                match &cfg.input {
                    Some(rx) => crate::input::forward(rx, input_tx).await,
                    // Kept open: a finished stream reads as "no more input" to the host.
                    None => std::future::pending::<()>().await,
                }
            },
        );
        // A writer only stops when its stream fails; the main loop sees the connection end.
        std::future::pending().await
    };

    let main = async {
        let clock = cfg.clock;
        // Telemetry records this session could not queue (its queue or the decoder's was full).
        let drops = Arc::new(AtomicU64::new(0));
        let mut reported_drops = None;
        let (_, mut events_rx) = DecoderEvents::new(clock, Arc::clone(&drops)); // one queue per `Configure`
        let mut sync = ClockSync::new();
        let mut times = FrameTimes::default();
        let mut video: Option<Video> = None;
        // A video fragment that came before `Configure` (not expected: the host configures
        // first, but datagrams can overtake the control stream). It may have been the keyframe.
        let mut early: Option<u32> = None;
        // `seq` of the newest cursor position: older ones arriving late are dropped.
        let mut cursor_seq: Option<u32> = None;
        let mut sync_tick = tokio::time::interval(CLOCK_SYNC_INTERVAL);
        sync_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // Replaced by the reassembler's expire period (half a frame interval) on `Configure`.
        let mut expire_tick = tokio::time::interval(Duration::from_secs(1));
        let mut feedback_tick = tokio::time::interval(feedback::INTERVAL);
        feedback_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let request = |id: u32| {
            let msg = ControlMessage::KeyframeRequest(KeyframeRequest { lost_frame_id: id });
            let sent = ctl.try_send(msg).is_ok();
            if sent {
                stats.keyframe_request();
            }
            sent
        };
        let rtt_us = || u64::try_from(link.rtt().as_micros()).unwrap_or(u64::MAX);

        loop {
            tokio::select! {
                () = &mut stop => return Ok(End::Stopped),
                msg = control_rx.recv() => match msg? {
                    Some(ControlMessage::Configure(c)) => {
                        // Before the decoder, which may hang or fail: the pairing is confirmed
                        // now, and a hang must read as a stall.
                        stats.set_streaming(clock.now_us());
                        // What the replaced codec still reports goes to the old, closed queue.
                        let (events, rx) = DecoderEvents::new(clock, Arc::clone(&drops));
                        events_rx = rx;
                        decoder.configure(&c, events).map_err(Error::Decoder)?;
                        let mut v = Video::new(&c, clock.now_us());
                        feedback_tick.reset();
                        expire_tick = tokio::time::interval(Duration::from_micros(v.reassembler.expire_period_us()));
                        expire_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                        if let Some(id) = early.take() {
                            v.keys.want(id);
                        }
                        v.keys.flush(clock.now_us(), rtt_us(), &request);
                        video = Some(v);
                        *configured = Some(Instant::now());
                    }
                    Some(ControlMessage::ClockSyncResponse(r)) => {
                        let now_us = clock.now_us();
                        if let Some(e) = sync.on_response(&r, now_us) {
                            stats.set_clock(e);
                            if send_clock_samples && let Some(s) = sync.newest() {
                                let s = ClockSample { client_us: now_us, offset_us: s.offset_us, rtt_us: s.rtt_us };
                                queue_tel(&tel, TelemetryMessage::ClockSample(s), &drops);
                            }
                        }
                    }
                    Some(ControlMessage::Bye(b)) => return Ok(End::Bye(b.reason)),
                    Some(ControlMessage::CursorShape(c)) => stats.overlay.set_shape(c),
                    Some(ControlMessage::CaptureState(c)) => {
                        stats.overlay.set_secure(c == CaptureState::SecureDesktop);
                    }
                    // Host capabilities are informational.
                    Some(_) => {}
                    None => return Err(Error::Protocol("host ended the control stream")),
                },
                dgram = link.read_datagram() => {
                    let dgram = dgram?;
                    if let Some((header, payload)) = video_fragment(&dgram, stats, &mut cursor_seq) {
                        match &mut video {
                            None => early = Some(header.frame_id),
                            Some(v) => {
                                let received_us = clock.now_us();
                                let mut completed = None;
                                let pushed = v.reassembler.push(received_us, &header, payload);
                                if pushed.is_ok() {
                                    v.meter.fragment(&header, payload.len(), received_us);
                                }
                                match pushed {
                                    Ok(PushOutcome::Complete(frame)) => {
                                        stats.frame_complete(frame.fec_recovered, received_us);
                                        let info = frame.info;
                                        completed = Some(info);
                                        let decode_in_us = clock.now_us();
                                        if decoder.decode(&info, frame.data).map_err(Error::Decoder)? {
                                            times.queued(&info, received_us, decode_in_us, frame.fec_recovered);
                                        } else {
                                            stats.decoder_drop();
                                            v.keys.want(info.frame_id);
                                        }
                                    }
                                    Ok(PushOutcome::Pending | PushOutcome::Ignored) => {}
                                    Err(_) => stats.bad_datagram(),
                                }
                                v.keys.observe(&v.reassembler, stats);
                                if let Some(info) = completed {
                                    v.keys.completed(&info);
                                }
                                v.keys.flush(received_us, rtt_us(), &request);
                            }
                        }
                    }
                    // During a datagram burst this arm stays ready, so take decoder events here
                    // too (otherwise their frames' records are overwritten unreported), and give
                    // the budget back so the stream writers and quinn's driver get to run.
                    while let Ok(e) = events_rx.try_recv() {
                        on_event(e, &mut times, stats, &tel, &drops)?;
                    }
                    tokio::task::coop::consume_budget().await;
                }
                Some(e) = events_rx.recv() => on_event(e, &mut times, stats, &tel, &drops)?,
                _ = expire_tick.tick() => {
                    if let Some(v) = &mut video {
                        let now_us = clock.now_us();
                        v.reassembler.expire(now_us);
                        v.keys.observe(&v.reassembler, stats);
                        v.keys.flush(now_us, rtt_us(), &request);
                    }
                }
                _ = feedback_tick.tick() => {
                    stats.alive(clock.now_us());
                    if let Some(v) = &mut video {
                        let fb = v.meter.report(clock.now_us(), v.reassembler.lost_frames());
                        // Dropped when the queue is full; the host backs off if reports stop.
                        queue_tel(&tel, TelemetryMessage::LinkFeedback(fb), &drops);
                    }
                    // Cumulative, so a report lost to a full queue is repaired by the next one.
                    let n = drops.load(Relaxed);
                    if send_drops && reported_drops != Some(n) {
                        let d = TelemetryMessage::Drops(TelemetryDrops { dropped: n });
                        if tel.try_send(d).is_ok() {
                            reported_drops = Some(n);
                        }
                    }
                }
                _ = sync_tick.tick() => {
                    let _ = ctl.try_send(ControlMessage::ClockSyncRequest(sync.request(clock.now_us())));
                }
            }
        }
    };

    let r = tokio::select! {
        r = main => r,
        r = background => r,
    };
    link.close(match r {
        Err(Error::Protocol(_)) => close_code::PROTOCOL_ERROR,
        _ => close_code::NORMAL,
    });
    r
}

fn capabilities(d: &Display, profiles: Vec<Profile>) -> ControlMessage {
    let codecs = profiles
        .into_iter()
        .take(MAX_CODECS)
        .map(|profile| CodecSupport {
            profile,
            max_width: d.width,
            max_height: d.height,
            max_refresh_mhz: d.refresh_mhz,
        })
        .collect();
    ControlMessage::Capabilities(Capabilities {
        display: Some(d.clone()),
        codecs,
    })
}

/// The video fragment in `dgram`, if it is one. A cursor position newer than `cursor_seq` goes
/// to the overlay (latest wins, section 7.1); anything that does not decode is a host bug,
/// counted and discarded.
fn video_fragment<'a>(
    dgram: &'a [u8],
    stats: &Stats,
    cursor_seq: &mut Option<u32>,
) -> Option<(FragmentHeader, &'a [u8])> {
    match decode_datagram(dgram) {
        Ok(Datagram::Video { header, payload }) => Some((header, payload)),
        Ok(Datagram::Cursor(p)) => {
            // Wrapping comparison: a newer `seq` is less than half the range ahead.
            if cursor_seq.is_none_or(|last| p.seq.wrapping_sub(last).cast_signed() > 0) {
                *cursor_seq = Some(p.seq);
                stats.overlay.set_position(p.x, p.y, p.visible);
            }
            None
        }
        Err(_) => {
            stats.bad_datagram();
            None
        }
    }
}

/// Queues a telemetry message without waiting; a full queue drops it and counts the drop
/// (ADR-0018). Lock-free and allocation-free (section 10).
fn queue_tel(tel: &mpsc::Sender<TelemetryMessage>, m: TelemetryMessage, drops: &AtomicU64) {
    if let Err(TrySendError::Full(_)) = tel.try_send(m) {
        drops.fetch_add(1, Relaxed);
    }
}

/// Records a decoder event; a finished frame record goes to the telemetry queue (dropped when
/// full, and counted).
fn on_event(
    e: DecoderEvent,
    times: &mut FrameTimes,
    stats: &Stats,
    tel: &mpsc::Sender<TelemetryMessage>,
    drops: &AtomicU64,
) -> Result<(), Error> {
    let done = match e {
        DecoderEvent::Decoded {
            frame_id,
            at_us,
            render_pending,
        } => {
            stats.frame_decoded();
            times.decoded(frame_id, at_us, render_pending)
        }
        DecoderEvent::Rendered { frame_id, at_us } => times.rendered(frame_id, at_us),
        DecoderEvent::Error(e) => return Err(Error::Decoder(e)),
    };
    if let Some((capture_us, t)) = done {
        let times = t.clone();
        stats.hud.record(Record::Client { capture_us, times });
        queue_tel(tel, TelemetryMessage::ClientFrame(t), drops);
    }
    Ok(())
}

/// Reassembly state of the configured stream.
struct Video {
    reassembler: Reassembler,
    keys: Keys,
    meter: LinkMeter,
}

impl Video {
    fn new(c: &Configure, now_us: u64) -> Self {
        // Session start, not the first lost fragment (#77).
        // No logging here; on an error the first FEC use builds the tables, as before #77.
        let _ = warm_up_fec();
        let cfg = ReassemblerConfig::for_refresh(c.refresh_mhz);
        Self {
            keys: Keys::new(cfg.frame_timeout_us.max(1)),
            reassembler: Reassembler::new(cfg),
            meter: LinkMeter::new(now_us, cfg.frame_timeout_us),
        }
    }
}

/// When to ask the host for a keyframe.
///
/// A request is wanted when the reassembler lost a frame (id = `last_lost_frame()`), when the
/// decoder dropped a frame (its id), and when the first complete frame after `Configure` is not a
/// keyframe (its id − 1: the keyframe before it never arrived).
///
/// At most one request per RTT (at least one frame interval). A frame lost in that time should
/// have left the host before the request arrived, so the keyframe that answers it repairs that
/// loss too. But the RTT estimate can be too high and the lost frame can be that very keyframe
/// (#174), so the loss stays wanted until a newer keyframe completes, and is asked for
/// [`ANSWER_INTERVALS`] after the window. A request that does not fit the control queue stays
/// wanted and is retried on the next check.
struct Keys {
    interval_us: u64,
    seen_lost: u64,
    /// No complete frame yet since `Configure`.
    need_key: bool,
    /// Frame id to request; the newest wins.
    want: Option<u32>,
    /// `want` was lost inside the window: the keyframe on its way probably repairs it.
    covered: bool,
    last_sent_us: Option<u64>,
}

/// How long past the RTT a covered loss waits for its keyframe, in frame intervals: the next
/// frame's turn, its encoding, a large frame's transfer, and one to spare.
const ANSWER_INTERVALS: u64 = 4;

impl Keys {
    fn new(interval_us: u64) -> Self {
        Self {
            interval_us,
            seen_lost: 0,
            need_key: true,
            want: None,
            covered: false,
            last_sent_us: None,
        }
    }

    fn want(&mut self, id: u32) {
        if self.want.is_none_or(|w| newer(id, w)) {
            self.want = Some(id);
        }
        self.covered = false;
    }

    /// Turns the reassembler's loss counter into a wanted request.
    fn observe(&mut self, r: &Reassembler, stats: &Stats) {
        let lost = r.lost_frames();
        if lost == self.seen_lost {
            return;
        }
        stats.set_lost(lost);
        if let Some(id) = r.last_lost_frame() {
            self.want(id);
        }
        self.seen_lost = lost;
    }

    /// A frame completed. A keyframe repairs every older loss; the first frame of a stream must
    /// be one.
    fn completed(&mut self, info: &FrameInfo) {
        let first = std::mem::take(&mut self.need_key);
        if info.flags.contains(FrameFlags::KEYFRAME) {
            self.want = self.want.filter(|&w| !newer(info.frame_id, w));
        } else if first {
            self.want(info.frame_id.wrapping_sub(1));
        }
    }

    /// Sends the wanted request if the rate limit allows; `request` returns whether it was
    /// queued.
    fn flush(&mut self, now_us: u64, rtt_us: u64, request: &impl Fn(u32) -> bool) {
        let Some(id) = self.want else { return };
        let window = rtt_us.max(self.interval_us);
        let since = self.last_sent_us.map(|t| now_us.saturating_sub(t));
        self.covered |= since.is_some_and(|s| s < window);
        let grace = if self.covered {
            self.interval_us.saturating_mul(ANSWER_INTERVALS)
        } else {
            0
        };
        if since.is_none_or(|s| s >= window.saturating_add(grace)) && request(id) {
            self.last_sent_us = Some(now_us);
            self.want = None;
        }
    }
}

/// Frame `a` is newer than `b` (wrapping ids).
fn newer(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// Writes queued messages to a stream until the queue closes or the stream fails.
async fn forward<M: StreamMessage>(mut tx: MsgSender<M>, mut rx: mpsc::Receiver<M>) {
    while let Some(m) = rx.recv().await {
        if tx.send(&m).await.is_err() {
            break;
        }
    }
}

/// Reads the host's per-frame times for the HUD. An engine that sends none (#168) leaves the
/// host's stages unknown. It must be read in any case: an unread stream holds connection
/// flow-control credit.
async fn host_telemetry(link: &ClientLink, stats: &Stats) {
    if let Ok(mut rx) = link.accept_telemetry().await {
        while let Ok(Some(m)) = rx.recv().await {
            if let TelemetryMessage::HostFrame(h) = m {
                stats.hud.record(Record::Host(h));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app shows these texts.
    #[test]
    fn errors_say_what_went_wrong() {
        let decoder = DecoderError {
            what: "configure",
            code: -38,
        };
        for (e, says) in [
            (Error::Protocol("two hellos"), "two hellos"),
            (Error::Decoder(decoder), "configure (-38)"),
            (
                Error::Transport(vetro_transport::Error::Timeout),
                "timed out",
            ),
        ] {
            assert!(e.to_string().contains(says), "{e}");
        }
    }

    #[test]
    fn a_telemetry_message_a_full_queue_refuses_is_counted() {
        let (tel, _rx) = mpsc::channel(1);
        let drops = AtomicU64::new(0);
        let m = || TelemetryMessage::Drops(TelemetryDrops { dropped: 0 });
        queue_tel(&tel, m(), &drops);
        queue_tel(&tel, m(), &drops);
        assert_eq!(drops.load(Relaxed), 1);
    }
    use proptest::prelude::*;
    use std::cell::{Cell, RefCell};
    use vetro_protocol::Fragmenter;

    /// A `request` that records what it was asked and answers `queued`.
    fn recorder(queued: bool, log: &RefCell<Vec<u32>>) -> impl Fn(u32) -> bool + '_ {
        move |id| {
            log.borrow_mut().push(id);
            queued
        }
    }

    fn info(frame_id: u32, key: bool) -> FrameInfo {
        FrameInfo {
            frame_id,
            flags: if key {
                FrameFlags::KEYFRAME
            } else {
                FrameFlags::empty()
            },
            capture_ts_us: 0,
        }
    }

    #[test]
    fn a_full_control_queue_keeps_the_request_and_does_not_start_the_window() {
        let log = RefCell::new(Vec::new());
        let mut k = Keys::new(1_000);
        k.want(3);
        k.flush(0, 0, &recorder(false, &log));
        assert_eq!(k.want, Some(3), "kept for a retry");
        // Had the failed attempt started the window, this would be suppressed.
        k.flush(10, 0, &recorder(true, &log));
        assert_eq!(*log.borrow(), [3, 3]);
        assert_eq!(k.want, None);
    }

    #[test]
    fn a_loss_inside_the_window_waits_for_the_keyframe_on_its_way() {
        let log = RefCell::new(Vec::new());
        let ask = recorder(true, &log);
        let mut k = Keys::new(1_000);
        k.want(1);
        k.flush(0, 0, &ask);
        k.want(2);
        k.flush(900, 0, &ask);
        k.flush(4_999, 0, &ask);
        assert_eq!(*log.borrow(), [1], "the window, then four intervals");
        k.completed(&info(3, true));
        k.flush(5_000, 0, &ask);
        assert_eq!(*log.borrow(), [1], "keyframe 3 repaired it");

        k.want(4);
        k.flush(5_000, 0, &ask);
        k.want(5);
        k.flush(5_900, 2_000, &ask);
        k.completed(&info(6, false));
        k.flush(10_999, 2_000, &ask);
        assert_eq!(*log.borrow(), [1, 4], "the window is at least one RTT");
        k.flush(11_000, 2_000, &ask);
        assert_eq!(*log.borrow(), [1, 4, 5], "no keyframe came: asked again");

        // A new loss after the window is asked for at once.
        k.want(7);
        k.flush(13_000, 2_000, &ask);
        assert_eq!(*log.borrow(), [1, 4, 5, 7]);
        // A keyframe repairs only what is older.
        k.want(9);
        k.flush(13_500, 2_000, &ask);
        k.completed(&info(8, true));
        k.flush(19_000, 2_000, &ask);
        assert_eq!(*log.borrow(), [1, 4, 5, 7, 9]);
    }

    #[test]
    fn the_first_frame_of_a_stream_must_be_a_keyframe() {
        let mut k = Keys::new(1_000);
        k.completed(&info(7, true));
        k.completed(&info(8, false));
        assert_eq!(k.want, None, "only the first frame is checked");

        let mut k = Keys::new(1_000);
        k.completed(&info(7, false));
        assert_eq!(k.want, Some(6));
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

        /// C-8 (#174): whatever is lost or refused by the decoder, and however wrong the RTT
        /// estimate is, once the losses stop the decoder has a keyframe newer than all of them.
        /// Two requests are never closer than max(RTT estimate, one frame interval).
        #[test]
        fn c8_every_loss_ends_in_a_keyframe(
            // Per frame: 0 and 1 lost, 2 refused by the decoder; the RTT estimate in intervals.
            fates in proptest::collection::vec((0u8..8, 0u64..60), 1..120),
            delay in 0u64..6, // one way, in intervals
        ) {
            const T: u64 = 1_000; // one frame interval at 1000 Hz
            let calm = (7, fates.last().unwrap().1);
            // The longest wait for a request, then its keyframe's way back.
            let frames = fates.into_iter().chain(std::iter::repeat_n(calm, 90));
            let (now, sent) = (Cell::new((0, 0)), RefCell::new(Vec::new()));
            let request = |_: u32| {
                sent.borrow_mut().push(now.get());
                true
            };
            let mut keys = Keys::new(T);
            let mut reassembler = Reassembler::new(ReassemblerConfig::for_refresh(1_000_000));
            let (mut fragmenter, stats) = (Fragmenter::new(), Stats::default());
            let (mut answered, mut decodable) = (0, false);
            for (id, (fate, rtt)) in (0u32..).zip(frames) {
                let at = u64::from(id) * T;
                now.set((at, rtt * T));
                // The host makes one keyframe for all requests that reached it since the last.
                let reached = sent.borrow().iter().filter(|s| s.0 + 2 * delay * T < at).count();
                let key = id == 0 || reached > answered;
                answered = reached;
                if fate > 1 {
                    let info = info(id, key);
                    let d = fragmenter.fragment(info, &[7], 1200, 0).unwrap().next().unwrap();
                    let Ok(Datagram::Video { header, payload }) = decode_datagram(d) else {
                        panic!("a video fragment");
                    };
                    let whole = reassembler.push(at, &header, payload).unwrap();
                    prop_assert!(matches!(whole, PushOutcome::Complete(_)));
                    if fate == 2 {
                        keys.want(id);
                    }
                    keys.observe(&reassembler, &stats);
                    keys.completed(&info);
                    keys.flush(at, rtt * T, &request);
                }
                decodable = fate > 2 && (decodable || key);
                // The expire tick, between two frames.
                let tick = at + T / 2;
                now.set((tick, rtt * T));
                reassembler.expire(tick);
                keys.observe(&reassembler, &stats);
                keys.flush(tick, rtt * T, &request);
            }
            prop_assert!(decodable, "requests (µs, RTT): {:?}", sent.borrow());
            for w in sent.borrow().windows(2) {
                prop_assert!(w[1].0 - w[0].0 >= w[1].1.max(T), "{w:?}");
            }
        }
    }

    #[test]
    fn undecodable_datagrams_are_counted_and_cursor_positions_kept_newest_first() {
        let stats = Stats::default();
        let mut seq = None;
        assert!(video_fragment(&[], &stats, &mut seq).is_none());
        assert!(video_fragment(&[9, 1, 2], &stats, &mut seq).is_none());
        assert_eq!(stats.snapshot().bad_datagrams, 2);
        let at = |seq: u32, x: i32| {
            let mut d = Vec::new();
            vetro_protocol::datagram::encode_cursor(
                &vetro_protocol::datagram::CursorPosition {
                    seq,
                    x,
                    y: 7,
                    visible: true,
                },
                &mut d,
            );
            d
        };
        let x = |s: &Stats| (s.overlay.word() & 0xffff) as i16;
        assert!(video_fragment(&at(u32::MAX, 5), &stats, &mut seq).is_none());
        assert_eq!(x(&stats), 5);
        // Newer across the wrap, then an older one that arrived late: dropped.
        assert!(video_fragment(&at(1, 6), &stats, &mut seq).is_none());
        assert!(video_fragment(&at(u32::MAX - 1, 9), &stats, &mut seq).is_none());
        assert_eq!((x(&stats), seq), (6, Some(1)));
        assert_eq!(
            stats.snapshot().bad_datagrams,
            2,
            "positions are not bad datagrams"
        );
    }

    #[test]
    fn only_a_host_error_or_a_lost_network_is_retried() {
        use Cause::{HostError, NetworkLost};
        use vetro_protocol::version::{PROTOCOL_VERSION, VersionMismatch};
        use vetro_transport::Error as T;
        use vetro_transport::close_code;
        let every = [None, Some(HostError), Some(NetworkLost)];
        let closed_with = |code: u32| {
            let close = quinn::ApplicationClose {
                error_code: code.into(),
                reason: Default::default(),
            };
            Error::from(T::from(quinn::ConnectionError::ApplicationClosed(close)))
        };
        let lost = || Error::Transport(T::Timeout);
        for before in every {
            for configured in [false, true] {
                assert_eq!(
                    retry(&Error::HostError, configured, before),
                    Some(HostError)
                );
                // Permanent, whatever came before.
                for e in [
                    Error::HostSetup,
                    Error::NotPaired,
                    Error::Transport(T::VersionMismatch(VersionMismatch {
                        local: PROTOCOL_VERSION,
                        remote: PROTOCOL_VERSION,
                    })),
                    closed_with(close_code::VERSION_MISMATCH),
                    Error::Protocol("test"),
                    Error::Decoder(DecoderError {
                        what: "test",
                        code: -1,
                    }),
                ] {
                    assert_eq!(retry(&e, configured, before), None, "{e:?}");
                }
            }
            // An established session that loses the network always goes on.
            assert_eq!(retry(&lost(), true, before), Some(NetworkLost));
        }
        // Before `Configure` it goes on for the reason it was already retrying; a first
        // connection that never worked is not retried.
        for before in every {
            assert_eq!(retry(&lost(), false, before), before);
        }
        // An answer from the host (here: it broke the protocol) is not a lost network.
        let answer = Error::Transport(T::Protocol("test"));
        assert_eq!(retry(&answer, true, Some(NetworkLost)), None);
        assert_eq!(retry(&answer, false, Some(NetworkLost)), None);
        assert_eq!(retry(&answer, false, Some(HostError)), Some(HostError));
        // An older engine whose encoder does not open closes with code 1: still failing.
        let older = closed_with(close_code::PROTOCOL_ERROR);
        assert_eq!(retry(&older, false, Some(HostError)), Some(HostError));
        assert_eq!(retry(&older, true, Some(HostError)), None);
    }

    #[test]
    fn a_lost_network_is_retried_without_end_and_never_in_a_busy_loop() {
        let mut p = Reconnect::default();
        let mut waits = |n: usize| -> Vec<u128> {
            (0..n)
                .map(|i| p.after_network_loss(i == 0).as_millis())
                .collect()
        };
        assert_eq!(waits(6), [500, 1_000, 2_000, 2_000, 2_000, 2_000]);
        // The network came back and was lost again: short waits first.
        assert_eq!(waits(2), [500, 1_000]);
    }

    #[test]
    fn reconnect_backs_off_gives_up_and_starts_over_after_a_stable_session() {
        let ms = Duration::from_millis;
        let mut p = Reconnect::default();
        // An encoder that fails at once: five tries, doubling waits, then give up for good.
        let waits: Vec<_> = (0..6).map(|_| p.after_host_error(ms(300))).collect();
        assert_eq!(
            waits,
            [500, 1_000, 2_000, 4_000, 8_000]
                .map(|w| Some(ms(w)))
                .into_iter()
                .chain([None])
                .collect::<Vec<_>>()
        );
        assert_eq!(p.after_host_error(ms(300)), None);
        // A session that streamed long enough was a success: the count starts over.
        assert_eq!(p.after_host_error(Reconnect::STABLE), Some(ms(500)));
        assert_eq!(p.after_host_error(ms(300)), Some(ms(1_000)));
        assert_eq!(
            p.after_host_error(Reconnect::STABLE - ms(1)),
            Some(ms(2_000))
        );
    }
}
