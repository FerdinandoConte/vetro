//! Client core against a real `vetro-transport` host over 127.0.0.1, with a mock decoder.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use vetro_client::clock::Clock;
use vetro_client::session::{self, Config, End, Error};
use vetro_client::telemetry::{Stats, StatsSnapshot};
use vetro_client::{Decoder, DecoderError, DecoderEvent, DecoderEvents};
use vetro_protocol::Fragmenter;
use vetro_protocol::datagram::{FrameFlags, FrameInfo};
use vetro_protocol::messages::{
    Bye, ByeReason, ClientFrameTimes, ClockSyncResponse, Configure, ControlMessage, Display,
    HostFrameTimes, InputMessage, LINK_FEEDBACK_INTERVAL_US, PairToken, PointerAction,
    PointerEvent, PointerTool, Profile, TelemetryMessage,
};
use vetro_transport::{
    Client, Error as TransportError, Fingerprint, Host, HostSession, Identity, MsgReceiver,
    PeerStream, close_code,
};

const TIMEOUT: Duration = Duration::from_secs(10);
/// The test host's clock runs this far ahead of the client's.
const HOST_AHEAD_US: u64 = 5_000_000_000;

const DISPLAY: Display = Display {
    width: 2960,
    height: 1848,
    refresh_mhz: 120_000,
    density_dpi: 274,
};

/// Records every access unit; drops the ids in `drop`; reports a codec error on `fail`;
/// reports decode and render at once.
struct MockDecoder {
    frames: mpsc::UnboundedSender<(u32, Vec<u8>)>,
    drop: Vec<u32>,
    fail: Option<u32>,
    events: Option<DecoderEvents>,
}

impl Decoder for MockDecoder {
    fn profiles(&self) -> Vec<Profile> {
        vec![Profile::HevcMain, Profile::H264High]
    }

    fn configure(&mut self, _: &Configure, events: DecoderEvents) -> Result<(), DecoderError> {
        self.events = Some(events);
        Ok(())
    }

    fn decode(&mut self, info: &FrameInfo, data: &[u8]) -> Result<bool, DecoderError> {
        if self.drop.contains(&info.frame_id) {
            return Ok(false);
        }
        self.frames.send((info.frame_id, data.to_vec())).unwrap();
        let ev = self.events.as_ref().unwrap();
        let frame_id = info.frame_id;
        if self.fail == Some(frame_id) {
            ev.send(DecoderEvent::Error(DecoderError {
                what: "mock failure",
                code: -38,
            }));
            return Ok(true);
        }
        ev.send(DecoderEvent::Decoded {
            frame_id,
            at_us: ev.now_us(),
            render_pending: true,
        });
        ev.send(DecoderEvent::Rendered {
            frame_id,
            at_us: ev.now_us(),
        });
        Ok(true)
    }
}

struct Rig {
    host_id: Identity,
    host: Host,
    addr: SocketAddr,
    client: Arc<Client>,
    client_fp: Fingerprint,
    clock: Clock,
}

impl Rig {
    /// A host that already paired the client, unless `paired` is false.
    fn new(paired: bool) -> Self {
        let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let client_id = Identity::generate().unwrap();
        let client_fp = client_id.fingerprint();
        let host_id = Identity::generate().unwrap();
        let pins = paired.then_some(client_fp);
        let host = Host::bind(local, &host_id, pins).unwrap();
        let addr = host.local_addr().unwrap();
        Self {
            host_id,
            host,
            addr,
            client: Arc::new(Client::bind(local, &client_id).unwrap()),
            client_fp,
            clock: Clock::new(),
        }
    }

    fn config(&self, pair_token: Option<PairToken>) -> Config {
        Config {
            host: self.addr,
            host_fingerprint: self.host_id.fingerprint(),
            pair_token,
            reached_before: false,
            display: DISPLAY,
            clock: self.clock,
            input: None,
        }
    }

    fn host_now_us(&self) -> u64 {
        self.clock.now_us() + HOST_AHEAD_US
    }
}

/// A running client session.
struct Running {
    task: JoinHandle<Result<End, Error>>,
    stop: oneshot::Sender<()>,
    frames: mpsc::UnboundedReceiver<(u32, Vec<u8>)>,
    stats: Arc<Stats>,
}

fn start(rig: &Rig, token: Option<PairToken>, drop: Vec<u32>) -> Running {
    spawn(rig, rig.config(token), drop, None, false)
}

/// A session; with `reconnect`, through `session::run_reconnecting`.
fn spawn(rig: &Rig, cfg: Config, drop: Vec<u32>, fail: Option<u32>, reconnect: bool) -> Running {
    let (tx, frames) = mpsc::unbounded_channel();
    let (stop, stop_rx) = oneshot::channel::<()>();
    let stats = Arc::new(Stats::default());
    let (client, st) = (rig.client.clone(), stats.clone());
    let mut dec = MockDecoder {
        frames: tx,
        drop,
        fail,
        events: None,
    };
    let task = tokio::spawn(async move {
        let stop = async {
            let _ = stop_rx.await;
        };
        if reconnect {
            session::run_reconnecting(&client, &cfg, &mut dec, &st, stop).await
        } else {
            session::run(&client, &cfg, &mut dec, &st, stop).await
        }
    });
    Running {
        task,
        stop,
        frames,
        stats,
    }
}

async fn within<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(TIMEOUT, f).await.expect("timed out")
}

/// Accepts the session, checks the client's `Capabilities` and configures a 1 Hz stream (see
/// [`configure`]); waits until the client has taken the `Configure`.
async fn configured(rig: &Rig, run: &Running) -> HostSession {
    configured_at(rig, run, 1_000).await
}

