//! The engine streams the synthetic source to a test client over 127.0.0.1: pairing,
//! `Capabilities` → `Configure`, clock sync, keyframe request, frames through the Reassembler,
//! telemetry JSONL, session replacement and ending, and clean shutdown.

mod common;

use common::{field, scratch, unhex};
use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;
use std::net::{SocketAddr, UdpSocket};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use vetro_client::clock::Clock;
use vetro_client::session::{self, End};
use vetro_client::telemetry::{Stats, StatsSnapshot};
use vetro_client::{Decoder, DecoderError, DecoderEvents};
use vetro_engine::source::moving_bars;
use vetro_engine::{Config, Engine};
use vetro_protocol::datagram::{Datagram, FrameFlags, FrameInfo, decode_datagram};
use vetro_protocol::messages::{
    Bye, ByeReason, Capabilities, ClientFrameTimes, ClockSample, ClockSyncRequest, CodecSupport,
    Configure, ControlMessage, Display, InputMessage, KeyframeRequest, LinkFeedback, PairToken,
    Profile, TelemetryDrops, TelemetryMessage,
};
use vetro_protocol::{PushOutcome, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, ClientSession, Error, Fingerprint, Identity};

const REFRESH_MHZ: u32 = 120_000;
const FRAMES: usize = 30;
const WAIT: Duration = Duration::from_secs(10);
/// A longer gap between two datagrams of a 120 Hz stream is a stall. The longest gap seen on a
/// 4-core CI runner with 10 busy loops beside the test was 1.1 s (#169).
const STALL: Duration = Duration::from_secs(5);
/// The keyframe asked for halfway must come within this many complete frames (10 s at 120 Hz).
const MAX_FRAMES: usize = 1200;
/// A session's first keyframe must reach the client within this many complete frames.
const KEYFRAME_WINDOW: usize = 10;

fn new_client() -> Client {
    Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap()
}

/// Sends `Capabilities` with a display at `refresh_mhz`; returns the host's reply (`None` if
/// the host closed the stream or the session).
async fn send_capabilities(c: &mut ClientSession, refresh_mhz: u32) -> Option<ControlMessage> {
    let caps = Capabilities {
        display: Some(Display {
            width: 2960,
            height: 1848,
            refresh_mhz,
            density_dpi: 274,
        }),
        codecs: vec![CodecSupport {
            profile: Profile::HevcMain,
            max_width: 2960,
            max_height: 1848,
            max_refresh_mhz: REFRESH_MHZ,
        }],
    };
    c.control_tx
        .send(&ControlMessage::Capabilities(caps))
        .await
        .unwrap();
    c.control_rx.recv().await.ok().flatten()
}

/// Starts the stream and checks the control replies.
async fn start_stream(c: &mut ClientSession) {
    let Some(ControlMessage::Configure(cfg)) = send_capabilities(c, REFRESH_MHZ).await else {
        panic!("host must answer Capabilities with Configure");
    };
    assert_eq!(
        (cfg.width, cfg.height, cfg.refresh_mhz),
        (2960, 1848, REFRESH_MHZ)
    );

    let req = ClockSyncRequest {
        seq: 9,
        client_send_us: 123,
    };
    c.control_tx
        .send(&ControlMessage::ClockSyncRequest(req))
        .await
        .unwrap();
    let Some(ControlMessage::ClockSyncResponse(r)) = c.control_rx.recv().await.unwrap() else {
        panic!("host must answer ClockSyncRequest");
    };
    assert_eq!((r.seq, r.client_send_us), (9, 123));
    assert!(r.host_send_us >= r.host_recv_us);

    // Data on the input and telemetry streams, which the host must keep reading.
    c.input_tx
        .send(&InputMessage::Batch(Vec::new()))
        .await
        .unwrap();
    let feedback = TelemetryMessage::LinkFeedback(LinkFeedback {
        interval_us: 1000,
        delay_gradient_us: 0,
        loss_permille: 0,
        received_kbps: 50_000,
        frames_lost: 0,
    });
    c.telemetry_tx.send(&feedback).await.unwrap();
    // What the client reports for the HIL harness goes to the JSONL too.
    let times = TelemetryMessage::ClientFrame(ClientFrameTimes {
        frame_id: 0,
        received_us: 1,
        decode_in_us: 2,
        decode_out_us: 3,
        rendered_us: 4,
        fec_recovered: 0,
    });
    c.telemetry_tx.send(&times).await.unwrap();
    let sample = TelemetryMessage::ClockSample(ClockSample {
        client_us: 5,
        offset_us: -6,
        rtt_us: 7,
    });
    c.telemetry_tx.send(&sample).await.unwrap();
    let drops = TelemetryMessage::Drops(TelemetryDrops { dropped: 8 });
    c.telemetry_tx.send(&drops).await.unwrap();
}

