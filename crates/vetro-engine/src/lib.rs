//! Vetro host engine (ARCHITECTURE section 5, ADR-0011).
//!
//! M1-4 skeleton: command line, identity path, one session at a time, a synthetic
//! [`source::VideoSource`] on its own thread, the per-frame send path and JSONL telemetry.
//! M1-12: the tray's [`Control`] handle (served over the pipe by [`ipc`]) and the paired
//! devices on disk ([`paired`]). M1-8: a virtual monitor per session ([`Engine::with_display`]).
//! M1-9: that monitor's desktop is the stream ([`TestPattern::Desktop`], the command line's
//! default with a virtual monitor), encoded only when it changes, with the pointer sent apart
//! ([`overlay`]). M1-10: touch and pen from the input stream are injected into that monitor
//! ([`Engine::with_input`], [`input`]). `--test-pattern gpu-bars` runs the same encoder (M1-7)
//! on bars drawn on the GPU.
//!
//! Session flow (section 7): the client's `Capabilities` (with its display mode) starts the
//! stream: the engine negotiates the codec (AV1 > HEVC > H.264), answers `Configure` and starts
//! the source; the client's `LinkFeedback` drives the encoder bitrate and the FEC share
//! (`vetro_encode::rate`), and a client that stops reporting gets a back-off;
//! `KeyframeRequest` forces the next frame to be a keyframe; `ClockSyncRequest` is answered
//! on the host clock that also stamps every frame. Every client stream is read for the whole
//! session (section 8, flow control). A newly established session replaces the running one
//! (fresh beats complete).
#![forbid(unsafe_code)]

pub mod config;
pub mod discovery;
mod display;
pub mod host_times;
pub mod input;
pub mod ipc;
mod marker;
pub mod overlay;
pub mod paired;
mod pump;
#[cfg(test)]
mod regressions;
pub mod settings;
pub mod source;
pub mod telemetry;

pub use config::{Config, TestPattern};

use display::{Display, Lease};
use host_times::HostTimes;
use overlay::{Changes, Overlay};
use pump::{EncodedFrame, Pump};
use source::{Clock, MovingBars, VideoSource};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;
use telemetry::{FrameRecord, Record, Telemetry};
use tokio::sync::{mpsc, watch};
use vetro_display::{Error as DisplayError, Mode, Monitor, VirtualDisplay};
use vetro_encode::backend;
use vetro_encode::rate::{CEILING_US, RateController};
use vetro_ipc::{Device, PairingStarted, Settings, Status};
use vetro_protocol::datagram::CursorPosition;
use vetro_protocol::messages::{
    Capabilities, CaptureState, ClockSyncResponse, Configure, ControlMessage, HostFrameTimes,
    LINK_FEEDBACK_INTERVAL_US, PairToken, Profile, TelemetryMessage,
};
use vetro_protocol::{Fragmenter, warm_up_fec};
use vetro_transport::{
    Error, Fingerprint, Host, HostSession, Identity, MsgReceiver, PAIR_TOKEN_TTL, PeerStream,
    close_code,
};

/// A control reply that cannot be queued in this time means the client stopped reading its
/// control stream; the session is closed rather than left frozen.
const CONTROL_SEND_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a clean stop waits for the close packets to leave.
const CLOSE_WAIT: Duration = Duration::from_millis(500);

/// Lowest refresh the engine streams at; protocol validation caps the top.
const MIN_REFRESH_MHZ: u32 = 10_000;

pub(crate) fn log(args: fmt::Arguments<'_>) {
    // Cold path only: session start/end and refused connections, never per frame.
    eprintln!("vetro-engine: {args}");
}

/// Registers the calling hot-path thread with MMCSS (section 10) until the guard drops. Called
/// once at thread start, before the loop. A failure is logged once per process and the thread
/// runs on at normal priority.
#[cfg(windows)]
fn mmcss() -> Option<vetro_encode::mmcss::Mmcss> {
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    vetro_encode::mmcss::Mmcss::register(vetro_encode::mmcss::TASK)
        .inspect_err(|e| {
            if !LOGGED.swap(true, Ordering::Relaxed) {
                log(format_args!("{e}; hot-path threads run at normal priority"));
            }
        })
        .ok()
}

#[cfg(not(windows))]
fn mmcss() -> Option<()> {
    None
}

/// A running stream: the source thread and the rate controller that retargets it.
struct Stream {
    pump: Pump,
    rate: RateController,
    /// The peer's address if it is on the USB tethering cable ([`discovery::over_tether`]).
    usb_peer: Option<IpAddr>,
    /// A report showed loss: until this host time the cable gets parity too.
    lossy_until_us: Option<u64>,
    sent: Sent,
    /// The virtual monitor's name, for input mapping.
    monitor: Option<String>,
    /// The pointer and capture state, when the source captures a screen.
    overlay: Option<Arc<Overlay>>,
    /// Sequence number of the last cursor position sent.
    cursor_seq: u32,
    /// Media streaming mode is requested while this is held (#154).
    #[cfg(windows)]
    _wlan: Option<std::sync::mpsc::Sender<()>>,
    /// Last, so the source has stopped when the monitor's grace period starts.
    _monitor: Option<Lease>,
}

/// Asks for media streaming mode on the Wi-Fi adapter that carries the session, if `switch` is `1`,
/// until the result is dropped. An error is logged and the stream runs without it. Every WLAN call
/// is on a detached thread: a service that hangs delays neither the start nor the end of a stream.
#[cfg(windows)]
fn wlan_streaming(
    switch: Option<&std::ffi::OsStr>,
    local: Option<std::net::IpAddr>,
) -> Option<std::sync::mpsc::Sender<()>> {
    if switch.is_none_or(|v| v != "1") {
        return None;
    }
    let (held, ended) = std::sync::mpsc::channel();
    let run = move || {
        let Some(adapter) = local.and_then(discovery::wifi_adapter) else {
            log(format_args!(
                "Wi-Fi media streaming mode: the session is not on Wi-Fi"
            ));
            return;
        };
        let request = match vetro_wlan::Streaming::start(&adapter) {
            Ok(r) => r,
            Err(e) => {
                log(format_args!("Wi-Fi media streaming mode: {e}"));
                return;
            }
        };
        // Read back, so that a log proves the mode at both ends of the stream.
        let state = || match request.is_on() {
            Ok(true) => "on".into(),
            Ok(false) => "off".into(),
            Err(e) => format!("unknown ({e})"),
        };
        log(format_args!(
            "Wi-Fi media streaming mode requested, reads back: {}",
            state()
        ));
        // Nothing is ever sent: this returns when the stream drops its end.
        let _ = ended.recv();
        log(format_args!(
            "Wi-Fi media streaming mode at the end of the stream: {}",
            state()
        ));
    };
    if let Err(e) = std::thread::Builder::new()
        .name("vetro-wlan".into())
        .spawn(run)
    {
        log(format_args!("Wi-Fi media streaming mode: {e}"));
        return None;
    }
    Some(held)
}

impl Stream {
    /// Rate control input: one client report plus what the host sent over the same time.
    fn on_feedback(&mut self, fb: &vetro_protocol::messages::LinkFeedback, now_us: u64) {
        let sent_kbps = self.sent.kbps(now_us);
        if let Some(kbps) = self.rate.on_feedback(fb, now_us, sent_kbps).bitrate_kbps {
            self.pump.set_bitrate(kbps);
        }
        if fb.loss_permille > 0 {
            self.lossy_until_us = Some(now_us.saturating_add(CEILING_US));
        } else if self.lossy_until_us.is_some_and(|until| now_us >= until) {
            self.lossy_until_us = None;
        }
    }

    /// FEC share of the next frame, sent to `peer`: none on the cable while the client reports no
    /// loss, else rate control's. After a report with loss the cable goes back to none once
    /// [`CEILING_US`] passed without another: until then every lost datagram would cost a
    /// keyframe. A session QUIC migrates off the cable has another address, so it gets parity.
    fn fec_percent(&self, peer: IpAddr) -> u8 {
        if self.usb_peer == Some(peer) && self.lossy_until_us.is_none() {
            0
        } else {
            self.rate.fec_percent()
        }
    }
}

/// What the host sent between two `LinkFeedback`s, for the app-limited rule.
struct Sent {
    bytes: u64,
    /// Start of the window (host clock).
    since_us: u64,
    /// The last measurement.
    kbps: u32,
}

impl Sent {
    fn new(now_us: u64) -> Self {
        Self {
            bytes: 0,
            since_us: now_us,
            kbps: 0,
        }
    }

