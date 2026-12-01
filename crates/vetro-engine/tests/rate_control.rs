//! End to end over 127.0.0.1: engine (moving-bars) → a UDP relay that shapes the host → client
//! direction to a capacity → the real `vetro-client` session. The client's `LinkFeedback`
//! drives the host's rate control, and the bitrate follows a capacity drop and its recovery
//! (ARCHITECTURE section 7).

use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vetro_client::clock::Clock;
use vetro_client::session::{self, Config as ClientConfig};
use vetro_client::telemetry::Stats;
use vetro_client::{Decoder, DecoderError, DecoderEvents};
use vetro_engine::{Config, Engine};
use vetro_protocol::datagram::FrameInfo;
use vetro_protocol::messages::{Configure, Display, Profile};
use vetro_transport::{Client, Identity};

/// The engine's cap (`Configure` bitrate).
const CAP_KBPS: u32 = 8_000;
/// Link capacity during the drop, on the wire (video + FEC + headers).
const DROP_KBPS: u32 = 4_000;
const OPEN_KBPS: u32 = 1_000_000;
/// When the capacity drops and comes back, and when the run ends (test clock).
const DROP_AT: Duration = Duration::from_secs(3);
const BACK_AT: Duration = Duration::from_secs(8);
const END_AT: Duration = Duration::from_secs(38);

/// Takes every access unit; nothing to show.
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

/// A relay between one client and the host. Client → host passes at once; host → client goes
/// through a FIFO drained at `kbps` (token bucket, 10 ms burst) and dropped at the tail beyond
/// 250 ms of queue, like a congested Wi-Fi hop.
struct Relay {
    addr: SocketAddr,
    kbps: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Relay {
    fn start(host: SocketAddr) -> Self {
        let front = UdpSocket::bind("127.0.0.1:0").unwrap();
        let up = UdpSocket::bind("127.0.0.1:0").unwrap();
        up.connect(host).unwrap();
        for s in [&front, &up] {
            s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        }
        let addr = front.local_addr().unwrap();
        let kbps = Arc::new(AtomicU32::new(OPEN_KBPS));
        let stop = Arc::new(AtomicBool::new(false));
        let client: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
        let queue: Arc<Mutex<(VecDeque<Vec<u8>>, usize)>> = Arc::default();
        let (front, up) = (Arc::new(front), Arc::new(up));
        let mut threads = Vec::new();

        // Client → host.
        let (f, u, c, st) = (front.clone(), up.clone(), client.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            let mut buf = vec![0; 65_536];
            while !st.load(Relaxed) {
                if let Ok((n, from)) = f.recv_from(&mut buf) {
                    *c.lock().unwrap() = Some(from);
                    let _ = u.send(&buf[..n]);
                }
            }
        }));
        // Host → queue.
        let (u, q, k, st) = (up.clone(), queue.clone(), kbps.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            let mut buf = vec![0; 65_536];
            while !st.load(Relaxed) {
                if let Ok(n) = u.recv(&mut buf) {
                    let limit = k.load(Relaxed) as usize * 1000 / 8 / 4;
                    let mut q = q.lock().unwrap();
                    if q.1 + n <= limit.max(65_536) {
                        q.1 += n;
                        q.0.push_back(buf[..n].to_vec());
                    }
                }
            }
        }));
        // Queue → client, at the capacity.
        let (f, q, k, st) = (front, queue, kbps.clone(), stop.clone());
        threads.push(std::thread::spawn(move || {
            let (mut credit, mut last) = (0.0f64, Instant::now());
            while !st.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
                let now = Instant::now();
                let bytes_per_s = f64::from(k.load(Relaxed)) * 1000.0 / 8.0;
                credit = (credit + bytes_per_s * (now - last).as_secs_f64())
                    .min((bytes_per_s / 100.0).max(1500.0));
                last = now;
                let Some(to) = *client.lock().unwrap() else {
                    continue;
                };
                let mut q = q.lock().unwrap();
                while let Some(p) = q.0.front() {
                    if (p.len() as f64) > credit {
                        break;
                    }
                    credit -= p.len() as f64;
                    let _ = f.send_to(p, to);
                    q.1 -= p.len();
                    q.0.pop_front();
                }
            }
        }));
        Self {
            addr,
            kbps,
            stop,
            threads,
        }
    }

    fn stop(self) {
        self.stop.store(true, Relaxed);
        for t in self.threads {
            t.join().unwrap();
        }
    }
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