/// Receives `FRAMES` complete frames, checking every byte; asks for a keyframe halfway and
/// expects one. Its fragments may be lost on a loaded PC (the host's send queue drops the oldest
/// first), so while it is awaited every loss asks again, as a real client does (#169). With `fresh` the stream just opened: if its first complete frame is not a
/// keyframe (frame 0 was lost on the network, allowed, ARCHITECTURE section 10) the client asks
/// for one on every frame until a keyframe arrives, as a real client does; see
/// `assert_opens_with_keyframe` for the check. Returns `(frame_id, len, keyframe)` of each.
async fn receive(c: &mut ClientSession, fresh: bool) -> Vec<(u32, usize, bool)> {
    let mut reassembler = Reassembler::new(ReassemblerConfig {
        frame_timeout_us: 10_000_000,
        ..ReassemblerConfig::for_refresh(REFRESH_MHZ)
    });
    let mut got: Vec<(u32, usize, bool)> = Vec::new();
    let mut asked_at = None;
    let mut keyframe_after_ask = false;
    let (mut last_dgram, mut longest_gap) = (Instant::now(), Duration::ZERO);
    // Fragments of each keyframe that arrived after the request, of how many.
    let mut key_fragments: BTreeMap<u32, (u16, u16)> = BTreeMap::new();
    let mut lost_at_ask = 0;
    while got.len() < FRAMES || !keyframe_after_ask {
        let dgram = tokio::time::timeout(STALL, c.read_datagram()).await;
        let Some(dgram) = dgram.ok().filter(|_| got.len() < MAX_FRAMES) else {
            panic!(
                "the stream stalled or the requested keyframe never came: {} frames, last {:?}, \
                 keyframe asked at frame {asked_at:?}, fragments of later keyframes \
                 {key_fragments:?}, {} frames lost (last {:?}), longest gap between datagrams \
                 {longest_gap:?}, last datagram {:?} ago",
                got.len(),
                got.last(),
                reassembler.lost_frames(),
                reassembler.last_lost_frame(),
                last_dgram.elapsed(),
            );
        };
        let dgram = dgram.unwrap();
        longest_gap = longest_gap.max(last_dgram.elapsed());
        last_dgram = Instant::now();
        let Ok(Datagram::Video { header, payload }) = decode_datagram(&dgram) else {
            panic!("expected a video fragment");
        };
        if header.flags.contains(FrameFlags::KEYFRAME)
            && asked_at.is_some_and(|id| header.frame_id > id)
        {
            let k = key_fragments
                .entry(header.frame_id)
                .or_insert((0, header.frag_count));
            k.0 += 1;
        }
        let PushOutcome::Complete(f) = reassembler.push(0, &header, payload).unwrap() else {
            continue;
        };
        let mut want = Vec::new();
        moving_bars(f.info.frame_id, f.data.len(), &mut want);
        assert_eq!(f.data, &want[..], "frame {} content", f.info.frame_id);
        assert!(f.data.len() > 1000, "realistic size");
        let key = f.info.flags.contains(FrameFlags::KEYFRAME);
        if fresh && !key && !got.iter().any(|g| g.2) {
            let kf = ControlMessage::KeyframeRequest(KeyframeRequest { lost_frame_id: 0 });
            c.control_tx.send(&kf).await.unwrap();
        }
        if let Some(last) = got.last() {
            assert!(f.info.frame_id > last.0, "frames in order");
        }
        keyframe_after_ask |= key && asked_at.is_some_and(|id| f.info.frame_id > id);
        got.push((f.info.frame_id, f.data.len(), key));
        let (id, lost) = (f.info.frame_id, reassembler.lost_frames());
        let answer_lost = asked_at.is_some() && !keyframe_after_ask && lost > lost_at_ask;
        if got.len() == FRAMES / 2 || answer_lost {
            asked_at.get_or_insert(id);
            lost_at_ask = lost;
            let kf = ControlMessage::KeyframeRequest(KeyframeRequest { lost_frame_id: id });
            c.control_tx.send(&kf).await.unwrap();
        }
    }
    got
}