    /// The sent rate for a report taken at `now_us`. Reports closer together than half an
    /// interval (several taken at once after a stall of the session loop) share the last
    /// measurement: the bytes sent meanwhile belong to all of them, and a window of a few µs
    /// would read 0, as if the stream were idle (app-limited).
    fn kbps(&mut self, now_us: u64) -> u32 {
        let dt = now_us.saturating_sub(self.since_us);
        if dt >= u64::from(LINK_FEEDBACK_INTERVAL_US / 2) {
            self.kbps = u32::try_from(self.bytes * 8_000 / dt).unwrap_or(u32::MAX);
            (self.bytes, self.since_us) = (0, now_us);
        }
        self.kbps
    }
}

/// The bound endpoint plus everything a session needs.
pub struct Engine {
    shared: Arc<Shared>,
    clock: Clock,
    cfg: Config,
    telemetry: Telemetry,
    display: Option<Display>,
    input: Option<input::InjectorFactory>,
    /// The other end of `Shared::kick`; moved into the session loop by [`Engine::run`].
    kick: Option<mpsc::Receiver<()>>,
}

/// What the session loop and the tray ([`Control`]) share. Nothing here is touched per frame.
struct Shared {
    host: Host,
    fingerprint: Fingerprint,
    bind: SocketAddr,
    paired_file: Option<PathBuf>,
    settings_file: Option<PathBuf>,
    /// Read when a stream starts; `settings.set` changes it.
    bitrate_kbps: AtomicU32,
    /// What the tray sees. The session loop never polls it.
    status: watch::Sender<Status>,
    /// Unpair's wake-up for the session loop: capacity 1, filled with `try_send` (a full
    /// channel already holds a wake-up). The loop polls the receiver up to once per pass, frame
    /// passes included; with nothing queued that poll reads the queue and registers on an
    /// atomic waker, so it takes no lock (section 10). Taking a wake-up (once per unpair) locks the channel's
    /// own semaphore, which `try_send` never locks. The loop does not wait on `status`: a
    /// pending `watch` `changed()` locks the waiter list the tray's subscribers share on every
    /// poll.
    kick: mpsc::Sender<()>,
    /// Bumped by every unpair, after it revoked the device ([`Shared::paired_check`]).
    unpairs: AtomicU64,
    /// Bumped whenever a pairing window opens or closes, so the expiry timer of an older
    /// window does nothing.
    pairing_gen: AtomicU64,
    /// Held while a window opens or closes by request, so [`Control::release_pairing`]'s
    /// "is it still mine?" check and its close cannot straddle another window opening.
    pairing_lock: Mutex<()>,
    /// One writer of `paired.json` (each writes the current list) or `settings.json` at a time.
    save: Mutex<()>,
}

/// Names one pairing window, so its opener can close that window and no other. Every open or
/// close of a window bumps a counter that only grows, so a lease never matches a later window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PairingLease(u64);

/// The tray's handle on a running engine (ARCHITECTURE section 5.6). Cheap to clone; every
/// call is cold-path and never waits on the session loop.
#[derive(Clone)]
pub struct Control(Arc<Shared>);

enum End {
    Replaced(Box<HostSession>),
    Closed,
    Shutdown,
}

impl Engine {
    /// Binds `cfg.bind` with `identity`, trusting the devices stored in `cfg.paired_file`, takes
    /// the cap stored in `cfg.settings_file` over `cfg.bitrate_kbps` (not with
    /// `cfg.ignore_settings`), and opens the telemetry file. Call inside a tokio runtime.
    pub fn bind(cfg: &Config, identity: &Identity) -> Result<Self, Error> {
        let paired = match &cfg.paired_file {
            Some(p) => paired::load(p)?,
            None => Vec::new(),
        };
        let mut bitrate_kbps = cfg.bitrate_kbps;
        let settings_file = cfg.settings_file.as_ref().filter(|_| !cfg.ignore_settings);
        if cfg.ignore_settings {
            log(format_args!(
                "bitrate cap: {bitrate_kbps} kbit/s, the default (--ignore-settings: a saved one is ignored)"
            ));
        }
        if let Some(p) = settings_file {
            match settings::load(p) {
                Ok(kbps) => {
                    bitrate_kbps = kbps;
                    log(format_args!("bitrate cap: {kbps} kbit/s, set by the user"));
                }
                Err(why) => log(format_args!(
                    "bitrate cap: {bitrate_kbps} kbit/s, the default ({why})"
                )),
            }
        }
        let telemetry = match &cfg.telemetry_out {
            Some(path) => Telemetry::to_file(path)?,
            None => Telemetry::disabled(),
        };
        let host = Host::bind(cfg.bind, identity, paired)?;
        let bind = host.local_addr()?;
        let fingerprint = identity.fingerprint();
        let status = Status {
            ipc_version: vetro_ipc::IPC_VERSION,
            engine_version: env!("CARGO_PKG_VERSION").into(),
            host_fingerprint: fingerprint.to_string(),
            listen: bind.to_string(),
            pairing: false,
            session: None,
            problem: None,
            stopping: false,
            devices: devices(&host.paired()),
        };
        let (kick, kick_rx) = mpsc::channel(1);
        Ok(Self {
            shared: Arc::new(Shared {
                host,
                fingerprint,
                bind,
                paired_file: cfg.paired_file.clone(),
                settings_file: settings_file.cloned(),
                bitrate_kbps: AtomicU32::new(bitrate_kbps),
                status: watch::Sender::new(status),
                kick,
                unpairs: AtomicU64::new(0),
                pairing_gen: AtomicU64::new(0),
                pairing_lock: Mutex::new(()),
                save: Mutex::new(()),
            }),
            clock: Clock::new(),
            cfg: cfg.clone(),
            telemetry,
            display: None,
            input: None,
            kick: Some(kick_rx),
        })
    }

    /// Gives each session a virtual monitor in the client's mode. The engine owns that monitor:
    /// [`Engine::run`] removes it when it stops, and when it starts if a crashed engine left it
    /// (`Config::vdd_marker`).
    pub fn with_display(mut self, vdd: Box<dyn VirtualDisplay>) -> Self {
        self.display = Some(Display::new(
            vdd,
            self.cfg.vdd_grace,
            self.cfg.vdd_marker.clone(),
        ));
        self
    }

    /// Injects each session's touch and pen into its virtual monitor through injectors from
    /// `factory` (one per session, made on the input thread). Without it, or without a virtual
    /// monitor, input is read and dropped.
    pub fn with_input(mut self, factory: input::InjectorFactory) -> Self {
        self.input = Some(factory);
        self
    }

    /// Runs `f` on the virtual monitor, if there is one, off the async workers (it blocks).
    async fn with_monitor(&self, f: fn(&Display)) {
        if let Some(d) = self.display.clone() {
            let _ = tokio::task::spawn_blocking(move || f(&d)).await;
        }
    }

    pub fn local_addr(&self) -> Result<SocketAddr, Error> {
        Ok(self.shared.bind)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.shared.fingerprint
    }

    /// The handle the tray IPC serves.
    pub fn control(&self) -> Control {
        Control(self.shared.clone())
    }

    /// Opens a pairing window (5 minutes, one use).
    pub fn start_pairing(&self) -> Result<PairToken, Error> {
        self.shared.start_pairing().map(|(token, _)| token)
    }

    /// The pairing QR's content (ARCHITECTURE section 8), token as 32 lowercase hex digits.
    /// `a=` is the `--bind` address, or for a wildcard bind the suitable LAN IPv4 addresses,
    /// USB tethering first ([`discovery::pair_ips`]); with none the call fails.
    pub fn pair_uri(&self, token: &PairToken) -> Result<String, Error> {
        self.shared.pair_uri(token)
    }