#[tokio::test(flavor = "multi_thread")]
async fn bitrate_follows_a_capacity_drop_and_recovery() {
    let dir = std::env::temp_dir().join(format!("vetro-engine-rate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let tele = dir.join("t.jsonl");
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        telemetry_out: Some(tele.clone()),
        bitrate_kbps: CAP_KBPS,
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
    // The engine's clock starts in `bind`: host µs ≈ time since `t0`.
    let t0 = Instant::now();
    let (addr, fp) = (engine.local_addr().unwrap(), engine.fingerprint());
    let token = engine.start_pairing().unwrap();
    let (stop_engine, stopped) = tokio::sync::oneshot::channel::<()>();
    let engine = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));
    let relay = Relay::start(addr);

    let client = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let ccfg = ClientConfig {
        host: relay.addr,
        host_fingerprint: fp,
        pair_token: Some(token),
        display: Display {
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            density_dpi: 160,
        },
        clock: Clock::new(),
    };
    let (stop_client, client_stop) = tokio::sync::oneshot::channel::<()>();
    let session = tokio::spawn(async move {
        let stats = Stats::default();
        let stop = async {
            let _ = client_stop.await;
        };
        let r = session::run(&client, &ccfg, &mut NullDecoder, &stats, stop).await;
        (r, stats.snapshot())
    });

    for (at, kbps) in [(DROP_AT, DROP_KBPS), (BACK_AT, OPEN_KBPS)] {
        tokio::time::sleep_until((t0 + at).into()).await;
        relay.kbps.store(kbps, Relaxed);
    }
    tokio::time::sleep_until((t0 + END_AT).into()).await;
    stop_client.send(()).unwrap();
    let (r, stats) = session.await.unwrap();
    assert!(r.is_ok(), "{r:?}");
    stop_engine.send(()).unwrap();
    engine.await.unwrap().unwrap();
    relay.stop();

    let text = std::fs::read_to_string(&tele).unwrap();
    let rates: Vec<(Duration, u32)> = text
        .lines()
        .map(|l| {
            let at = Duration::from_micros(field(l, "send_us"));
            (at, u32::try_from(field(l, "bitrate_kbps")).unwrap())
        })
        .collect();
    let during = |from: Duration, to: Duration| -> Vec<u32> {
        rates
            .iter()
            .filter(|(t, _)| (from..to).contains(t))
            .map(|r| r.1)
            .collect()
    };
    let at = |t: Duration| during(Duration::ZERO, t).last().copied().unwrap();
    let before = at(DROP_AT);
    let settled = during(DROP_AT + Duration::from_secs(2), BACK_AT);
    let (lo, hi) = (
        *settled.iter().min().unwrap(),
        *settled.iter().max().unwrap(),
    );
    let end = rates.last().unwrap().1;
    let changes: Vec<String> = rates
        .windows(2)
        .filter(|w| w[0].1 != w[1].1)
        .map(|w| format!("{:.1}s:{}", w[1].0.as_secs_f64(), w[1].1))
        .collect();
    eprintln!(
        "bitrate kbit/s: {before} before the drop, {lo}..={hi} at {DROP_KBPS} capacity, {end} \
         at the end; changes {changes:?}; client: {stats:?}"
    );
    assert!(
        before * 10 >= CAP_KBPS * 8,
        "no cut on an open link: {before}"
    );
    assert!(hi < DROP_KBPS, "under the dropped capacity: {hi}");
    assert!(lo * 4 >= DROP_KBPS, "not collapsed: {lo}");
    assert!(
        end * 4 >= DROP_KBPS * 5,
        "back above the dropped capacity: {end}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