/// [`configured`] at `refresh_mhz`.
async fn configured_at(rig: &Rig, run: &Running, refresh_mhz: u32) -> HostSession {
    let mut h = within(async { rig.host.accept().await.unwrap().establish().await })
        .await
        .unwrap();
    assert_eq!(h.peer, rig.client_fp);
    match within(h.control_rx.recv()).await.unwrap() {
        Some(ControlMessage::Capabilities(c)) => {
            assert_eq!(c.display, Some(DISPLAY));
            let profiles: Vec<_> = c.codecs.iter().map(|c| c.profile).collect();
            assert_eq!(profiles, [Profile::HevcMain, Profile::H264High]);
            assert!(c.codecs.iter().all(|c| c.max_width == DISPLAY.width));
        }
        other => panic!("expected Capabilities, got {other:?}"),
    }
    configure_at(&mut h, refresh_mhz).await;
    within(async {
        while !run.stats.snapshot().streaming {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    h
}

/// 1 Hz: the client drops a frame that got no new fragment for one frame interval. Host and
/// client share this test's thread, so the host's sending work for the next frames runs between
/// two fragments of one frame; at 240 Hz (4.2 ms) a debug build expired frames in most runs (#60,
/// before #77 stopped counting client stalls). No test here is about that deadline; the
/// reassembler's own tests are.
async fn configure(h: &mut HostSession) {
    configure_at(h, 1_000).await;
}

async fn configure_at(h: &mut HostSession, refresh_mhz: u32) {
    let c = Configure {
        profile: Profile::HevcMain,
        width: DISPLAY.width,
        height: DISPLAY.height,
        refresh_mhz,
        bitrate_kbps: 20_000,
    };
    h.control_tx
        .send(&ControlMessage::Configure(c))
        .await
        .unwrap();
}

/// Distinct, id-dependent content and size (a few fragments each).
fn frame_bytes(id: u32) -> Vec<u8> {
    let len = 200 + (id as usize * 997) % 6_000;
    (0..len)
        .map(|i| (i as u32 ^ id.wrapping_mul(31)) as u8)
        .collect()
}

/// Sends frame `id`; the ids in `KEYFRAMES` are flagged as keyframes (each test stream starts
/// with one, or the client asks for one).
fn send(h: &HostSession, frag: &mut Fragmenter, id: u32, fec_percent: u8) {
    const KEYFRAMES: [u32; 3] = [0, 10, 100];
    let info = FrameInfo {
        frame_id: id,
        flags: if KEYFRAMES.contains(&id) {
            FrameFlags::KEYFRAME
        } else {
            FrameFlags::empty()
        },
        capture_ts_us: u64::from(id),
    };
    h.send_frame(frag, info, &frame_bytes(id), fec_percent)
        .unwrap();
}

async fn expect_frames(run: &mut Running, ids: impl IntoIterator<Item = u32>) {
    for want in ids {
        let (id, data) = within(run.frames.recv()).await.unwrap();
        assert_eq!(id, want, "frames arrive in order");
        assert_eq!(data, frame_bytes(id));
    }
}

/// The next `KeyframeRequest`, answering clock probes on the way.
async fn keyframe_request(rig: &Rig, h: &mut HostSession) -> u32 {
    within(async {
        loop {
            match h.control_rx.recv().await.unwrap() {
                Some(ControlMessage::KeyframeRequest(k)) => return k.lost_frame_id,
                Some(ControlMessage::ClockSyncRequest(r)) => {
                    answer(rig, h, r.seq, r.client_send_us).await
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    })
    .await
}

async fn answer(rig: &Rig, h: &mut HostSession, seq: u32, client_send_us: u64) {
    let host_recv_us = rig.host_now_us();
    let resp = ClockSyncResponse {
        seq,
        client_send_us,
        host_recv_us,
        host_send_us: rig.host_now_us(),
    };
    h.control_tx
        .send(&ControlMessage::ClockSyncResponse(resp))
        .await
        .unwrap();
}

#[tokio::test]
async fn frames_arrive_in_order_with_telemetry_and_clock_sync_then_stop() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;

    // One burst of FRAMES frames, several times the client's 16 in-flight telemetry slots: a
    // session loop that leaves decoder events waiting behind datagrams loses records here.
    const FRAMES: u32 = 60;
    let mut frag = Fragmenter::new();
    for id in 0..FRAMES {
        send(&h, &mut frag, id, 20);
    }
    expect_frames(&mut run, 0..FRAMES).await;

    // Clock sync: the first probe goes out at once; the estimate is within RTT/2.
    within(async {
        while run.stats.snapshot().clock.is_none() {
            match h.control_rx.recv().await.unwrap() {
                Some(ControlMessage::ClockSyncRequest(r)) => {
                    answer(&rig, &mut h, r.seq, r.client_send_us).await;
                }
                other => panic!("unexpected {other:?}"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let clock = run.stats.snapshot().clock.unwrap();
    let err = clock.offset_us.abs_diff(HOST_AHEAD_US as i64);
    assert!(err <= clock.rtt_us / 2 + 1, "{clock:?}");

    // Telemetry: one ClientFrameTimes per frame, in order, stage times monotonic.
    let mut telemetry = client_telemetry(&mut h).await;
    // The accepted clock samples (protocol minor 1) and link reports are interleaved with the
    // frame records.
    let mut samples = Vec::new();
    let mut next_frame = async || loop {
        match within(telemetry.recv()).await.unwrap() {
            Some(TelemetryMessage::ClientFrame(t)) => return t,
            Some(TelemetryMessage::ClockSample(s)) => samples.push(s),
            Some(_) => {}
            None => panic!("telemetry stream ended"),
        }
    };
    for want in 0..FRAMES {
        let t = next_frame().await;
        let ClientFrameTimes {
            frame_id,
            received_us,
            decode_in_us,
            decode_out_us,
            rendered_us,
            fec_recovered,
        } = t;
        assert_eq!(frame_id, want);
        assert!(received_us <= decode_in_us && decode_in_us <= decode_out_us);
        assert!(decode_out_us <= rendered_us && rendered_us > 0);
        assert_eq!(fec_recovered, 0);
    }
    while samples.is_empty() {
        match within(telemetry.recv()).await.unwrap() {
            Some(TelemetryMessage::ClockSample(s)) => samples.push(s),
            Some(_) => {}
            None => panic!("telemetry stream ended"),
        }
    }
    // Every sample the estimate can come from was reported, with the RTT/2 bound.
    assert!(
        samples
            .iter()
            .any(|s| s.offset_us == clock.offset_us && s.rtt_us == clock.rtt_us)
    );
    for s in &samples {
        assert!(
            s.offset_us.abs_diff(HOST_AHEAD_US as i64) <= s.rtt_us / 2 + 1,
            "{s:?}"
        );
    }

    let s = run.stats.snapshot();
    let n = u64::from(FRAMES);
    assert_eq!((s.frames_complete, s.frames_decoded), (n, n));
    assert_eq!(
        (s.frames_lost, s.keyframe_requests, s.bad_datagrams),
        (0, 0, 0)
    );

    run.stop.send(()).unwrap();
    assert_eq!(within(run.task).await.unwrap().unwrap(), End::Stopped);
    assert_eq!(close_code_of(h.closed().await), Some(close_code::NORMAL));
}

#[tokio::test]
async fn touches_reach_the_host_in_order_and_stale_ones_do_not() {
    let rig = Rig::new(true);
    let (mut input, rx) = vetro_client::input::channel();
    let touch = |ts, action| PointerEvent {
        client_ts_us: ts,
        pointer_id: 4,
        tool: PointerTool::Finger,
        action,
        x: 1,
        y: 2,
        pressure: 0,
        tilt_x: 0,
        tilt_y: 0,
        rotation_deg: 0,
        buttons: 0,
    };
    // Before the connection: stale by the time it exists.
    input.send(touch(1, PointerAction::Down));
    let cfg = Config {
        input: Some(rx),
        ..rig.config(None)
    };
    let run = spawn(&rig, cfg, vec![], None, false);
    let h = configured(&rig, &run).await;
    input.send(touch(10, PointerAction::Down));
    input.send(touch(11, PointerAction::Move));
    input.send(touch(12, PointerAction::Up));
    let mut rx = loop {
        if let PeerStream::Input(rx) = within(h.accept_stream()).await.unwrap() {
            break rx;
        }
    };
    let mut got = Vec::new();
    while got.len() < 3 {
        let Some(InputMessage::Batch(b)) = within(rx.recv()).await.unwrap() else {
            panic!("input stream ended");
        };
        got.extend(b.into_iter().map(|e| (e.client_ts_us, e.action)));
    }
    use PointerAction::*;
    assert_eq!(got, [(10, Down), (11, Move), (12, Up)]);
    run.stop.send(()).unwrap();
    assert_eq!(within(run.task).await.unwrap().unwrap(), End::Stopped);
}

/// The client's telemetry stream (input comes first, section 7.1).
async fn client_telemetry(h: &mut HostSession) -> MsgReceiver<TelemetryMessage> {
    for _ in 0..2 {
        if let PeerStream::Telemetry(rx) = within(h.accept_stream()).await.unwrap() {
            return rx;
        }
    }
    panic!("no client telemetry stream");
}

#[tokio::test]
async fn the_telemetry_drop_count_is_reported_from_the_start() {
    let rig = Rig::new(true);
    let run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    let mut telemetry = client_telemetry(&mut h).await;
    // Protocol minor 3 (ADR-0018): a count of 0 tells the harness "no drops", not "no counter".
    let d = within(async {
        loop {
            match telemetry.recv().await.unwrap() {
                Some(TelemetryMessage::Drops(d)) => return d,
                Some(_) => {}
                None => panic!("telemetry stream ended"),
            }
        }
    })
    .await;
    assert_eq!(d.dropped, 0);
    run.stop.send(()).unwrap();
    assert_eq!(within(run.task).await.unwrap().unwrap(), End::Stopped);
}

#[tokio::test]
async fn link_feedback_is_sent_every_interval_with_the_received_rate() {
    // The first FEC frame builds reed-solomon-simd's tables: over 100 ms in a debug build, on
    // the thread the client's report timer shares, which skewed the report intervals (#60).
    let info = FrameInfo {
        frame_id: 0,
        flags: FrameFlags::KEYFRAME,
        capture_ts_us: 0,
    };
    let mut warm = Fragmenter::new();
    let datagrams = warm.fragment(info, &frame_bytes(0), 1_200, 20).unwrap();
    assert!(datagrams.len() > 1);
    let rig = Rig::new(true);
    let run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    let mut telemetry = client_telemetry(&mut h).await;
    // About 3 kB every 10 ms (2.5 Mbit/s) for 400 ms.
    let mut frag = Fragmenter::new();
    for id in 0..40 {
        send(&h, &mut frag, id, 20);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut reports = Vec::new();
    within(async {
        while reports.len() < 3 {
            if let Some(TelemetryMessage::LinkFeedback(f)) = telemetry.recv().await.unwrap() {
                reports.push(f);
            }
        }
    })
    .await;
    // Every LINK_FEEDBACK_INTERVAL_US, give or take the OS timer.
    for f in &reports {
        let i = f.interval_us;
        assert!(
            (LINK_FEEDBACK_INTERVAL_US / 2..=2 * LINK_FEEDBACK_INTERVAL_US).contains(&i),
            "{f:?}"
        );
        assert!(f.loss_permille < 100 && f.frames_lost == 0, "{f:?}");
    }
    assert!(reports.iter().any(|f| f.received_kbps > 500), "{reports:?}");
}

#[tokio::test]
async fn a_code_4_close_is_a_host_error() {
    // The host gave up (its encoder kept failing): its own end state, not a generic failure.
    let rig = Rig::new(true);
    let run = start(&rig, None, vec![]);
    let h = configured(&rig, &run).await;
    h.close(close_code::HOST_ERROR);
    assert!(matches!(
        within(run.task).await.unwrap(),
        Err(Error::HostError)
    ));
}

async fn reconnecting(stats: &Stats, want: bool) {
    within(async {
        while stats.snapshot().reconnecting != want {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn after_a_host_error_the_client_reconnects_by_itself() {
    let rig = Rig::new(true);
    let run = spawn(&rig, rig.config(None), vec![], None, true);
    let h = configured(&rig, &run).await;
    let t = std::time::Instant::now();
    h.close(close_code::HOST_ERROR);
    reconnecting(&run.stats, true).await;
    // A new session after the first back-off; it reads as streaming again once configured.
    let h = configured(&rig, &run).await;
    assert!(
        t.elapsed() >= session::Reconnect::FIRST_WAIT,
        "{:?}",
        t.elapsed()
    );
    reconnecting(&run.stats, false).await;
    assert!(run.stats.snapshot().streaming);
    // `stop` still ends it, also from a back-off wait.
    h.close(close_code::HOST_ERROR);
    reconnecting(&run.stats, true).await;
    run.stop.send(()).unwrap();
    assert_eq!(within(run.task).await.unwrap().unwrap(), End::Stopped);
}

#[tokio::test]
async fn retries_that_fail_before_configure_use_up_the_back_off_then_end_as_a_host_error() {
    // The GPU reset that made the host close with code 4 is still going on: every retry gets
    // as far as `Capabilities` and is closed again, by an older engine with code 1 (its encoder
    // did not open) or by this one with code 4. All 5 attempts are used, then the host error.
    let rig = Rig::new(true);
    let run = spawn(&rig, rig.config(None), vec![], None, true);
    let h = configured(&rig, &run).await;
    let t = std::time::Instant::now();
    h.close(close_code::HOST_ERROR);
    for attempt in 0..session::Reconnect::ATTEMPTS {
        let mut h = within(async { rig.host.accept().await.unwrap().establish().await })
            .await
            .unwrap();
        assert!(matches!(
            within(h.control_rx.recv()).await.unwrap(),
            Some(ControlMessage::Capabilities(_))
        ));
        let code = if attempt % 2 == 0 {
            close_code::PROTOCOL_ERROR
        } else {
            close_code::HOST_ERROR
        };
        h.close(code);
    }
    assert!(matches!(
        within(run.task).await.unwrap(),
        Err(Error::HostError)
    ));
    // Waits of 0.5, 1, 2, 4 and 8 s before the 5 retries; after the last one it gives up.
    assert!(
        t.elapsed() >= Duration::from_millis(15_500),
        "{:?}",
        t.elapsed()
    );
}

/// The host closes the first session with `code` once the client's `Capabilities` arrived, as
/// the engine does when the virtual monitor cannot be made; then it accepts nothing more. The
/// client's result, and how long it took.
async fn closed_at_setup(code: u32) -> (Result<End, Error>, Duration) {
    let rig = Rig::new(true);
    let run = spawn(&rig, rig.config(None), vec![], None, true);
    let mut h = within(async { rig.host.accept().await.unwrap().establish().await })
        .await
        .unwrap();
    assert!(matches!(
        within(h.control_rx.recv()).await.unwrap(),
        Some(ControlMessage::Capabilities(_))
    ));
    let t = std::time::Instant::now();
    h.close(code);
    let r = within(run.task).await.unwrap();
    assert!(!run.stats.snapshot().reconnecting, "{r:?}");
    (r, t.elapsed())
}

#[tokio::test]
async fn a_code_5_close_ends_at_once_without_a_retry() {
    // The PC's virtual display driver is missing or lacks the mode (#88): retrying cannot help.
    let (r, took) = closed_at_setup(close_code::HOST_SETUP).await;
    assert!(matches!(r, Err(Error::HostSetup)), "{r:?}");
    assert!(took < session::Reconnect::FIRST_WAIT, "{took:?}");
}

#[tokio::test]
async fn a_code_5_close_during_the_retries_ends_them() {
    // Code 4, then the retry finds the driver gone: no more attempts.
    let r = closed_at_the_first_retry(close_code::HOST_SETUP).await;
    assert!(matches!(r, Err(Error::HostSetup)), "{r:?}");
}

#[tokio::test]
async fn another_version_during_the_retries_ends_them() {
    // Code 4, then the engine is replaced by one of another version (#176): not 5 retries and a
    // host error, but the failed connection it is.
    let r = closed_at_the_first_retry(close_code::VERSION_MISMATCH).await;
    assert!(
        matches!(&r, Err(Error::Transport(e)) if e.is_version_mismatch()),
        "{r:?}"
    );
}

/// The host closes a running session with code 4 and the first retry with `code`; then it
/// accepts nothing more. The client's result.
async fn closed_at_the_first_retry(code: u32) -> Result<End, Error> {
    let rig = Rig::new(true);
    let run = spawn(&rig, rig.config(None), vec![], None, true);
    let h = configured(&rig, &run).await;
    h.close(close_code::HOST_ERROR);
    let mut h = within(async { rig.host.accept().await.unwrap().establish().await })
        .await
        .unwrap();
    assert!(matches!(
        within(h.control_rx.recv()).await.unwrap(),
        Some(ControlMessage::Capabilities(_))
    ));
    h.close(code);
    within(run.task).await.unwrap()
}

#[tokio::test]
async fn an_unknown_close_code_ends_cleanly_without_a_retry() {
    // What a client built before code 5 sees from a newer host (any code it does not know): a
    // plain connection end, reported as "failed", with no reconnect.
    let (r, took) = closed_at_setup(close_code::HOST_SETUP + 1).await;
    assert!(
        matches!(
            &r,
            Err(Error::Transport(TransportError::Connection(
                quinn::ConnectionError::ApplicationClosed(_)
            )))
        ),
        "{r:?}"
    );
    assert!(took < session::Reconnect::FIRST_WAIT, "{took:?}");
}

#[tokio::test]
async fn a_device_unpaired_during_the_back_off_stops_at_the_first_retry() {
    // The owner unpairs the tablet, then the host fails: the retry's handshake is refused, and
    // that ends it at once as a failed connection, not after 5 retries as a host error.
    let rig = Rig::new(true);
    let run = spawn(&rig, rig.config(None), vec![], None, true);
    let h = configured(&rig, &run).await;
    assert!(rig.host.unpair(&rig.client_fp));
    let t = std::time::Instant::now();
    h.close(close_code::HOST_ERROR);
    // The host keeps accepting, as the engine does, and refuses the unpaired device.
    let accept = async {
        while let Some(c) = rig.host.accept().await {
            let _ = c.establish().await;
        }
        std::future::pending().await
    };
    let r = tokio::select! {
        r = within(run.task) => r.unwrap(),
        () = accept => unreachable!(),
    };
    assert!(
        matches!(r, Err(Error::Transport(TransportError::Handshake(_)))),
        "{r:?}"
    );
    // One back-off wait (0.5 s), not the second (1 s more).
    let first = session::Reconnect::FIRST_WAIT;
    assert!(
        (first..first + Duration::from_secs(1)).contains(&t.elapsed()),
        "{:?}",
        t.elapsed()
    );
    assert!(run.stats.snapshot().reconnecting);
}

#[tokio::test]
async fn a_lost_frame_is_requested_as_a_keyframe_with_its_id() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;

    let mut frag = Fragmenter::new();
    for id in (0..10).filter(|&id| id != 5) {
        send(&h, &mut frag, id, 0);
    }
    expect_frames(&mut run, [0, 1, 2, 3, 4, 6, 7, 8, 9]).await;
    assert_eq!(keyframe_request(&rig, &mut h).await, 5);
    let s = run.stats.snapshot();
    assert_eq!((s.frames_lost, s.keyframe_requests), (1, 1));
}

/// A UDP relay to `host` that holds each packet for `delay_ms`, in order, both ways. Its threads
/// end with the process.
fn slow_link(host: SocketAddr, delay_ms: Arc<AtomicU64>) -> SocketAddr {
    let front = UdpSocket::bind("127.0.0.1:0").unwrap();
    let back = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = front.local_addr().unwrap();
    let client = Arc::new(Mutex::new(None));
    for up in [true, false] {
        let (from, to) = if up { (&front, &back) } else { (&back, &front) };
        let (from, to) = (from.try_clone().unwrap(), to.try_clone().unwrap());
        let (tx, rx) = std::sync::mpsc::channel::<(Instant, Vec<u8>)>();
        let (seen, dest, delay_ms) = (client.clone(), client.clone(), delay_ms.clone());
        std::thread::spawn(move || {
            let mut buf = vec![0; 65_536];
            loop {
                // Windows reports a closed peer port as an error on the next receive.
                if let Ok((n, peer)) = from.recv_from(&mut buf) {
                    if up {
                        *seen.lock().unwrap() = Some(peer);
                    }
                    let _ = tx.send((Instant::now(), buf[..n].to_vec()));
                }
            }
        });
        std::thread::spawn(move || {
            for (at, packet) in rx {
                let due = at + Duration::from_millis(delay_ms.load(Relaxed));
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                let dest = if up {
                    Some(host)
                } else {
                    *dest.lock().unwrap()
                };
                if let Some(dest) = dest {
                    let _ = to.send_to(&packet, dest);
                }
            }
        });
    }
    addr
}

/// #174: the link was slow and no longer is, so the RTT estimate is still far too high when the
/// keyframe that answers a request is lost. Nothing else is lost, so only the client's memory of
/// that loss can bring another request.
#[tokio::test]
async fn a_lost_answer_is_asked_for_again_when_the_rtt_estimate_is_too_high() {
    let rig = Rig::new(true);
    let delay_ms = Arc::new(AtomicU64::new(150));
    let cfg = Config {
        host: slow_link(rig.addr, delay_ms.clone()),
        ..rig.config(None)
    };
    let mut run = spawn(&rig, cfg, vec![], None, false);
    let mut h = configured_at(&rig, &run, 120_000).await;
    delay_ms.store(0, Relaxed);

    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 0, 0);
    send(&h, &mut frag, 9, 0);
    expect_frames(&mut run, [0, 9]).await;
    assert_eq!(keyframe_request(&rig, &mut h).await, 8);
    // Keyframe 10, the answer, never arrives.
    send(&h, &mut frag, 11, 0);
    expect_frames(&mut run, [11]).await;
    assert_eq!(keyframe_request(&rig, &mut h).await, 10);
}

#[tokio::test]
async fn a_frame_left_incomplete_by_a_stalled_stream_expires_and_is_requested() {
    // Nothing arrives after the incomplete frame, so no push expires it: only the client's
    // frame-interval timer (1 s at 1 Hz) can.
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 0, 0);
    expect_frames(&mut run, [0]).await;
    let info = FrameInfo {
        frame_id: 1,
        flags: FrameFlags::empty(),
        capture_ts_us: 1,
    };
    let max = h.max_datagram_size().unwrap();
    let datagrams: Vec<Vec<u8>> = frag
        .fragment(info, &[1; 20_000], max, 0)
        .unwrap()
        .map(<[u8]>::to_vec)
        .collect();
    assert!(datagrams.len() > 1);
    for d in &datagrams[1..] {
        h.send_raw_datagram(d).unwrap();
    }
    assert_eq!(keyframe_request(&rig, &mut h).await, 1);
    let s = run.stats.snapshot();
    assert_eq!((s.frames_lost, s.keyframe_requests), (1, 1));
}

#[tokio::test]
async fn a_frame_the_decoder_had_no_room_for_is_requested_as_a_keyframe() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![3]);
    let mut h = configured(&rig, &run).await;

    let mut frag = Fragmenter::new();
    for id in 0..6 {
        send(&h, &mut frag, id, 0);
    }
    expect_frames(&mut run, [0, 1, 2, 4, 5]).await;
    assert_eq!(keyframe_request(&rig, &mut h).await, 3);
    assert_eq!(run.stats.snapshot().decoder_drops, 1);
}

#[tokio::test]
async fn frames_older_than_the_newest_are_ignored() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let h = configured(&rig, &run).await;

    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 100, 0);
    expect_frames(&mut run, [100]).await;
    // 90 frames older than the newest: late, however far back (ADR-0019), never a restart.
    send(&h, &mut frag, 10, 0);
    send(&h, &mut frag, 11, 0);
    send(&h, &mut frag, 101, 0);
    expect_frames(&mut run, [101]).await;
    let s = run.stats.snapshot();
    assert_eq!((s.frames_lost, s.keyframe_requests), (0, 0));
}

#[tokio::test]
async fn a_bogus_far_ahead_frame_id_does_not_freeze_the_stream() {
    // 20 Hz: the reassembler's watchdog (64 intervals) fires after about 3.2 s.
    const INTERVAL: Duration = Duration::from_millis(50);
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = configured_at(&rig, &run, 20_000).await;

    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 100, 0);
    expect_frames(&mut run, [100]).await;
    // One fragment of a frame 100 000 ids ahead (against ADR-0019): when it expires, live
    // frames look late until the watchdog starts over.
    let bogus = FrameInfo {
        frame_id: 100_100,
        flags: FrameFlags::empty(),
        capture_ts_us: 1,
    };
    let max = h.max_datagram_size().unwrap();
    let first = frag
        .fragment(bogus, &[1; 20_000], max, 0)
        .unwrap()
        .map(<[u8]>::to_vec)
        .next()
        .unwrap();
    h.send_raw_datagram(&first).unwrap();
    let mut id = 100;
    let mut last = 100;
    let recovered = within(async {
        loop {
            id += 1;
            send(&h, &mut frag, id, 0);
            tokio::time::sleep(INTERVAL).await;
            while let Ok((got, _)) = run.frames.try_recv() {
                if got > last + 1 {
                    return got;
                }
                last = got;
            }
        }
    })
    .await;
    assert!(
        recovered > 102,
        "no freeze: the watchdog case was not reached"
    );
    // One request when the bogus frame was dropped, one for the frame before the first through.
    assert_eq!(keyframe_request(&rig, &mut h).await, 100_100);
    assert_eq!(keyframe_request(&rig, &mut h).await, recovered - 1);
    // Frames flow again.
    for next in recovered + 1..recovered + 4 {
        send(&h, &mut frag, next, 0);
    }
    expect_frames(&mut run, recovered + 1..recovered + 4).await;
}

#[tokio::test]
async fn a_frame_before_configure_is_requested_once_configured() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = within(async { rig.host.accept().await.unwrap().establish().await })
        .await
        .unwrap();
    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 0, 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Capabilities first, then Configure.
    assert!(matches!(
        within(h.control_rx.recv()).await.unwrap(),
        Some(ControlMessage::Capabilities(_))
    ));
    configure(&mut h).await;
    assert_eq!(keyframe_request(&rig, &mut h).await, 0);
    send(&h, &mut frag, 1, 0);
    expect_frames(&mut run, [1]).await;
}

#[tokio::test]
async fn a_wrong_token_is_a_failed_pairing() {
    let rig = Rig::new(false);
    let _live = rig.host.start_pairing().unwrap();
    let run = start(&rig, Some(PairToken([7; 16])), vec![]);
    let host = within(async { rig.host.accept().await.unwrap().establish().await }).await;
    assert!(matches!(host, Err(TransportError::NotPaired)));
    assert!(matches!(
        within(run.task).await.unwrap(),
        Err(Error::NotPaired)
    ));
}

#[tokio::test]
async fn a_code_2_close_right_after_connect_is_a_failed_pairing() {
    // What a client sees when another device redeemed the token while its setup ran: connect
    // returns Ok, then the host closes with code 2.
    let rig = Rig::new(false);
    let token = rig.host.start_pairing().unwrap();
    let run = start(&rig, Some(token), vec![]);
    let h = within(async { rig.host.accept().await.unwrap().establish().await })
        .await
        .unwrap();
    h.close(close_code::NOT_PAIRED);
    assert!(matches!(
        within(run.task).await.unwrap(),
        Err(Error::NotPaired)
    ));
    assert!(!run.stats.snapshot().streaming);
}

#[tokio::test]
async fn a_pairing_is_kept_when_the_host_is_not_ready_to_stream() {
    // The host redeems the token, then its virtual monitor (code 5) or its encoder (code 4) is
    // not there (#194): no `Configure`, but both sides are paired.
    for code in [close_code::HOST_SETUP, close_code::HOST_ERROR] {
        let rig = Rig::new(false);
        let token = rig.host.start_pairing().unwrap();
        let run = spawn(&rig, rig.config(Some(token)), vec![], None, true);
        let h = within(async { rig.host.accept().await.unwrap().establish().await })
            .await
            .unwrap();
        assert_eq!(rig.host.paired(), [rig.client_fp]);
        h.close(code);
        within(async {
            while !run.stats.snapshot().paired() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        assert!(!run.stats.snapshot().streaming);
    }
}

#[tokio::test]
async fn a_host_that_did_not_take_the_token_is_never_paired() {
    // The pinned host refuses the token, or closes without a word on it.
    for (right_token, code) in [
        (false, None),
        (true, Some(close_code::NOT_PAIRED)),
        (true, Some(close_code::NORMAL)),
    ] {
        let rig = Rig::new(false);
        let live = rig.host.start_pairing().unwrap();
        let token = if right_token {
            live
        } else {
            PairToken([7; 16])
        };
        let run = spawn(&rig, rig.config(Some(token)), vec![], None, true);
        let h = within(async { rig.host.accept().await.unwrap().establish().await }).await;
        if let Some(code) = code {
            h.unwrap().close(code);
        }
        assert!(within(run.task).await.unwrap().is_err());
        assert!(!run.stats.snapshot().paired(), "{code:?}");
    }

    // Another PC at that address: its certificate is not the pinned one.
    let rig = Rig::new(false);
    let token = rig.host.start_pairing().unwrap();
    let cfg = Config {
        host_fingerprint: Fingerprint([7; 32]),
        ..rig.config(Some(token))
    };
    let run = spawn(&rig, cfg, vec![], None, true);
    let host = within(async { rig.host.accept().await.unwrap().establish().await }).await;
    assert!(host.is_err());
    assert!(matches!(
        within(run.task).await.unwrap(),
        Err(Error::Transport(TransportError::Handshake(_)))
    ));
    assert!(!run.stats.snapshot().paired());
}

#[tokio::test]
async fn a_host_reached_before_is_retried_from_the_first_attempt() {
    // The tablet's screen went off and on while the PC sleeps (#194): a new session, and nobody
    // answers. Only a host that never answered ends as a failed connection.
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let rig = Rig::new(true);
    let start = |reached_before| {
        let cfg = Config {
            host: silent.local_addr().unwrap(),
            reached_before,
            ..rig.config(None)
        };
        spawn(&rig, cfg, vec![], None, true)
    };
    let (again, first) = (start(true), start(false));
    assert!(matches!(
        within(first.task).await.unwrap(),
        Err(Error::Transport(TransportError::Timeout))
    ));
    reconnecting(&again.stats, true).await;
    let s = again.stats.snapshot();
    assert!(s.network_lost && !s.paired(), "{s:?}");
    // Leaving the screen still ends it.
    again.stop.send(()).unwrap();
    assert_eq!(within(again.task).await.unwrap().unwrap(), End::Stopped);
}

/// The application close code the client used, as the host sees it.
fn close_code_of(e: TransportError) -> Option<u32> {
    match e {
        TransportError::Connection(quinn::ConnectionError::ApplicationClosed(c)) => {
            u32::try_from(c.error_code.into_inner()).ok()
        }
        _ => None,
    }
}

#[tokio::test]
async fn stop_while_connecting_returns_at_once() {
    // A UDP socket that never answers: connect would wait the full setup timeout (5 s).
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let rig = Rig::new(true);
    let cfg = Config {
        host: silent.local_addr().unwrap(),
        ..rig.config(None)
    };
    let run = spawn(&rig, cfg, vec![], None, false);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let asked = std::time::Instant::now();
    run.stop.send(()).unwrap();
    assert_eq!(within(run.task).await.unwrap().unwrap(), End::Stopped);
    // The bound is loose for slow CI runners; without the fix this takes 5 s.
    assert!(
        asked.elapsed() < Duration::from_millis(500),
        "{:?}",
        asked.elapsed()
    );
}

#[tokio::test]
async fn a_host_bye_ends_the_session() {
    let rig = Rig::new(true);
    let run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    let bye = Bye {
        reason: ByeReason::NoCommonCodec,
    };
    h.control_tx.send(&ControlMessage::Bye(bye)).await.unwrap();
    assert_eq!(
        within(run.task).await.unwrap().unwrap(),
        End::Bye(ByeReason::NoCommonCodec)
    );
}

#[tokio::test]
async fn a_codec_error_ends_the_session() {
    let rig = Rig::new(true);
    let run = spawn(&rig, rig.config(None), vec![], Some(1), false);
    let h = configured(&rig, &run).await;
    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 0, 0);
    send(&h, &mut frag, 1, 0);
    match within(run.task).await.unwrap() {
        Err(Error::Decoder(e)) => assert_eq!(e.code, -38),
        other => panic!("expected a decoder error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_host_ending_the_control_stream_is_a_protocol_error_closed_with_code_1() {
    let rig = Rig::new(true);
    let run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    h.control_tx.finish().unwrap();
    assert!(matches!(
        within(run.task).await.unwrap(),
        Err(Error::Protocol(_))
    ));
    assert_eq!(
        close_code_of(within(h.closed()).await),
        Some(close_code::PROTOCOL_ERROR)
    );
}

#[tokio::test]
async fn a_stream_that_does_not_start_with_a_keyframe_requests_one() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    let mut frag = Fragmenter::new();
    // The keyframe (4) was lost entirely and never counted: nothing came before it.
    send(&h, &mut frag, 5, 0);
    expect_frames(&mut run, [5]).await;
    assert_eq!(keyframe_request(&rig, &mut h).await, 4);
}

/// A session with any decoder; its `frames` stay empty. As in the app it has a thread and a runtime
/// of its own, so a decoder that blocks does not block the test.
fn spawn_decoder(rig: &Rig, mut dec: impl Decoder + 'static) -> Running {
    let (stop, stop_rx) = oneshot::channel::<()>();
    let stats = Arc::new(Stats::default());
    let (client, cfg, st) = (rig.client.clone(), rig.config(None), stats.clone());
    let task = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let stop = async {
                let _ = stop_rx.await;
            };
            session::run(&client, &cfg, &mut dec, &st, stop).await
        })
    });
    Running {
        task,
        stop,
        frames: mpsc::unbounded_channel().1,
        stats,
    }
}

async fn until(stats: &Stats, ready: impl Fn(&StatsSnapshot) -> bool) {
    within(async {
        while !ready(&stats.snapshot()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// Takes every access unit and never puts a frame out, like a codec that hangs (#91). When it is
/// configured again, the codec it replaces reports a frame and an error, as a teardown may.
struct SilentDecoder {
    events: Option<DecoderEvents>,
    configured: mpsc::UnboundedSender<()>,
}

impl SilentDecoder {
    fn new() -> (Self, mpsc::UnboundedReceiver<()>) {
        let (configured, rx) = mpsc::unbounded_channel();
        let events = None;
        (Self { events, configured }, rx)
    }
}

impl Decoder for SilentDecoder {
    fn profiles(&self) -> Vec<Profile> {
        vec![Profile::HevcMain, Profile::H264High]
    }

    fn configure(&mut self, _: &Configure, events: DecoderEvents) -> Result<(), DecoderError> {
        if let Some(old) = self.events.replace(events) {
            old.send(DecoderEvent::Decoded {
                frame_id: 0,
                at_us: old.now_us(),
                render_pending: false,
            });
            old.send(DecoderEvent::Error(DecoderError {
                what: "replaced codec",
                code: -1,
            }));
        }
        let _ = self.configured.send(());
        Ok(())
    }

    fn decode(&mut self, _: &FrameInfo, _: &[u8]) -> Result<bool, DecoderError> {
        Ok(true)
    }
}

#[tokio::test]
async fn a_decoder_that_puts_nothing_out_is_a_stall_and_an_idle_stream_is_not() {
    let rig = Rig::new(true);
    let (dec, _) = SilentDecoder::new();
    let run = spawn_decoder(&rig, dec);
    let h = configured(&rig, &run).await;

    // No frames, as with a still picture: the loop keeps giving signs of life.
    let first = run.stats.snapshot().alive_us;
    until(&run.stats, |s| s.alive_us != first).await;
    assert!(!run.stats.snapshot().stalled(rig.clock.now_us()));

    // A few frames, then a still picture.
    let mut frag = Fragmenter::new();
    for id in 0..30 {
        send(&h, &mut frag, id, 0);
    }
    until(&run.stats, |s| s.frames_complete == 30).await;
    assert!(!run.stats.snapshot().stalled(rig.clock.now_us()));
    until(&run.stats, |s| s.stalled(rig.clock.now_us())).await;
    let alive_us = run.stats.snapshot().alive_us;
    assert!(rig.clock.now_us() - alive_us < StatsSnapshot::STALL_US);

    run.stop.send(()).unwrap();
    assert!(matches!(within(run.task).await.unwrap(), Ok(End::Stopped)));
}

#[tokio::test]
async fn what_a_replaced_codec_reports_does_not_reach_the_new_stream() {
    let rig = Rig::new(true);
    let (dec, mut dec_configured) = SilentDecoder::new();
    let run = spawn_decoder(&rig, dec);
    let mut h = configured(&rig, &run).await;
    within(dec_configured.recv()).await.unwrap();
    configure(&mut h).await;
    within(dec_configured.recv()).await.unwrap();

    // The loop goes on, past anything the old codec left in the queue.
    let mut frag = Fragmenter::new();
    send(&h, &mut frag, 0, 0);
    until(&run.stats, |s| {
        s.frames_complete == 1 || run.task.is_finished()
    })
    .await;
    let alive_us = run.stats.snapshot().alive_us;
    until(&run.stats, |s| {
        s.alive_us != alive_us || run.task.is_finished()
    })
    .await;
    assert!(!run.task.is_finished(), "the old codec's error is ignored");
    assert_eq!(
        run.stats.snapshot().frames_decoded,
        0,
        "and so is its frame"
    );
}

/// Blocks in `profiles` or `configure` until the gate opens, then fails to configure.
struct BlockedDecoder {
    in_profiles: bool,
    gate: std::sync::mpsc::Receiver<()>,
}

impl BlockedDecoder {
    fn new(in_profiles: bool) -> (Self, std::sync::mpsc::Sender<()>) {
        let (open, gate) = std::sync::mpsc::channel();
        (Self { in_profiles, gate }, open)
    }

    fn wait(&self) {
        let _ = self.gate.recv_timeout(TIMEOUT);
    }
}

impl Decoder for BlockedDecoder {
    fn profiles(&self) -> Vec<Profile> {
        if self.in_profiles {
            self.wait();
        }
        vec![Profile::HevcMain, Profile::H264High]
    }

    fn configure(&mut self, _: &Configure, _: DecoderEvents) -> Result<(), DecoderError> {
        self.wait();
        Err(DecoderError {
            what: "configure",
            code: -7,
        })
    }

    fn decode(&mut self, _: &FrameInfo, _: &[u8]) -> Result<bool, DecoderError> {
        unreachable!("never configured")
    }
}

/// True if the session thread stands still and reads as stalled 2 s after its last sign of life.
async fn stuck(stats: &Stats) -> bool {
    let a = stats.snapshot();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let b = stats.snapshot();
    let limit = b.alive_us + StatsSnapshot::STALL_US;
    a.alive_us == b.alive_us && !b.stalled(limit) && b.stalled(limit + 1)
}

#[tokio::test]
async fn a_hang_in_configure_is_a_stall_and_the_pairing_counts_even_if_it_then_fails() {
    let rig = Rig::new(true);
    let (dec, open) = BlockedDecoder::new(false);
    let run = spawn_decoder(&rig, dec);
    // Returns only once `streaming` is set, which is what `nativePaired` reads.
    let _h = configured(&rig, &run).await;
    assert!(stuck(&run.stats).await);

    open.send(()).unwrap();
    match within(run.task).await.unwrap() {
        Err(Error::Decoder(e)) => assert_eq!(e.code, -7),
        other => panic!("expected a decoder error, got {other:?}"),
    }
    let s = run.stats.snapshot();
    assert!(s.streaming && !s.reconnecting);
}

#[tokio::test]
async fn a_hang_while_probing_the_codecs_is_a_stall() {
    let rig = Rig::new(true);
    let (dec, _open) = BlockedDecoder::new(true);
    let run = spawn_decoder(&rig, dec);
    // Not awaited first: the blocked thread may still have to finish the host's setup.
    let host = async {
        let _h = rig.host.accept().await.unwrap().establish().await;
        std::future::pending::<()>().await
    };
    let probe = async {
        until(&run.stats, |s| s.alive_us != 0).await;
        stuck(&run.stats).await
    };
    tokio::select! {
        () = host => unreachable!(),
        stuck = probe => assert!(stuck),
    }
    assert!(!run.stats.snapshot().streaming);
}

/// The pointer and the secure-desktop state reach the overlay the app polls (M1-9): positions
/// by datagram, newest first; the shape and `CaptureState` on the control stream.
#[tokio::test]
async fn cursor_and_secure_desktop_reach_the_overlay() {
    use vetro_protocol::datagram::CursorPosition;
    use vetro_protocol::messages::{CaptureState, CursorShape};

    let rig = Rig::new(true);
    let run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    let overlay = || run.stats.overlay.word();
    assert_eq!(overlay(), 0, "nothing yet");
    let shape = CursorShape {
        width: 2,
        height: 1,
        hotspot_x: 1,
        hotspot_y: 0,
        rgba: vec![9; 8],
    };
    h.control_tx
        .send(&ControlMessage::CursorShape(shape.clone()))
        .await
        .unwrap();
    h.control_tx
        .send(&ControlMessage::CaptureState(CaptureState::SecureDesktop))
        .await
        .unwrap();
    for (seq, x) in [(1, 10), (3, 30), (2, 20)] {
        let pos = CursorPosition {
            seq,
            x,
            y: -4,
            visible: true,
        };
        h.send_cursor(&pos).unwrap();
    }
    // Shape generation 1, secure, known and visible, at (30, -4): seq 2 came late.
    let want = 1 << 40 | 1 << 34 | 0b11 << 32 | u64::from(-4i16 as u16) << 16 | 30;
    within(async {
        while overlay() != want {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert_eq!(run.stats.overlay.shape().as_deref(), Some(&shape));
    h.control_tx
        .send(&ControlMessage::CaptureState(CaptureState::Live))
        .await
        .unwrap();
    within(async {
        while overlay() & 1 << 34 != 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    run.stop.send(()).unwrap();
    within(run.task).await.unwrap().unwrap();
}

/// The HUD joins the host's frame times with the client's own, and gets the total from the video
/// header alone (#168).
#[tokio::test]
async fn the_hud_shows_host_and_client_stages() {
    let rig = Rig::new(true);
    let mut run = start(&rig, None, vec![]);
    let mut h = configured(&rig, &run).await;
    // One fixed time, or a slow test machine would look like a HUD that was off.
    let now_us = rig.clock.now_us();
    let stage = |name: &str| {
        let r = run.stats.hud.read(now_us, None);
        r.stages.iter().find(|s| s.0 == name).unwrap().1
    };
    assert_eq!(stage("decode"), None);
    send(&h, &mut Fragmenter::new(), 0, 0);
    within(async {
        while stage("decode").is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(stage("encode"), None, "the host sent no times yet");
    let times = HostFrameTimes {
        frame_id: 0,
        capture_us: 0,
        encode_start_us: 1_500,
        encode_end_us: 6_500,
        send_us: 6_600,
        encoded_bytes: 1,
    };
    let m = TelemetryMessage::HostFrame(times);
    h.telemetry_tx.as_mut().unwrap().send(&m).await.unwrap();
    within(async {
        while stage("encode").is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(stage("capture"), Some((1.5, 1.5)));
    assert_eq!(stage("encode"), Some((5.0, 5.0)));
    expect_frames(&mut run, [0]).await;
}