    /// Serves sessions until `shutdown` resolves, then closes the endpoint and flushes
    /// telemetry.
    pub async fn run(mut self, shutdown: impl Future<Output = ()>) -> Result<(), Error> {
        let mut kick = self.kick.take().expect("`run` consumes self");
        // Engine start, not the first frame with parity (#77).
        if let Err(e) = warm_up_fec() {
            log(format_args!(
                "FEC warm-up failed, the first FEC frame builds the tables: {e}"
            ));
        }
        self.with_monitor(Display::recover).await;
        let advertiser = self.advertise();
        let (tx, mut sessions) = mpsc::channel::<HostSession>(1);
        let shared = self.shared.clone();
        let acceptor = tokio::spawn(async move {
            while let Some(connecting) = shared.host.accept().await {
                let tx = tx.clone();
                let shared = shared.clone();
                // Own task per setup, so a slow peer holds up nobody (transport docs).
                tokio::spawn(async move {
                    match connecting.establish().await {
                        Ok(s) => {
                            // Saved here, not in the session task, so the disk write never
                            // delays a running stream.
                            if s.newly_paired
                                && let Err(e) = shared.persist().await
                            {
                                log(format_args!(
                                    "pairing not saved, it lasts until the engine stops: {e}"
                                ));
                            }
                            if s.token_used {
                                shared.token_used();
                            }
                            let _ = tx.send(s).await;
                        }
                        Err(e) => log(format_args!("connection not set up: {e}")),
                    }
                });
            }
        });

        tokio::pin!(shutdown);
        let mut next = None;
        for session_no in 0u32.. {
            let session = match next.take() {
                Some(s) => s,
                None => tokio::select! {
                    () = &mut shutdown => break,
                    Some(s) = sessions.recv() => s,
                },
            };
            if let Some(a) = &advertiser {
                a.session(true);
            }
            match self
                .serve(session, session_no, &mut sessions, &mut kick, &mut shutdown)
                .await
            {
                End::Replaced(s) => next = Some(*s),
                End::Closed => {
                    if let Some(a) = &advertiser {
                        a.session(false);
                    }
                }
                End::Shutdown => break,
            }
        }

        // First, so that it is out before the pipe goes: the tray does not start this engine again.
        self.shared.publish(|st| st.stopping = true);
        acceptor.abort();
        self.with_monitor(Display::remove_now).await;
        if let Some(a) = advertiser {
            // Withdraw first, so no tablet is sent to an engine that is going away. The goodbye
            // waits on a thread: not on an async worker.
            let _ = tokio::task::spawn_blocking(move || drop(a)).await;
        }
        self.shared.host.close();
        let _ = tokio::time::timeout(CLOSE_WAIT, self.shared.host.wait_idle()).await;
        let dropped = self.telemetry.dropped();
        if dropped > 0 {
            log(format_args!("{dropped} telemetry records dropped"));
        }
        self.telemetry.finish()?;
        log(format_args!("stopped"));
        Ok(())
    }

    /// Publishes the service on the LAN addresses of the bound socket and follows the network
    /// ([`discovery::Follower`]). Discovery is a convenience (the tablet can always dial an
    /// address, section 6.2), so a failure is logged and the engine serves anyway.
    fn advertise(&self) -> Option<discovery::Follower> {
        for line in
            discovery::tether_report(&discovery::interfaces(), discovery::default_route_ip())
        {
            log(format_args!("{line}"));
        }
        let bound = self.local_addr().ok()?;
        discovery::Follower::start(bound, self.shared.fingerprint)
            .inspect_err(|e| log(format_args!("mDNS off: {e}")))
            .ok()
    }

