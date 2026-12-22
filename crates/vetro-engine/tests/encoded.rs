//! The real encoder in the engine (`--test-pattern gpu-bars`): GPU bars → FFmpeg hardware
//! encoder (zero-copy) → QUIC over 127.0.0.1 → reassembly, with codec negotiation and rate
//! control from `LinkFeedback`. Windows with FFmpeg (`FFMPEG_DIR`) and a hardware encoder;
//! elsewhere, or without `FFMPEG_DIR`, the tests print why and pass.
//!
//! `bench_host_stages` (ignored) is the M1-7 micro-benchmark: host stage percentiles of the
//! M1-4 synthetic path against the encoded path at the reference mode. Run it only when
//! `tools/idle-guard.ps1` says `bench_ok`:
//! `cargo test --release -p vetro-engine --test encoded -- --ignored --nocapture`.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use vetro_engine::{Config, Engine, TestPattern};
use vetro_protocol::datagram::{Datagram, FrameFlags, decode_datagram};
use vetro_protocol::messages::{
    Capabilities, CodecSupport, ControlMessage, Display, LinkFeedback, Profile, TelemetryMessage,
};
use vetro_protocol::{PushOutcome, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, ClientSession, Identity};

const WAIT: Duration = Duration::from_secs(20);

/// FFmpeg and an Intel GPU (CI runners have FFmpeg but no GPU; only QSV has run on real
/// hardware so far).
fn have_encoder() -> bool {
    use vetro_encode::Backend;
    if std::env::var_os("FFMPEG_DIR").is_none() {
        eprintln!("skipped: FFMPEG_DIR is not set (tools/fetch-ffmpeg.ps1)");
        return false;
    }
    match vetro_encode::d3d11::Device::open(None) {
        Ok(d) if Backend::for_vendor(d.vendor_id) == Backend::Qsv => true,
        Ok(d) => {
            eprintln!("skipped: {} is not an Intel GPU", d.adapter);
            false
        }
        Err(e) => {
            eprintln!("skipped: no hardware adapter ({e})");
            false
        }
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("vetro-enc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Running {
    session: ClientSession,
    configure: vetro_protocol::messages::Configure,
    /// One for the whole session, so a frame is never split across two `frames` calls.
    reassembler: Reassembler,
    stop: tokio::sync::oneshot::Sender<()>,
    run: tokio::task::JoinHandle<Result<(), vetro_transport::Error>>,
    _client: Client,
}

/// Starts an engine with `pattern` and a client that asks for `width`×`height` @ `hz` with
/// `codecs`.
async fn start(
    pattern: TestPattern,
    tele: &Path,
    (width, height, hz): (u32, u32, u32),
    codecs: &[Profile],
    bitrate_kbps: u32,
) -> Running {
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        telemetry_out: Some(tele.to_owned()),
        pattern,
        bitrate_kbps,
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
    let (addr, fp, token) = (
        engine.local_addr().unwrap(),
        engine.fingerprint(),
        engine.start_pairing().unwrap(),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));
    let client = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let mut session = client.connect(addr, fp, Some(token)).await.unwrap();
    let caps = Capabilities {
        display: Some(Display {
            width,
            height,
            refresh_mhz: hz * 1000,
            density_dpi: 274,
        }),
        codecs: codecs
            .iter()
            .map(|&profile| CodecSupport {
                profile,
                max_width: 4096,
                max_height: 4096,
                max_refresh_mhz: 240_000,
            })
            .collect(),
    };
    session
        .control_tx
        .send(&ControlMessage::Capabilities(caps))
        .await
        .unwrap();
    let Some(ControlMessage::Configure(configure)) =
        tokio::time::timeout(WAIT, session.control_rx.recv())
            .await
            .unwrap()
            .unwrap()
    else {
        panic!("host must answer Capabilities with Configure");
    };
    let reassembler = Reassembler::new(ReassemblerConfig {
        frame_timeout_us: 10_000_000,
        ..ReassemblerConfig::for_refresh(configure.refresh_mhz)
    });
    Running {
        session,
        configure,
        reassembler,
        stop,
        run,
        _client: client,
    }
}

impl Running {
    /// Complete frames as `(frame_id, keyframe, bytes)`, until `n` arrived or `for_` passed.
    /// Without `keep` the bytes are dropped (long benchmark runs).
    async fn frames(&mut self, n: usize, for_: Duration, keep: bool) -> Vec<(u32, bool, Vec<u8>)> {
        let mut got = Vec::new();
        let deadline = Instant::now() + for_;
        while got.len() < n {
            let Ok(d) =
                tokio::time::timeout_at(deadline.into(), self.session.read_datagram()).await
            else {
                break;
            };
            let d = d.unwrap();
            let Ok(Datagram::Video { header, payload }) = decode_datagram(&d) else {
                continue;
            };
            if let PushOutcome::Complete(f) = self.reassembler.push(0, &header, payload).unwrap() {
                let key = f.info.flags.contains(FrameFlags::KEYFRAME);
                let data = if keep { f.data.to_vec() } else { Vec::new() };
                got.push((f.info.frame_id, key, data));
            }
        }
        got
    }

    async fn feedback(&mut self, delay_gradient_us: i32, received_kbps: u32) {
        let fb = TelemetryMessage::LinkFeedback(LinkFeedback {
            interval_us: 100_000,
            delay_gradient_us,
            loss_permille: 0,
            received_kbps,
            frames_lost: 0,
        });
        self.session.telemetry_tx.send(&fb).await.unwrap();
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(WAIT, self.run)
            .await
            .expect("engine stops promptly")
            .unwrap()
            .unwrap();
    }
}

/// HEVC NAL unit types in an Annex-B access unit.
fn nal_types(au: &[u8]) -> Vec<u8> {
    au.windows(4)
        .filter(|w| w[..3] == [0, 0, 1])
        .map(|w| (w[3] >> 1) & 0x3f)
        .collect()
}

fn field(line: &str, name: &str) -> u64 {
    let key = format!("\"{name}\":");
    let start = line.find(&key).unwrap() + key.len();
    let digits: String = line[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap()
}

/// Rate control holds while a stream sends under half its target (app-limited). The 720p bars
/// send about 1.2 Mbit/s (2527-byte P-frames) at any cap from 1.5 to 3 Mbit/s, so at a 2 Mbit/s
/// cap a frame-rate dip of 18 % in a loaded debug build read as app-limited and nothing was
/// cut (#60). At 1.6 Mbit/s it takes a dip to 40 frames/s. Not lower: at 1.4 Mbit/s QSV sends
/// near-empty P-frames.
const CAP: u32 = 1_600;

/// No encoder opens for the session (here: AV1 only, which Alder Lake cannot encode; on a CI
/// runner without a GPU nothing opens at all): the host closes with code 4, host error, so
/// the client retries, not code 1. A GPU that does encode AV1 answers `Configure` and the test
/// prints why it passes.
#[tokio::test(flavor = "multi_thread")]
async fn an_encoder_that_does_not_open_is_a_host_error() {
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        pattern: TestPattern::GpuBars,
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
    let (addr, fp, token) = (
        engine.local_addr().unwrap(),
        engine.fingerprint(),
        engine.start_pairing().unwrap(),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));
    let client = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let mut session = client.connect(addr, fp, Some(token)).await.unwrap();
    let caps = Capabilities {
        display: Some(Display {
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            density_dpi: 274,
        }),
        codecs: vec![CodecSupport {
            profile: Profile::Av1Main,
            max_width: 4096,
            max_height: 4096,
            max_refresh_mhz: 240_000,
        }],
    };
    session
        .control_tx
        .send(&ControlMessage::Capabilities(caps))
        .await
        .unwrap();
    match tokio::time::timeout(WAIT, session.control_rx.recv())
        .await
        .unwrap()
    {
        Ok(Some(ControlMessage::Configure(_))) => {
            eprintln!("skipped: this GPU encodes AV1");
        }
        _ => {
            let end = tokio::time::timeout(WAIT, session.closed()).await.unwrap();
            let vetro_transport::Error::HostError = end else {
                panic!("expected close code 4, got {end}");
            };
        }
    }
    stop.send(()).unwrap();
    tokio::time::timeout(WAIT, run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn gpu_bars_stream_real_hevc_and_follow_rate_control() {
    if !have_encoder() {
        return;
    }
    let dir = scratch("gpu");
    let tele = dir.join("t.jsonl");
    // AV1 first: the host must fall back to HEVC where it cannot encode AV1 (Alder Lake).
    let mut e = start(
        TestPattern::GpuBars,
        &tele,
        (1280, 720, 60),
        &[Profile::Av1Main, Profile::HevcMain, Profile::H264High],
        CAP,
    )
    .await;
    let negotiated = e.configure.profile;
    assert!(
        matches!(negotiated, Profile::Av1Main | Profile::HevcMain),
        "{negotiated:?}"
    );

    let first = e.frames(30, WAIT, true).await;
    assert_eq!(first.len(), 30);
    let (id, key, au) = &first[0];
    assert!(*key && *id == 0, "the stream opens with a keyframe");
    if negotiated == Profile::HevcMain {
        let t = nal_types(au);
        assert!(
            [32, 33, 34].iter().all(|n| t.contains(n)),
            "VPS/SPS/PPS in {t:?}"
        );
    }
    // Frames are dropped before encoding, never after: every encoded frame arrives, in order,
    // and none is an unasked keyframe (a P-frame never references a frame the client lacks).
    let ids: Vec<(u32, bool)> = first.iter().map(|f| (f.0, f.1)).collect();
    let want: Vec<(u32, bool)> = (0..30).map(|i| (i, i == 0)).collect();
    assert_eq!(ids, want);
    // The cut below needs P-frames over half the cap, or rate control reads the stream as
    // app-limited and holds. CAP is tuned on an Iris Xe; another GPU may need another CAP.
    let p_bytes: usize = first[1..].iter().map(|f| f.2.len()).sum();
    let fps = u64::from(e.configure.refresh_mhz / 1000);
    let p_bps = p_bytes as u64 * 8 * fps / (first.len() - 1) as u64;
    assert!(
        p_bps > u64::from(CAP) * 1000 / 2,
        "the P-frames send {p_bps} bit/s, not over half of CAP ({CAP} kbit/s): rate control \
         would hold. CAP is tuned for an Iris Xe; on this GPU pick a CAP under {} kbit/s, and \
         scale the reports with it: delivered (1_500) under CAP, cut (1_275) = 0.85 × delivered",
        p_bps * 2 / 1000
    );

    // A calm report first, so the host's sent-rate window for the next one covers steady
    // frames (about 1.2 Mbit/s); the first window also spans the encoder's start-up and can
    // read under half the cap, which is app-limited (hold).
    e.feedback(0, 1_500).await;
    assert_eq!(e.frames(15, WAIT, true).await.len(), 15);

    // Queues building at 1.5 Mbit/s delivered: rate control backs off to 0.85 × 1500 and the
    // replacement encoder (QSV) comes in with an IDR. The later reports arrive before the cut
    // is live, so they cut nothing more.
    for _ in 0..3 {
        e.feedback(8_000, 1_500).await;
    }
    // Then calm reports at least every 200 ms, as a live client keeps sending even while the
    // replacement encoder opens: 500 ms of silence would back off further. Until the IDR: the
    // replacement opens in 0.3–0.5 s in a release build but 0.8–2.2 s in the debug build
    // `cargo test` makes, past the 120 frames (2 s) this loop used to stop at (#60).
    let mut later: Vec<(u32, bool, Vec<u8>)> = Vec::new();
    let until = Instant::now() + Duration::from_secs(5);
    while !later.iter().any(|f| f.1) && Instant::now() < until {
        later.extend(e.frames(10, Duration::from_millis(200), true).await);
        e.feedback(0, 1_275).await;
    }
    assert!(
        later.iter().any(|f| f.1),
        "the retargeted encoder starts with an IDR"
    );
    // Then 3 s more of calm reports: the reports that came in while the cut went live must not
    // compound it (the last frame's rate, below). A second cut shows only once its encoder
    // opens, up to 2.2 s later in a debug build: 20 frames (0.33 s) would end before it.
    let mut after = 0;
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        after += e.frames(10, Duration::from_millis(200), false).await.len();
        e.feedback(0, 1_275).await;
    }
    assert!(after >= 20, "{after} frames after the IDR");
    e.stop().await;

    let text = std::fs::read_to_string(&tele).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("\"host_frame\""))
        .collect();
    let rates: Vec<u64> = lines.iter().map(|l| field(l, "bitrate_kbps")).collect();
    assert_eq!(rates[0], u64::from(CAP));
    assert_eq!(
        rates.last(),
        Some(&1_275),
        "one cut, to 0.85 × the delivered 1.5 Mbit/s"
    );
    // Encode time is the hardware encoder's, not zero.
    let encode: Vec<u64> = lines
        .iter()
        .map(|l| field(l, "encode_end_us") - field(l, "encode_start_us"))
        .collect();
    assert!(encode.iter().filter(|&&t| t > 200).count() > encode.len() / 2);
    std::fs::remove_dir_all(&dir).unwrap();
}

fn percentiles(mut v: Vec<u64>) -> [f64; 3] {
    v.sort_unstable();
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize] as f64 / 1000.0;
    [p(0.5), p(0.95), p(0.99)]
}