/// The QUIC application close code the host ended the session with.
async fn close_code(c: &ClientSession) -> u64 {
    match tokio::time::timeout(WAIT, c.closed())
        .await
        .expect("session ends")
    {
        Error::Connection(quinn::ConnectionError::ApplicationClosed(a)) => {
            a.error_code.into_inner()
        }
        e => panic!("unexpected end: {e}"),
    }
}

/// The host frame records, after checking that every line is a whole record (host frames, what
/// the client reported, or the engine's drop count, which opens the file and stays 0 here);
/// within a session frame ids go up, and capture timestamps (one host clock) never go down.
fn telemetry(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    assert_eq!(
        text.lines().next(),
        Some(r#"{"type":"telemetry_drops","dropped":0}"#)
    );
    let mut last_id = HashMap::new();
    let mut last_capture = 0;
    let host = |l: &&str| l.starts_with("{\"type\":\"host_frame\",\"session\":");
    for l in text.lines().skip(1) {
        let client = [
            "client_frame",
            "clock_sample",
            "link_feedback",
            "client_telemetry_drops",
        ]
        .iter()
        .any(|t| l.starts_with(&format!("{{\"type\":\"{t}\",\"session\":")));
        assert!((host(&l) || client) && l.ends_with('}'), "{l}");
        if !host(&l) {
            continue;
        }
        let (session, id, cap) = (
            field(l, "session"),
            field(l, "frame_id"),
            field(l, "capture_us"),
        );
        assert!(field(l, "send_us") >= cap);
        if let Some(prev) = last_id.insert(session, id) {
            assert!(id > prev, "frame ids increase within a session: {l}");
        }
        assert!(cap >= last_capture, "capture timestamps are monotonic: {l}");
        last_capture = cap;
    }
    text.lines().filter(host).map(str::to_owned).collect()
}

/// Every received frame of `session` has its line, with the received size.
fn assert_logged(lines: &[String], session: u64, received: &[(u32, usize, bool)]) {
    for (id, len, _) in received {
        let line = lines
            .iter()
            .find(|l| field(l, "session") == session && field(l, "frame_id") == u64::from(*id))
            .unwrap_or_else(|| panic!("session {session} frame {id} is in the telemetry"));
        assert_eq!(field(line, "encoded_bytes"), *len as u64);
    }
}

/// The host sent frame 0 of `session` as a keyframe (the pump never drops a made frame,
/// ARCHITECTURE section 5.5), and the client got a keyframe within its first `KEYFRAME_WINDOW`
/// complete frames; frame 0 itself may be lost on the network.
fn assert_opens_with_keyframe(lines: &[String], session: u64, received: &[(u32, usize, bool)]) {
    let frame0 = lines
        .iter()
        .find(|l| field(l, "session") == session && field(l, "frame_id") == 0)
        .unwrap_or_else(|| panic!("session {session}: frame 0 not sent"));
    assert!(
        frame0.contains("\"keyframe\":true"),
        "session {session} frame 0 is not flagged as a keyframe: {frame0}"
    );
    let cause = "frame 0 was sent, so it was lost on the network";
    let ids: Vec<u32> = received.iter().map(|r| r.0).collect();
    assert!(
        received.iter().take(KEYFRAME_WINDOW).any(|r| r.2),
        "session {session}: no keyframe in the first {KEYFRAME_WINDOW} frames; {cause}; received ids {ids:?}"
    );
}

struct Running {
    addr: SocketAddr,
    fp: Fingerprint,
    token: PairToken,
    stop: tokio::sync::oneshot::Sender<()>,
    run: tokio::task::JoinHandle<Result<(), Error>>,
}

fn start_engine(tele: &Path) -> Running {
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        telemetry_out: Some(tele.to_owned()),
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
    let (addr, fp) = (engine.local_addr().unwrap(), engine.fingerprint());
    let token = engine.start_pairing().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));
    Running {
        addr,
        fp,
        token,
        stop,
        run,
    }
}