    async fn serve<F: Future<Output = ()>>(
        &self,
        mut s: HostSession,
        session_no: u32,
        sessions: &mut mpsc::Receiver<HostSession>,
        kick: &mut mpsc::Receiver<()>,
        shutdown: &mut Pin<&mut F>,
    ) -> End {
        log(format_args!(
            "session with {}{}",
            s.peer,
            if s.newly_paired {
                " (newly paired)"
            } else {
                ""
            }
        ));
        let shared = &self.shared;
        // Checked here, for an unpair before this session was handed over, and on every unpair
        // wake-up below; `Control::unpair` revokes before it sends the wake-up, so no unpair
        // falls between the two.
        if !shared.is_paired(&s.peer) {
            s.close(close_code::NOT_PAIRED);
            log(format_args!("session with {} refused: unpaired", s.peer));
            return End::Closed;
        }
        let peer = s.peer.to_string();
        shared.publish(|st| st.session = Some(peer));
        let streams = s.stream_acceptor();
        let mut accepted = 0;
        let mut input: Option<input::Input> = None;
        let (target, target_rx) = watch::channel(None::<String>);
        let (input_failed_tx, mut input_failed) = mpsc::channel(1);
        let mut client_telemetry = None;
        let mut stream: Option<Stream> = None;
        let mut fragmenter = Fragmenter::new();
        let host_times = s.telemetry_tx.take().map(HostTimes::start);

        let (end, code, why) = loop {
            tokio::select! {
                () = &mut *shutdown => break (End::Shutdown, close_code::NORMAL, "engine stopping".into()),
                Some(newer) = sessions.recv() => {
                    break (End::Replaced(Box::new(newer)), close_code::NORMAL, "replaced by a newer session".into());
                }
                Some(()) = kick.recv() => if !shared.is_paired(&s.peer) {
                    break (End::Closed, close_code::NOT_PAIRED, "unpaired".into());
                },
                msg = s.control_rx.recv() => match msg {
                    Ok(Some(m)) => match self.on_control(&mut s, m, &mut stream).await {
                        Ok(true) => {
                            let m = stream.as_ref().and_then(|st| st.monitor.clone());
                            target.send_if_modified(|t| {
                                let changed = *t != m;
                                *t = m;
                                changed
                            });
                        }
                        Ok(false) => break (End::Closed, close_code::NORMAL, "client said bye".into()),
                        // No encoder opened (e.g. during a GPU reset): reconnecting may succeed.
                        Err(Error::HostError) => break (End::Closed, close_code::HOST_ERROR, "video source did not open".into()),
                        // The driver is missing or lacks the mode: a retry cannot fix it (#88).
                        Err(Error::HostSetup) => break (End::Closed, close_code::HOST_SETUP, "virtual monitor not available".into()),
                        Err(e) => break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string()),
                    },
                    Ok(None) => break (End::Closed, close_code::NORMAL, "control stream finished".into()),
                    Err(e) => break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string()),
                },
                st = streams.accept(), if accepted < 2 => match st {
                    Ok(PeerStream::Input(r)) => {
                        accepted += 1;
                        let cx = input::Context {
                            factory: self.input.clone(),
                            target: target_rx.clone(),
                            paired: shared.paired_check(s.peer),
                            failed: input_failed_tx.clone(),
                            session: session_no,
                            clock: self.clock,
                            rec: self.telemetry.recorder(),
                        };
                        match input::Input::start(r, cx) {
                            Ok(i) => input = Some(i),
                            Err(e) => break (End::Closed, close_code::HOST_ERROR, format!("input thread: {e}")),
                        }
                    }
                    Ok(PeerStream::Telemetry(r)) => {
                        (accepted, client_telemetry) = (accepted + 1, Some(r));
                    }
                    Err(e) => break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string()),
                },
                Some(e) = input_failed.recv() => break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string()),
                m = next_msg(&mut client_telemetry) => match m {
                    Ok(m) => self.on_telemetry(session_no, &mut stream, m),
                    Err(e) => break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string()),
                },
                changes = next_changes(stream.as_ref()) => {
                    if let Some(st) = &mut stream
                        && let Err(e) = send_changes(&mut s, st, changes).await
                    {
                        // As for a failed control reply (`on_control`).
                        break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string());
                    }
                }
                frame = next_frame(stream.as_ref().map(|st| &st.pump)) => {
                    // `next_frame` only yields while a stream runs.
                    let Some(frame) = frame else {
                        // The encoder kept failing (e.g. GPU reset); reconnecting may succeed.
                        break (End::Closed, close_code::HOST_ERROR, "video source failed".into());
                    };
                    if let Err(e) = self.before_frame(session_no, &mut client_telemetry, &mut stream) {
                        break (End::Closed, close_code::PROTOCOL_ERROR, e.to_string());
                    }
                    if let Some(st) = &mut stream
                        && let Err(e) = self.send(&s, session_no, &mut fragmenter, st, frame, host_times.as_ref())
                    {
                        break (End::Closed, close_code::NORMAL, e.to_string());
                    }
                }
            }
        };
        s.close(code);
        shared.publish(|st| {
            st.session = None;
            // The tablet is told only "PC error" (close code 4): the reason is for the tray.
            if code == close_code::HOST_ERROR && st.problem.is_none() {
                st.problem = Some(format!("{why} (no working hardware video encoder?)"));
            }
        });
        drop(streams);
        // Ends the input thread, which cancels whatever is still down.
        drop(target);
        // Joining the source and input threads blocks (the source up to `source::MAX_BLOCK`):
        // not on an async worker.
        let _ = tokio::task::spawn_blocking(move || drop((input, stream))).await;
        log(format_args!("session with {} ended: {why}", s.peer));
        let missed = host_times.map_or(0, |t| t.dropped());
        if missed > 0 {
            log(format_args!(
                "{missed} frame times not sent to the client's HUD"
            ));
        }
        end
    }

    /// Per frame, before it is sent: first every telemetry message that already arrived, then
    /// the host timeout (section 7). A stalled loop must not read its own stall as a client that
    /// stopped reporting. `Err`: the telemetry stream broke the protocol.
    fn before_frame(
        &self,
        session: u32,
        telemetry: &mut Option<MsgReceiver<TelemetryMessage>>,
        stream: &mut Option<Stream>,
    ) -> Result<(), Error> {
        while let Some(m) = ready_msg(telemetry) {
            self.on_telemetry(session, stream, m?);
        }
        if let Some(st) = stream
            && let Some(kbps) = st.rate.on_silence(self.clock.now_us())
        {
            st.pump.set_bitrate(kbps);
        }
        Ok(())
    }

    /// One message from the client's telemetry stream (`None`: it finished). Link reports drive
    /// rate control; everything the client reports also goes to the JSONL for the HIL harness
    /// (M1-11).
    fn on_telemetry(&self, session: u32, stream: &mut Option<Stream>, m: Option<TelemetryMessage>) {
        match m {
            Some(TelemetryMessage::LinkFeedback(fb)) => {
                let host_us = self.clock.now_us();
                if let Some(st) = stream {
                    st.on_feedback(&fb, host_us);
                }
                self.telemetry.record(Record::Link {
                    session,
                    host_us,
                    fb,
                });
            }
            Some(TelemetryMessage::ClientFrame(t)) => {
                self.telemetry.record(Record::Client { session, t });
            }
            Some(TelemetryMessage::ClockSample(s)) => {
                self.telemetry.record(Record::Clock { session, s });
            }
            Some(TelemetryMessage::Drops(d)) => {
                self.telemetry.record(Record::ClientDrops {
                    session,
                    dropped: d.dropped,
                });
            }
            _ => {}
        }
    }

    /// Handles one control message. `Ok(false)`: the client closed the session.
    async fn on_control(
        &self,
        s: &mut HostSession,
        msg: ControlMessage,
        stream: &mut Option<Stream>,
    ) -> Result<bool, Error> {
        match msg {
            ControlMessage::Capabilities(caps) => {
                // shortcut: a later Capabilities (mode change) is ignored; the tablet reconnects
                // to change mode. A second stream on one connection must continue the frame
                // numbering across its `Configure` (section 7.1, ADR-0019), or the client's new
                // reassembler takes late fragments of the old stream for new frames.
                if stream.is_none() {
                    *stream = Some(self.start_stream(s, caps).await?);
                }
            }
            ControlMessage::KeyframeRequest(_) => {
                if let Some(st) = stream {
                    st.pump.request_keyframe();
                }
            }
            ControlMessage::ClockSyncRequest(r) => {
                let host_recv_us = self.clock.now_us();
                let resp = ClockSyncResponse {
                    seq: r.seq,
                    client_send_us: r.client_send_us,
                    host_recv_us,
                    host_send_us: self.clock.now_us(),
                };
                send_control(s, &ControlMessage::ClockSyncResponse(resp)).await?;
            }
            ControlMessage::Bye(_) => return Ok(false),
            _ => {
                return Err(Error::Protocol(
                    "unexpected control message from the client",
                ));
            }
        }
        Ok(true)
    }

    /// Negotiates the codec, opens the source, answers `Configure` and starts the pump.
    /// `Err(Error::HostError)`: the source did not open (the session closes with code 4).
    /// `Err(Error::HostSetup)`: the virtual monitor cannot exist until the owner fixes the PC
    /// (code 5).
    async fn start_stream(&self, s: &mut HostSession, caps: Capabilities) -> Result<Stream, Error> {
        let d = caps
            .display
            .ok_or(Error::Protocol("client Capabilities without a display"))?;
        if d.refresh_mhz < MIN_REFRESH_MHZ {
            return Err(Error::Protocol("client refresh rate below 10 Hz"));
        }
        // The host's list is known only by opening encoders: candidates are the client's
        // profiles at this mode, best first (ADR-0005).
        let candidates = backend::candidates(None, &caps.codecs, d.width, d.height, d.refresh_mhz);
        if candidates.is_empty() {
            // Before the virtual monitor, so a hopeless session does not touch the desktop.
            return Err(Error::Protocol("no codec in common with the client"));
        }
        // The cap the tray can set (`settings.set`), read once per stream.
        let kbps = self.shared.bitrate_kbps.load(Ordering::Relaxed);
        let pattern = self.cfg.pattern;
        let (w, h, hz) = (d.width, d.height, d.refresh_mhz);
        // The monitor first: the encoder must run on the GPU that renders it (section 5.1).
        let (lease, monitor) = match self.display.clone() {
            None => (None, None),
            Some(display) => {
                let mode = Mode::from_mhz(w, h, hz);
                let (lease, monitor) = tokio::task::spawn_blocking(move || display.acquire(mode))
                    .await
                    .map_err(|_| Error::HostError)?
                    .map_err(|e| {
                        log(format_args!("virtual monitor: {e}"));
                        self.shared.publish(|st| st.problem = Some(e.to_string()));
                        match e {
                            DisplayError::DriverMissing | DisplayError::ModeNotOffered { .. } => {
                                Error::HostSetup
                            }
                            _ => Error::HostError,
                        }
                    })?;
                (Some(lease), Some(monitor))
            }
        };
        self.shared.publish(|st| st.problem = None);
        let monitor_name = monitor.as_ref().map(|m| m.name.clone());
        // Opening a hardware encoder takes a few hundred ms: off the async workers.
        let (source, profile, live_retarget) = tokio::task::spawn_blocking(move || {
            open_source(pattern, &candidates, monitor.as_ref(), w, h, hz, kbps)
        })
        .await
        .map_err(|_| Error::HostError)??;
        if backend::is_experimental(profile) {
            log(format_args!("streaming {profile:?} (experimental)"));
        }
        let configure = Configure {
            profile,
            width: d.width,
            height: d.height,
            refresh_mhz: d.refresh_mhz,
            bitrate_kbps: kbps,
        };
        send_control(s, &ControlMessage::Configure(configure)).await?;
        let overlay = source.overlay();
        let peer = s.peer_ip();
        // Lists the adapters: off the async workers. A failure means Wi-Fi's behaviour.
        let usb = tokio::task::spawn_blocking(move || {
            discovery::over_tether(peer, &discovery::interfaces())
        })
        .await
        .unwrap_or(false);
        if usb {
            log(format_args!("the session is on USB tethering: no FEC"));
        }
        #[cfg(windows)]
        let wlan = wlan_streaming(
            std::env::var_os("VETRO_WLAN_STREAMING").as_deref(),
            s.local_ip(),
        );
        Ok(Stream {
            pump: Pump::start(source, self.clock)?,
            rate: RateController::new(kbps, live_retarget),
            usb_peer: usb.then_some(peer),
            lossy_until_us: None,
            sent: Sent::new(self.clock.now_us()),
            monitor: monitor_name,
            overlay,
            cursor_seq: 0,
            #[cfg(windows)]
            _wlan: wlan,
            _monitor: lease,
        })
    }

    /// The per-frame path: fragment, queue, record. Allocates nothing in steady state. `Err`
    /// ends the session.
    fn send(
        &self,
        s: &HostSession,
        session: u32,
        fragmenter: &mut Fragmenter,
        stream: &mut Stream,
        frame: EncodedFrame,
        host_times: Option<&HostTimes>,
    ) -> Result<(), Error> {
        let (pump, fec_percent) = (&stream.pump, stream.fec_percent(s.peer_ip()));
        let res = s.send_frame(fragmenter, frame.info, &frame.data, fec_percent);
        let send_us = self.clock.now_us();
        let out = match res {
            Ok(datagrams) => {
                stream.sent.bytes += frame.data.len() as u64;
                stream.rate.set_live(frame.meta.bitrate_kbps, send_us);
                let encoded_bytes = u32::try_from(frame.data.len()).unwrap_or(u32::MAX);
                // For the client's HUD (#168), after the frame. Only queued here: `HostTimes`
                // writes the stream in its own task, so no stream write is awaited in this loop.
                if let Some(t) = host_times {
                    t.record(HostFrameTimes {
                        frame_id: frame.info.frame_id,
                        capture_us: frame.meta.capture_us,
                        encode_start_us: frame.meta.encode_start_us,
                        encode_end_us: frame.meta.encode_end_us,
                        send_us,
                        encoded_bytes,
                    });
                }
                self.telemetry.record(FrameRecord {
                    session,
                    frame_id: frame.info.frame_id,
                    keyframe: frame.meta.keyframe,
                    capture_us: frame.meta.capture_us,
                    encode_start_us: frame.meta.encode_start_us,
                    encode_end_us: frame.meta.encode_end_us,
                    send_us,
                    encoded_bytes,
                    datagrams: u32::try_from(datagrams).unwrap_or(u32::MAX),
                    bitrate_kbps: frame.meta.bitrate_kbps,
                    fec_percent,
                });
                Ok(())
            }
            // Only this frame is lost (e.g. the path MTU shrank): restart the chain.
            Err(Error::Datagram(_) | Error::Fragment(_)) => {
                pump.request_keyframe();
                Ok(())
            }
            Err(e) => Err(e),
        };
        pump.mailbox.recycle(frame.data);
        out
    }
}