/// Host stages (ms) at the reference mode, synthetic (M1-4) vs real encoder (M1-7).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "benchmark: run when tools/idle-guard.ps1 says bench_ok"]
async fn bench_host_stages() {
    if !have_encoder() {
        return;
    }
    let secs: u64 = std::env::var("VETRO_BENCH_SECS").map_or(30, |s| s.parse().unwrap());
    let hz: u32 = std::env::var("VETRO_BENCH_HZ").map_or(60, |s| s.parse().unwrap());
    let dir = scratch("bench");
    println!(
        "| path | frames/s | encode p50 / p95 / p99 | capture→sent p50 / p95 / p99 | bytes/frame p50 |"
    );
    println!("|---|---|---|---|---|");
    for (name, pattern) in [
        ("M1-4 moving-bars (no codec)", TestPattern::MovingBars),
        ("M1-7 gpu-bars (hevc_qsv)", TestPattern::GpuBars),
    ] {
        let tele = dir.join(format!("{pattern:?}.jsonl"));
        let mut e = start(
            pattern,
            &tele,
            (2960, 1848, hz),
            &[Profile::HevcMain],
            50_000,
        )
        .await;
        let t = Instant::now();
        let n = e
            .frames(usize::MAX, Duration::from_secs(secs), false)
            .await
            .len();
        let fps = n as f64 / t.elapsed().as_secs_f64();
        e.stop().await;
        let text = std::fs::read_to_string(&tele).unwrap();
        // The first second warms up (encoder open, first IDR).
        let lines: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("\"host_frame\""))
            .skip(hz as usize)
            .collect();
        let col = |a: &str, b: &str| -> Vec<u64> {
            lines.iter().map(|l| field(l, b) - field(l, a)).collect()
        };
        let enc = percentiles(col("encode_start_us", "encode_end_us"));
        let send = percentiles(col("capture_us", "send_us"));
        let bytes = percentiles(
            lines
                .iter()
                .map(|l| field(l, "encoded_bytes") * 1000)
                .collect(),
        );
        println!(
            "| {name} | {fps:.1} | {:.2} / {:.2} / {:.2} | {:.2} / {:.2} / {:.2} | {:.0} |",
            enc[0], enc[1], enc[2], send[0], send[1], send[2], bytes[0]
        );
        if let Ok(to) = std::env::var("VETRO_BENCH_KEEP") {
            std::fs::copy(&tele, format!("{to}-{pattern:?}.jsonl")).unwrap();
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