impl Running {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(WAIT, self.run)
            .await
            .expect("engine stops promptly")
            .unwrap()
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn in_process_engine_streams_and_shuts_down_cleanly() {
    let dir = scratch("inproc");
    let tele = dir.join("t.jsonl");
    let e = start_engine(&tele);
    let client = new_client();
    let mut c = client
        .connect(e.addr, e.fp, Some(e.token.clone()))
        .await
        .unwrap();
    start_stream(&mut c).await;
    let received = receive(&mut c, true).await;
    // The same frame times that go to the JSONL reach the client, for its HUD (#168).
    let mut host_times = c.accept_telemetry().await.unwrap();
    let mut times = Vec::new();
    while times.len() < FRAMES {
        let m = tokio::time::timeout(WAIT, host_times.recv()).await;
        match m.expect("host frame times").unwrap() {
            Some(TelemetryMessage::HostFrame(t)) => times.push(t),
            other => panic!("unexpected {other:?}"),
        }
    }

    e.stop().await;
    assert_eq!(close_code(&c).await, 0, "a clean stop closes with code 0");
    // After a clean stop the file is complete: every sent frame, every line whole.
    let lines = telemetry(&tele);
    assert!(lines.len() >= FRAMES);
    assert_logged(&lines, 0, &received);
    assert_opens_with_keyframe(&lines, 0, &received);
    for (t, l) in times.iter().zip(&lines) {
        assert_eq!(
            [
                u64::from(t.frame_id),
                t.capture_us,
                t.encode_start_us,
                t.encode_end_us,
                t.send_us,
                u64::from(t.encoded_bytes),
            ],
            [
                "frame_id",
                "capture_us",
                "encode_start_us",
                "encode_end_us",
                "send_us",
                "encoded_bytes",
            ]
            .map(|k| field(l, k))
        );
    }
    let text = std::fs::read_to_string(&tele).unwrap();
    for l in [
        r#"{"type":"link_feedback","session":0,"#,
        r#"{"type":"client_frame","session":0,"frame_id":0,"received_us":1,"decode_in_us":2,"decode_out_us":3,"rendered_us":4,"fec_recovered":0}"#,
        r#"{"type":"clock_sample","session":0,"client_us":5,"offset_us":-6,"rtt_us":7}"#,
        r#"{"type":"client_telemetry_drops","session":0,"dropped":8}"#,
    ] {
        assert!(text.contains(l), "{l} is logged");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_are_refused_replaced_and_ended() {
    let dir = scratch("sessions");
    let tele = dir.join("t.jsonl");
    let e = start_engine(&tele);
    let tablet = new_client();
    let mut a = tablet
        .connect(e.addr, e.fp, Some(e.token.clone()))
        .await
        .unwrap();
    start_stream(&mut a).await;
    let first = receive(&mut a, true).await;

    // A device without a token fails at the handshake, and the stream goes on.
    let stranger = new_client();
    assert!(stranger.connect(e.addr, e.fp, None).await.is_err());
    let more = receive(&mut a, false).await;
    assert!(more[0].0 > first.last().unwrap().0);

    // The paired tablet reconnects: the new session replaces the old one.
    let mut b = tablet.connect(e.addr, e.fp, None).await.unwrap();
    assert_eq!(close_code(&a).await, 0, "replaced session closes normally");
    start_stream(&mut b).await;
    let second = receive(&mut b, true).await;

    // Bye ends the session normally.
    let bye = ControlMessage::Bye(Bye {
        reason: ByeReason::Normal,
    });
    b.control_tx.send(&bye).await.unwrap();
    assert_eq!(close_code(&b).await, 0);

    // A message only the host may send is a protocol error.
    let mut c = tablet.connect(e.addr, e.fp, None).await.unwrap();
    let configure = ControlMessage::Configure(Configure {
        profile: Profile::HevcMain,
        width: 1,
        height: 1,
        refresh_mhz: REFRESH_MHZ,
        bitrate_kbps: 1,
    });
    c.control_tx.send(&configure).await.unwrap();
    assert_eq!(close_code(&c).await, 1);

    // A refresh rate the engine does not stream at is refused, and stopping stays prompt.
    let mut d = tablet.connect(e.addr, e.fp, None).await.unwrap();
    assert_eq!(send_capabilities(&mut d, 1).await, None);
    assert_eq!(close_code(&d).await, 1);
    e.stop().await;

    let lines = telemetry(&tele);
    assert_logged(&lines, 0, &first);
    assert_logged(&lines, 0, &more);
    assert_logged(&lines, 1, &second);
    assert_opens_with_keyframe(&lines, 0, &first);
    assert_opens_with_keyframe(&lines, 1, &second);
    assert!(
        lines.iter().all(|l| field(l, "session") <= 1),
        "sessions without a stream send no frames"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Takes every frame; the session's own counters are what the test reads.
struct NullDecoder;

impl Decoder for NullDecoder {
    fn profiles(&self) -> Vec<Profile> {
        vec![Profile::HevcMain]
    }
    fn configure(&mut self, _: &Configure, _: DecoderEvents) -> Result<(), DecoderError> {
        Ok(())
    }
    fn decode(&mut self, _: &FrameInfo, _: &[u8]) -> Result<bool, DecoderError> {
        Ok(true)
    }
}

/// A UDP relay to `engine`, standing in for the network. While `cut` is set the client gets
/// nothing. The engine still hears the client, so its old session outlives the client's. Each
/// client socket reaches the engine from an address of its own; the counter says how many there
/// were. Its threads end with the process.
fn relay(engine: SocketAddr, cut: Arc<AtomicBool>) -> (SocketAddr, Arc<AtomicUsize>) {
    let front = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = front.local_addr().unwrap();
    let sockets = Arc::new(AtomicUsize::new(0));
    let seen = sockets.clone();
    std::thread::spawn(move || {
        let mut backs: HashMap<SocketAddr, UdpSocket> = HashMap::new();
        let mut buf = vec![0; 65_536];
        loop {
            // Windows reports a closed peer port as an error on the next receive.
            let Ok((n, client)) = front.recv_from(&mut buf) else {
                continue;
            };
            let back = backs.entry(client).or_insert_with(|| {
                seen.fetch_add(1, Relaxed);
                let back = UdpSocket::bind("127.0.0.1:0").unwrap();
                let (from, to) = (back.try_clone().unwrap(), front.try_clone().unwrap());
                let cut = cut.clone();
                std::thread::spawn(move || {
                    let mut buf = vec![0; 65_536];
                    loop {
                        if let Ok((n, _)) = from.recv_from(&mut buf)
                            && !cut.load(Relaxed)
                        {
                            let _ = to.send_to(&buf[..n], client);
                        }
                    }
                });
                back
            });
            let _ = back.send_to(&buf[..n], engine);
        }
    });
    (addr, sockets)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_network_brings_the_session_back_by_itself() {
    let dir = scratch("network-loss");
    let tele = dir.join("t.jsonl");
    let e = start_engine(&tele);
    let cut = Arc::new(AtomicBool::new(false));
    let (host, sockets) = relay(e.addr, cut.clone());
    let cfg = session::Config {
        host,
        host_fingerprint: e.fp,
        pair_token: Some(e.token.clone()),
        reached_before: false,
        display: Display {
            width: 2960,
            height: 1848,
            refresh_mhz: REFRESH_MHZ,
            density_dpi: 274,
        },
        clock: Clock::new(),
        input: None,
    };
    let stats = Arc::new(Stats::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let st = stats.clone();
    let mut run = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        session::run_reconnecting(&new_client(), &cfg, &mut NullDecoder, &st, stopped).await
    });
    // Waits for `want`; the session must not end meanwhile.
    let mut until = async |what: &str, want: &dyn Fn(StatsSnapshot) -> bool| {
        let deadline = Instant::now() + WAIT;
        while !want(stats.snapshot()) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            tokio::select! {
                r = &mut run => panic!("the session ended ({r:?}) while waiting: {what}"),
                () = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        stats.snapshot().frames_complete
    };

    until("first frames", &|s| s.frames_complete >= 10).await;
    // Back at once, while the engine still holds the old session, then only after a whole
    // failed attempt (5 s setup timeout).
    for (outage, retries) in [(Duration::ZERO, 1), (Duration::from_secs(6), 2)] {
        let before = sockets.load(Relaxed);
        cut.store(true, Relaxed);
        let seen = until("the loss is noticed", &|s| s.reconnecting).await;
        tokio::time::sleep(outage).await;
        cut.store(false, Relaxed);
        until("the picture is back", &|s| {
            !s.reconnecting && s.frames_complete >= seen + 10
        })
        .await;
        let new = sockets.load(Relaxed) - before;
        assert!(new >= retries, "{new} new sockets for {retries} retries");
    }
    // Leaving the screen stops a pending retry.
    cut.store(true, Relaxed);
    until("the last loss is noticed", &|s| s.reconnecting).await;
    let asked = Instant::now();
    stop.send(()).unwrap();
    assert_eq!(run.await.unwrap().unwrap(), End::Stopped);
    assert!(asked.elapsed() < Duration::from_millis(400));

    e.stop().await;
    let sessions: std::collections::HashSet<u64> = telemetry(&tele)
        .iter()
        .map(|l| field(l, "session"))
        .collect();
    assert_eq!(sessions, [0, 1, 2].into());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Kills the child even when an assertion fails.
struct Kill(std::process::Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_streams_moving_bars_to_a_paired_client() {
    let dir = scratch("bin");
    let data = dir.join("appdata");
    std::fs::create_dir_all(&data).unwrap();
    let tele = dir.join("t.jsonl");
    let mut child = Kill(
        Command::new(env!("CARGO_BIN_EXE_vetro-engine"))
            .args(["--no-vdd", "--test-pattern", "moving-bars"])
            .args(["--bind", "127.0.0.1:0", "--pair", "--telemetry-out"])
            .arg(&tele)
            // Not the real engine's pipe, so a running engine does not break the test.
            .arg("--pipe")
            .arg(format!(
                r"\\.\pipe\vetro-engine-test-bin-{}",
                std::process::id()
            ))
            // Keep the test's identity out of the real profile.
            .env("LOCALAPPDATA", &data)
            .env("XDG_DATA_HOME", &data)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );

    let mut line = String::new();
    std::io::BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let query = line
        .trim()
        .strip_prefix("vetro://pair?")
        .unwrap_or_else(|| panic!("pairing URI on stdout, got {line:?}"));
    let param = |k: &str| {
        query
            .split('&')
            .find_map(|kv| kv.strip_prefix(k)?.strip_prefix('='))
            .unwrap()
    };
    let addr = SocketAddr::new(param("a").parse().unwrap(), param("p").parse().unwrap());
    let fp = Fingerprint(unhex(param("fp")));
    let token = PairToken(unhex(param("t")));

    let client = new_client();
    let mut c = client.connect(addr, fp, Some(token)).await.unwrap();
    start_stream(&mut c).await;
    let received = receive(&mut c, true).await;

    let id_file = if cfg!(windows) {
        data.join("Vetro").join("identity.bin")
    } else {
        data.join("vetro").join("identity.bin")
    };
    let stored = Identity::load_or_generate(&id_file).unwrap();
    assert_eq!(
        stored.fingerprint(),
        fp,
        "the engine's identity is the stored one"
    );
    // The new pairing is on disk next to the identity (saved before the first frame).
    let paired = vetro_engine::paired::load(&id_file.with_file_name("paired.json")).unwrap();
    assert_eq!(paired.len(), 1, "the tablet is stored as paired");

    // The writer flushes after every poll, so the file fills while the engine runs.
    let last = format!("\"frame_id\":{},", received.last().unwrap().0);
    let deadline = Instant::now() + WAIT;
    loop {
        let text = std::fs::read_to_string(&tele).unwrap_or_default();
        if text.contains(&last) && text.ends_with('\n') {
            break;
        }
        assert!(Instant::now() < deadline, "telemetry reaches the file");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(child);
    // The kill may cut the last line short; drop it and check the rest.
    let text = std::fs::read_to_string(&tele).unwrap();
    let whole = &text[..=text.rfind('\n').unwrap()];
    std::fs::write(&tele, whole).unwrap();
    let lines = telemetry(&tele);
    assert_logged(&lines, 0, &received);
    assert_opens_with_keyframe(&lines, 0, &received);
    std::fs::remove_dir_all(&dir).unwrap();
}