impl Shared {
    /// Opens a window; the number identifies it (see [`PairingLease`]).
    fn start_pairing(self: &Arc<Self>) -> Result<(PairToken, u64), Error> {
        let _one_change = self
            .pairing_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let token = self.host.start_pairing()?;
        let generation = self.pairing_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.publish(|st| st.pairing = true);
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(PAIR_TOKEN_TTL).await;
            if let Some(s) = weak.upgrade() {
                // Under the lock: a window opened between the check and the publish would
                // otherwise be shown as closed.
                let _one_change = s
                    .pairing_lock
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if s.pairing_gen.load(Ordering::Relaxed) == generation {
                    s.publish(|st| st.pairing = false);
                }
            }
        });
        Ok((token, generation))
    }

    /// A token was used (a new device is saved): the window it belonged to is over. A window
    /// opened since, while the save ran, is a new one and stays; closing it here would leave
    /// its token live while no owner or UI sees a window.
    fn token_used(&self) {
        let _one_change = self
            .pairing_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.host.pairing_open() {
            self.close_pairing();
        }
    }

    /// The window closed (stopped, or its token used): only the status changes. Call with
    /// `pairing_lock` held.
    fn close_pairing(&self) {
        self.pairing_gen.fetch_add(1, Ordering::Relaxed);
        self.publish(|st| st.pairing = false);
    }

    fn pair_uri(&self, token: &PairToken) -> Result<String, Error> {
        let addr = self.bind;
        let ips = discovery::pair_ips(addr, &discovery::lan_ipv4s());
        if ips.is_empty() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                "no LAN IPv4 address for the pairing URI: join a network or pass --bind <LAN IP>:47800",
            )));
        }
        // The owner is at the PC now: the moment to say the cable steals the route (R3).
        for line in
            discovery::tether_report(&discovery::interfaces(), discovery::default_route_ip())
        {
            log(format_args!("{line}"));
        }
        let ip = ips.join(",");
        let t: String = token.0.iter().map(|b| format!("{b:02x}")).collect();
        Ok(format!(
            "vetro://pair?fp={}&t={t}&a={ip}&p={}",
            self.fingerprint,
            addr.port()
        ))
    }

    fn is_paired(&self, fp: &Fingerprint) -> bool {
        self.host.paired().contains(fp)
    }

    /// Whether `peer` is still paired, for the input thread to ask before every batch: one atomic
    /// load, unless a device was unpaired since the last call (section 10).
    fn paired_check(self: &Arc<Self>, peer: Fingerprint) -> input::Paired {
        let (shared, mut checked) = (self.clone(), None);
        Box::new(move || {
            // Before the list is read: an unpair that comes in between shows at the next call.
            let now = shared.unpairs.load(Ordering::Acquire);
            if checked != Some(now) && shared.is_paired(&peer) {
                checked = Some(now);
            }
            checked == Some(now)
        })
    }

    /// Changes the status, refreshes its device list and wakes every subscriber.
    fn publish(&self, f: impl FnOnce(&mut Status)) {
        let list = devices(&self.host.paired());
        self.status.send_modify(|st| {
            f(st);
            st.devices = list;
        });
    }

    /// Writes the current paired list to `paired.json` (none configured: nothing to do). The
    /// write, fsync and rename run on the blocking pool, never on an async worker.
    async fn persist(self: &Arc<Self>) -> Result<(), Error> {
        if self.paired_file.is_none() {
            return Ok(());
        }
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            let _one_writer = me
                .save
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let path = me.paired_file.as_deref().expect("checked above");
            paired::save(path, &me.host.paired())
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
        .map_err(Error::Io)
    }
}

fn devices(paired: &[Fingerprint]) -> Vec<Device> {
    let mut list: Vec<Device> = paired
        .iter()
        .map(|f| Device {
            fingerprint: f.to_string(),
        })
        .collect();
    list.sort_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
    list
}

impl Control {
    pub fn status(&self) -> Status {
        self.0.status.borrow().clone()
    }

    /// Status changes from now on; the current value counts as seen.
    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.0.status.subscribe()
    }

    /// Opens a pairing window and returns the QR content, with the lease on that window.
    /// Without a LAN address for the URI the window is closed again and the call fails.
    pub(crate) fn start_pairing(&self) -> Result<(PairingStarted, PairingLease), Error> {
        let (token, generation) = self.0.start_pairing()?;
        let lease = PairingLease(generation);
        match self.0.pair_uri(&token) {
            Ok(uri) => Ok((
                PairingStarted {
                    uri,
                    expires_in_s: PAIR_TOKEN_TTL.as_secs(),
                },
                lease,
            )),
            Err(e) => {
                self.release_pairing(lease);
                Err(e)
            }
        }
    }

    /// Closes the window `lease` was issued for, only if it is still the open one: a window
    /// opened since (by another tray or `--pair`), or closed since, is left alone.
    pub(crate) fn release_pairing(&self, lease: PairingLease) {
        let _one_change = self
            .0
            .pairing_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.0.pairing_gen.load(Ordering::Relaxed) == lease.0 {
            self.0.host.stop_pairing();
            self.0.close_pairing();
        }
    }

    /// Forgets `fp`, closes its running session (close code 2) and saves the list. Returns
    /// whether it was paired. On a save error the device stays revoked until the engine stops
    /// and the error is returned, since the file still lists it.
    pub async fn unpair(&self, fp: &Fingerprint) -> Result<bool, Error> {
        // Revoked and published before the save, so the session closes without waiting on it.
        let removed = self.0.host.unpair(fp);
        // Input stops here, also while the session loop is busy and closes the session later.
        self.0.unpairs.fetch_add(1, Ordering::Release);
        self.0.publish(|_| {});
        // After the revoke, so the loop's check sees it. The loop closes the session if its peer
        // is `fp`; on `Full` a wake-up the loop has not taken yet will run that check.
        let _ = self.0.kick.try_send(());
        if removed {
            self.0.persist().await?;
        }
        Ok(removed)
    }

    pub fn settings(&self) -> Settings {
        Settings {
            bind: self.0.bind.to_string(),
            bitrate_kbps: self.0.bitrate_kbps.load(Ordering::Relaxed),
        }
    }

    /// Range-checked by the IPC parser; applies from the next stream and after a restart. The error
    /// is that of the save: the old cap then stays, so nobody is told of one that is not kept.
    pub async fn set_bitrate(&self, kbps: u32) -> std::io::Result<()> {
        let me = self.0.clone();
        tokio::task::spawn_blocking(move || {
            // Held for both, so file and memory never disagree.
            let _one_writer = me.save.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(path) = &me.settings_file {
                settings::save(path, kbps)?;
            }
            me.bitrate_kbps.store(kbps, Ordering::Relaxed);
            Ok(())
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)))
    }
}

/// Queues a control reply, giving up after [`CONTROL_SEND_TIMEOUT`] (the caller then closes the
/// session with a protocol error), so a client that stops reading control cannot freeze the
/// session loop.
async fn send_control(s: &mut HostSession, msg: &ControlMessage) -> Result<(), Error> {
    tokio::time::timeout(CONTROL_SEND_TIMEOUT, s.control_tx.send(msg))
        .await
        .unwrap_or(Err(Error::Stream(
            "control reply timed out: client not reading",
        )))
}

/// What capture saw besides pictures, once something changed; never while no source reports it.
async fn next_changes(stream: Option<&Stream>) -> Changes {
    match stream.and_then(|st| st.overlay.as_deref()) {
        Some(o) => o.changes().await,
        None => std::future::pending().await,
    }
}

/// Sends the pointer (a datagram, latest wins) and, on the control stream, a new shape and a
/// change of capture state. `Err` ends the session.
async fn send_changes(s: &mut HostSession, st: &mut Stream, c: Changes) -> Result<(), Error> {
    if let Some((x, y, visible)) = c.position {
        st.cursor_seq = st.cursor_seq.wrapping_add(1);
        let pos = CursorPosition {
            seq: st.cursor_seq,
            x,
            y,
            visible,
        };
        match s.send_cursor(&pos) {
            // Only this position is lost; the next one replaces it anyway.
            Ok(()) | Err(Error::Datagram(_)) => {}
            Err(e) => return Err(e),
        }
    }
    if let Some(shape) = c.shape {
        send_control(s, &ControlMessage::CursorShape(shape)).await?;
    }
    if let Some(state) = for_minor(c.state, s.version.minor) {
        send_control(s, &ControlMessage::CaptureState(state)).await?;
    }
    Ok(())
}

/// `state` if the session's protocol minor has `CaptureState` (2): an older client would close
/// the control stream on it.
fn for_minor(state: Option<CaptureState>, minor: u16) -> Option<CaptureState> {
    state.filter(|_| minor >= 2)
}

/// The next frame; `None` when the source failed for good.
async fn next_frame(pump: Option<&Pump>) -> Option<EncodedFrame> {
    match pump {
        Some(p) => p.mailbox.take().await,
        None => std::future::pending().await,
    }
}

/// Reads one message; a finished stream is set to `None` and never polled again.
async fn next_msg<M: vetro_protocol::messages::StreamMessage>(
    rx: &mut Option<MsgReceiver<M>>,
) -> Result<Option<M>, Error> {
    let Some(r) = rx else {
        return std::future::pending().await;
    };
    let m = r.recv().await?;
    if m.is_none() {
        *rx = None;
    }
    Ok(m)
}

/// [`next_msg`] if a message (or the end, or an error) is already waiting; `None` without
/// waiting otherwise. `MsgReceiver::recv` is cancel-safe, so a pending poll loses nothing, and
/// the next `select!` pass registers the real waker again before the loop sleeps.
fn ready_msg<M: vetro_protocol::messages::StreamMessage>(
    rx: &mut Option<MsgReceiver<M>>,
) -> Option<Result<Option<M>, Error>> {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(next_msg(rx)).poll(&mut cx) {
        std::task::Poll::Ready(m) => Some(m),
        std::task::Poll::Pending => None,
    }
}

/// The session's source, the profile it encodes, and whether it retargets in place (rate
/// control paces changes for one that needs a new encoder each time). `candidates` is best
/// first; `monitor` is the virtual monitor, whose GPU encodes (`None`: the first hardware one,
/// and nothing to capture).
fn open_source(
    pattern: TestPattern,
    candidates: &[Profile],
    monitor: Option<&Monitor>,
    width: u32,
    height: u32,
    refresh_mhz: u32,
    bitrate_kbps: u32,
) -> Result<(Box<dyn VideoSource>, Profile, bool), Error> {
    let &best = candidates
        .first()
        .ok_or(Error::Protocol("no codec in common with the client"))?;
    let adapter = monitor.map(|m| m.adapter_luid);
    match pattern {
        // No codec: the bytes are opaque, any profile will do.
        TestPattern::MovingBars => Ok((
            Box::new(MovingBars::new(refresh_mhz, bitrate_kbps)),
            best,
            true,
        )),
        #[cfg(windows)]
        TestPattern::GpuBars | TestPattern::GpuNoise => gpu_bars(
            pattern,
            candidates,
            adapter,
            width,
            height,
            refresh_mhz,
            bitrate_kbps,
        ),
        #[cfg(windows)]
        TestPattern::Scripted => gpu_bars(
            pattern,
            candidates,
            adapter,
            width,
            height,
            refresh_mhz,
            bitrate_kbps,
        )
        .map(|(src, p, live)| (Box::new(source::Scripted::new(src)) as _, p, live)),
        #[cfg(windows)]
        TestPattern::Desktop => {
            let Some(monitor) = monitor else {
                log(format_args!("desktop capture needs the virtual monitor"));
                return Err(Error::HostError);
            };
            desktop(
                candidates,
                monitor,
                width,
                height,
                refresh_mhz,
                bitrate_kbps,
            )
        }
        #[cfg(not(windows))]
        TestPattern::GpuBars
        | TestPattern::GpuNoise
        | TestPattern::Scripted
        | TestPattern::Desktop => {
            let _ = (adapter, width, height);
            Err(Error::Protocol(
                "GPU patterns and desktop capture need Windows",
            ))
        }
    }
}

/// The GPU or its encoder failed (a reset, a driver update): code 4, the client retries.
#[cfg(windows)]
fn host_error(e: vetro_encode::Error) -> Error {
    log(format_args!("encoder: {e}"));
    Error::HostError
}

/// The first candidate whose hardware encoder opens on `device`.
#[cfg(windows)]
fn open_encoder(
    device: &vetro_encode::d3d11::Device,
    candidates: &[Profile],
    (width, height, refresh_mhz, bitrate_kbps): (u32, u32, u32, u32),
) -> Result<(vetro_encode::ffmpeg::FfmpegEncoder, Profile), Error> {
    let mut last = vetro_encode::Error("no candidates".into());
    for &profile in candidates {
        let settings = vetro_encode::Settings {
            profile,
            width,
            height,
            refresh_mhz,
            bitrate_kbps,
        };
        match vetro_encode::ffmpeg::FfmpegEncoder::open(device, &settings) {
            Ok(enc) => {
                log(format_args!(
                    "encoding {profile:?} with {:?} on {}",
                    enc.backend(),
                    device.adapter
                ));
                return Ok((enc, profile));
            }
            Err(e) => last = e,
        }
    }
    Err(host_error(last))
}

/// The virtual monitor's desktop, duplicated and encoded on the GPU that renders it.
#[cfg(windows)]
fn desktop(
    candidates: &[Profile],
    monitor: &Monitor,
    width: u32,
    height: u32,
    refresh_mhz: u32,
    bitrate_kbps: u32,
) -> Result<(Box<dyn VideoSource>, Profile, bool), Error> {
    use vetro_encode::d3d11::Device;
    use vetro_encode::dda::Dda;

    let device = Device::open(Some(monitor.adapter_luid)).map_err(host_error)?;
    let capture = Dda::open(&device, &monitor.name, width, height).map_err(host_error)?;
    let mode = (width, height, refresh_mhz, bitrate_kbps);
    let (enc, profile) = open_encoder(&device, candidates, mode)?;
    let live = enc.backend().retargets_live();
    Ok((Box::new(source::Desktop::new(capture, enc)), profile, live))
}

/// GPU bars (or noise) into the render adapter's hardware encoder: the first candidate that opens.
#[cfg(windows)]
fn gpu_bars(
    pattern: TestPattern,
    candidates: &[Profile],
    adapter: Option<u64>,
    width: u32,
    height: u32,
    refresh_mhz: u32,
    bitrate_kbps: u32,
) -> Result<(Box<dyn VideoSource>, Profile, bool), Error> {
    use vetro_encode::d3d11::{Bars, Device};
    use vetro_encode::ffmpeg::Surface;

    let device = Device::open(adapter).map_err(host_error)?;
    let bars = match pattern {
        TestPattern::GpuNoise => Bars::noise(&device, width, height),
        _ => Bars::new(&device, width, height),
    }
    .map_err(host_error)?;
    let mode = (width, height, refresh_mhz, bitrate_kbps);
    let (enc, profile) = open_encoder(&device, candidates, mode)?;
    let paint: source::Painter<Surface> =
        Box::new(move |s, seq| bars.draw(&device, &s.texture, s.index, seq));
    let live = enc.backend().retargets_live();
    let src = source::Encoded::new(enc, paint, refresh_mhz);
    Ok((Box::new(src), profile, live))
}

#[cfg(test)]
mod tests {
    #[test]
    fn capture_state_goes_only_to_minor_2_clients() {
        use vetro_protocol::messages::CaptureState::SecureDesktop;
        assert_eq!(super::for_minor(Some(SecureDesktop), 1), None);
        assert_eq!(super::for_minor(Some(SecureDesktop), 0), None);
        assert_eq!(
            super::for_minor(Some(SecureDesktop), 2),
            Some(SecureDesktop)
        );
        assert_eq!(super::for_minor(None, 2), None);
    }

    use super::*;
    use vetro_protocol::messages::LinkFeedback;
    use vetro_transport::Client;

    const WAIT: Duration = Duration::from_secs(10);

    /// The address is not a Wi-Fi one, so no case here changes the PC's Wi-Fi.
    #[cfg(windows)]
    #[test]
    fn media_streaming_mode_is_off_by_default() {
        let local = Some(std::net::Ipv4Addr::LOCALHOST.into());
        for switch in [None, Some(""), Some("0"), Some("true")] {
            assert!(
                wlan_streaming(switch.map(AsRef::as_ref), local).is_none(),
                "{switch:?}"
            );
        }
        assert!(wlan_streaming(Some("1".as_ref()), local).is_some());
    }

    fn report(delay_gradient_us: i32) -> TelemetryMessage {
        TelemetryMessage::LinkFeedback(LinkFeedback {
            interval_us: 100_000,
            delay_gradient_us,
            loss_permille: 0,
            received_kbps: 1_000,
            frames_lost: 0,
        })
    }

    #[test]
    fn reports_taken_together_share_the_last_sent_rate() {
        let mut sent = Sent::new(0);
        // 125 000 bytes in 500 ms: 2 Mbit/s.
        sent.bytes = 125_000;
        assert_eq!(sent.kbps(500_000), 2_000);
        // Two more reports drained right after it (a stalled loop): the same rate, not 0.
        sent.bytes += 1_000;
        assert_eq!(sent.kbps(500_020), 2_000);
        assert_eq!(sent.kbps(500_040), 2_000);
        // The next one, an interval later, measures the window since the first of them: the
        // 12 500 bytes sent after 500 ms, over 100 ms.
        sent.bytes += 11_500;
        assert_eq!(sent.kbps(600_000), 1_000);
    }

    /// The session loop stalled past the host timeout while a report waited: `before_frame`
    /// takes the report first, so the silence check finds a fresh one and does not cut.
    #[tokio::test]
    async fn a_report_that_waited_through_a_stall_prevents_the_silence_cut() {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let mut stream = Some(moving_bars_stream(engine.clock));
        let (_keep, mut c, mut rx) = telemetry_pair().await;
        // The first report, then the stall: a second report waits in the stream past the timeout.
        let st = stream.as_mut().unwrap();
        st.on_feedback(&calm(), engine.clock.now_us());
        c.telemetry_tx
            .send(&TelemetryMessage::LinkFeedback(calm()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_micros(
            vetro_encode::rate::FEEDBACK_TIMEOUT_US + 100_000,
        ))
        .await;
        engine.before_frame(0, &mut rx, &mut stream).unwrap();
        let rate = |s: &Option<Stream>| s.as_ref().unwrap().rate.bitrate_kbps();
        assert_eq!(rate(&stream), CAP, "no silence cut");
        // Real silence: the same call cuts.
        tokio::time::sleep(Duration::from_micros(
            vetro_encode::rate::FEEDBACK_TIMEOUT_US + 100_000,
        ))
        .await;
        engine.before_frame(0, &mut rx, &mut stream).unwrap();
        assert!(rate(&stream) < CAP, "a silent client gets less");
    }

    const CAP: u32 = 20_000;

    fn moving_bars_stream(clock: Clock) -> Stream {
        Stream {
            pump: Pump::start(Box::new(MovingBars::new(60_000, CAP)), clock).unwrap(),
            rate: RateController::new(CAP, true),
            usb_peer: None,
            lossy_until_us: None,
            sent: Sent::new(clock.now_us()),
            monitor: None,
            overlay: None,
            cursor_seq: 0,
            #[cfg(windows)]
            _wlan: None,
            _monitor: None,
        }
    }

    /// #173: a busy PC's own delay swings by 10 ms while the link's queue grows by 11 ms per
    /// report. The client's delay holds both, in windows aligned with the host's or one report
    /// apart, and the queue must show through.
    #[tokio::test]
    async fn a_swinging_pc_delay_does_not_hide_a_congested_link() {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let ((_host, _client, h), _c, _rx) = telemetry_pair().await;
        // Capture times lie up to 10 ms back.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let pc_us = |report: u64| (report % 2) * 10_000;
        for apart in [0, 1] {
            let mut st = moving_bars_stream(engine.clock);
            st.sent = Sent::new(0);
            for i in 1..=6 {
                let mut f = st.pump.mailbox.take().await.unwrap();
                f.meta.capture_us = engine.clock.now_us() - pc_us(i + apart);
                // One interval at the cap, so the report is not app-limited.
                f.data.resize(CAP as usize * 1_000 / 8 / 10, 0);
                engine
                    .send(&h, 0, &mut Fragmenter::new(), &mut st, f, None)
                    .unwrap();
                let report = LinkFeedback {
                    delay_gradient_us: 11_000 + pc_us(i) as i32 - pc_us(i - 1) as i32,
                    received_kbps: CAP * 9 / 10,
                    ..calm()
                };
                st.on_feedback(&report, i * u64::from(LINK_FEEDBACK_INTERVAL_US));
            }
            assert!(st.rate.bitrate_kbps() < CAP, "windows {apart} report apart");
        }
    }

    /// What the overlay reports reaches the client: the position as a datagram, the shape and
    /// the capture state on the control stream.
    #[tokio::test]
    async fn pointer_and_capture_changes_reach_the_client() {
        use vetro_protocol::datagram::{Datagram, decode_datagram};
        let ((_host, _client, mut h), mut c, _rx) = telemetry_pair().await;
        let mut st = moving_bars_stream(Clock::new());
        let shape = vetro_protocol::messages::CursorShape {
            width: 1,
            height: 1,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: vec![1, 2, 3, 4],
        };
        let state = vetro_protocol::messages::CaptureState::SecureDesktop;
        let changes = Changes {
            position: Some((-3, 7, true)),
            shape: Some(shape.clone()),
            state: Some(state),
        };
        send_changes(&mut h, &mut st, changes).await.unwrap();
        for want in [
            ControlMessage::CursorShape(shape),
            ControlMessage::CaptureState(state),
        ] {
            let got = tokio::time::timeout(WAIT, c.control_rx.recv()).await;
            assert_eq!(got.unwrap().unwrap(), Some(want));
        }
        let dgram = tokio::time::timeout(WAIT, c.read_datagram()).await;
        let dgram = dgram.unwrap().unwrap();
        assert_eq!(
            decode_datagram(&dgram).unwrap(),
            Datagram::Cursor(CursorPosition {
                seq: 1,
                x: -3,
                y: 7,
                visible: true
            })
        );
    }

    /// #114, over a real connection: no parity on the cable, rate control's share on Wi-Fi and
    /// after a migration off the cable. A datagram lost without parity costs its frame, and the
    /// client's keyframe request brings a keyframe.
    #[tokio::test]
    async fn usb_frames_have_no_parity_and_a_lost_datagram_is_recovered_by_a_keyframe() {
        use vetro_protocol::datagram::{Datagram, FrameFlags, decode_datagram};
        use vetro_protocol::messages::KeyframeRequest;
        use vetro_protocol::{PushOutcome, Reassembler, ReassemblerConfig};

        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let ((_host, _client, mut h), c, _rx) = telemetry_pair().await;
        let peer = h.peer_ip();
        assert!(peer.is_loopback());
        let mut stream = Some(moving_bars_stream(engine.clock));
        let mut fragmenter = Fragmenter::new();
        let mut reassembler = Reassembler::new(ReassemblerConfig {
            frame_timeout_us: 10_000_000,
            ..ReassemblerConfig::for_refresh(60_000)
        });
        // Sends the next frame and returns its header, whether it completed on the client, and
        // whether it is a keyframe; `lose` drops its first datagram on the way.
        let mut one = async |stream: &mut Option<Stream>, h: &HostSession, lose: bool| {
            let st = stream.as_mut().unwrap();
            let frame = next_frame(Some(&st.pump)).await.unwrap();
            engine.send(h, 0, &mut fragmenter, st, frame, None).unwrap();
            let (mut got, mut complete) = (0, false);
            loop {
                let d = tokio::time::timeout(WAIT, c.read_datagram()).await;
                let d = d.unwrap().unwrap();
                let Ok(Datagram::Video { header, payload }) = decode_datagram(&d) else {
                    panic!("expected a video fragment");
                };
                got += 1;
                if !(lose && got == 1) {
                    let out = reassembler.push(0, &header, payload).unwrap();
                    complete |= matches!(out, PushOutcome::Complete(_));
                }
                if got == header.frag_count {
                    let key = header.flags.contains(FrameFlags::KEYFRAME);
                    break (header, complete, key);
                }
            }
        };

        let other: IpAddr = "10.42.0.129".parse().unwrap();
        for wifi in [None, Some(other)] {
            stream.as_mut().unwrap().usb_peer = wifi;
            let share = stream.as_ref().unwrap().rate.fec_percent();
            let (hd, complete, _) = one(&mut stream, &h, false).await;
            let parity = (hd.data_count() * u16::from(share)).div_ceil(100);
            assert!(parity > 0 && complete);
            assert_eq!(u16::from(hd.fec_parity), parity, "unchanged on Wi-Fi");
            assert!(one(&mut stream, &h, true).await.1, "parity rebuilds it");
        }

        stream.as_mut().unwrap().usb_peer = Some(peer);
        let (hd, complete, _) = one(&mut stream, &h, false).await;
        assert!(hd.frag_count > 1 && complete);
        assert_eq!(hd.fec_parity, 0, "no parity on the cable");
        let (lost, complete, _) = one(&mut stream, &h, true).await;
        assert_eq!((lost.fec_parity, complete), (0, false), "the frame is lost");
        // What the client sends then (vetro-client/tests/session.rs, an incomplete frame).
        let ask = ControlMessage::KeyframeRequest(KeyframeRequest {
            lost_frame_id: lost.frame_id,
        });
        assert!(engine.on_control(&mut h, ask, &mut stream).await.unwrap());
        // The pump may have made one or two frames before the request.
        let mut recovered = false;
        for _ in 0..5 {
            let (hd, complete, key) = one(&mut stream, &h, false).await;
            assert_eq!(hd.fec_parity, 0);
            recovered |= key && complete;
        }
        assert!(recovered, "a whole keyframe follows the request");

        // The client reports that loss: the next frame has parity, and a lost datagram is rebuilt.
        let loss = LinkFeedback {
            loss_permille: 10,
            ..calm()
        };
        let now_us = engine.clock.now_us();
        stream.as_mut().unwrap().on_feedback(&loss, now_us);
        let (hd, complete, _) = one(&mut stream, &h, true).await;
        assert!(hd.fec_parity > 0 && complete, "{hd:?}");
    }

    /// Parity on the cable follows the reports: none without loss, rate control's share from the
    /// first report with loss until `CEILING_US` after the last one, then none again.
    #[tokio::test]
    async fn loss_on_usb_brings_parity_back_until_the_link_was_quiet() {
        let peer: IpAddr = "10.42.0.129".parse().unwrap();
        let mut st = moving_bars_stream(Clock::new());
        st.usb_peer = Some(peer);
        let mut fec_after = |now_us, loss_permille| {
            let fb = LinkFeedback {
                loss_permille,
                ..calm()
            };
            st.on_feedback(&fb, now_us);
            assert_ne!(st.rate.fec_percent(), 0);
            (st.fec_percent(peer), st.rate.fec_percent())
        };
        assert_eq!(fec_after(1_000_000, 0).0, 0, "no loss");
        assert_eq!(fec_after(2_000_000, 80), (16, 16), "rate control's share");
        // Quiet for less than the period, then one more loss: the period starts again.
        assert_eq!(fec_after(2_000_000 + CEILING_US - 1, 0), (5, 5));
        let last = 2_000_000 + CEILING_US;
        assert_eq!(fec_after(last, 1), (5, 5));
        assert_eq!(fec_after(last + CEILING_US - 1, 0), (5, 5), "not before");
        assert_eq!(
            fec_after(last + CEILING_US, 0),
            (0, 5),
            "quiet for long enough"
        );
        assert_eq!(fec_after(last + CEILING_US + 100_000, 1), (5, 5), "again");
    }

    fn calm() -> LinkFeedback {
        LinkFeedback {
            interval_us: 100_000,
            delay_gradient_us: 0,
            loss_permille: 0,
            received_kbps: 1_000,
            frames_lost: 0,
        }
    }

    /// A client session and the host's receiver of its telemetry stream (one report sent to
    /// open it, already taken); the first value keeps both endpoints open.
    async fn telemetry_pair() -> (
        (Host, Client, HostSession),
        vetro_transport::ClientSession,
        Option<MsgReceiver<TelemetryMessage>>,
    ) {
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let client_id = Identity::generate().unwrap();
        let host_id = Identity::generate().unwrap();
        let host = Host::bind(local, &host_id, Some(client_id.fingerprint())).unwrap();
        let client = Client::bind(local, &client_id).unwrap();
        let addr = host.local_addr().unwrap();
        let (h, mut c) = tokio::join!(
            async { host.accept().await.unwrap().establish().await.unwrap() },
            async {
                client
                    .connect(addr, host_id.fingerprint(), None)
                    .await
                    .unwrap()
            },
        );
        c.telemetry_tx
            .send(&TelemetryMessage::LinkFeedback(calm()))
            .await
            .unwrap();
        let streams = h.stream_acceptor();
        let mut rx = loop {
            let accepted = tokio::time::timeout(WAIT, streams.accept()).await.unwrap();
            if let PeerStream::Telemetry(r) = accepted.unwrap() {
                break Some(r);
            }
        };
        tokio::time::timeout(WAIT, next_msg(&mut rx))
            .await
            .unwrap()
            .unwrap();
        ((host, client, h), c, rx)
    }

    /// The drain before `on_silence`: what already arrived is taken without waiting, in order,
    /// then it returns at once; the end of the stream is taken too, and nothing after it.
    #[tokio::test]
    async fn ready_msg_takes_what_arrived_and_never_waits() {
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let client_id = Identity::generate().unwrap();
        let host_id = Identity::generate().unwrap();
        let host = Host::bind(local, &host_id, Some(client_id.fingerprint())).unwrap();
        let client = Client::bind(local, &client_id).unwrap();
        let addr = host.local_addr().unwrap();
        let (h, c) = tokio::join!(
            async { host.accept().await.unwrap().establish().await.unwrap() },
            async {
                client
                    .connect(addr, host_id.fingerprint(), None)
                    .await
                    .unwrap()
            },
        );
        let mut c = c;
        let mut rx = None;
        assert!(ready_msg(&mut rx).is_none(), "no stream yet");

        let streams = h.stream_acceptor();
        c.telemetry_tx.send(&report(1)).await.unwrap();
        while rx.is_none() {
            match tokio::time::timeout(WAIT, streams.accept())
                .await
                .unwrap()
                .unwrap()
            {
                PeerStream::Telemetry(r) => rx = Some(r),
                PeerStream::Input(_) => {}
            }
        }
        for g in 2..=3 {
            c.telemetry_tx.send(&report(g)).await.unwrap();
        }
        c.telemetry_tx.finish().unwrap();
        // Let quinn's driver take the packets in, as it does while the session loop is busy.
        tokio::time::sleep(Duration::from_millis(200)).await;
        for g in 1..=3 {
            assert!(
                matches!(ready_msg(&mut rx), Some(Ok(Some(m))) if m == report(g)),
                "report {g}"
            );
        }
        assert!(
            matches!(ready_msg(&mut rx), Some(Ok(None))),
            "end of stream"
        );
        assert!(rx.is_none() && ready_msg(&mut rx).is_none());
    }

    /// Cost per frame of the drain on an idle telemetry stream (the usual case): `cargo test
    /// --release -p vetro-engine --lib bench -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "micro-benchmark"]
    #[allow(clippy::print_stderr)] // the result is the printout
    async fn bench_ready_msg_idle() {
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let client_id = Identity::generate().unwrap();
        let host_id = Identity::generate().unwrap();
        let host = Host::bind(local, &host_id, Some(client_id.fingerprint())).unwrap();
        let client = Client::bind(local, &client_id).unwrap();
        let addr = host.local_addr().unwrap();
        let (h, mut c) = tokio::join!(
            async { host.accept().await.unwrap().establish().await.unwrap() },
            async {
                client
                    .connect(addr, host_id.fingerprint(), None)
                    .await
                    .unwrap()
            },
        );
        c.telemetry_tx.send(&report(0)).await.unwrap();
        let mut rx = loop {
            if let PeerStream::Telemetry(r) = h.stream_acceptor().accept().await.unwrap() {
                break Some(r);
            }
        };
        assert!(ready_msg(&mut rx).is_some());
        let n = 1_000_000u32;
        let t = std::time::Instant::now();
        for _ in 0..n {
            assert!(std::hint::black_box(ready_msg(&mut rx)).is_none());
        }
        let ns = t.elapsed().as_nanos() as f64 / f64::from(n);
        eprintln!("ready_msg on an idle stream: {ns:.1} ns per call");
    }
}
