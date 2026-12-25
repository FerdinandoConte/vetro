//! End to end over 127.0.0.1: engine (moving-bars) → a UDP relay that shapes the host → client
//! direction to a capacity → the real `vetro-client` session. The client's `LinkFeedback`
//! drives the host's rate control, and the bitrate follows a capacity drop and its recovery
//! (ARCHITECTURE section 7).

mod common;

use common::{field, scratch};
use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vetro_client::clock::Clock;
use vetro_client::session::{self, Config as ClientConfig};
use vetro_client::telemetry::Stats;
use vetro_client::{Decoder, DecoderError, DecoderEvents};
#[cfg(windows)]
use vetro_encode::mmcss::{Mmcss, TASK};
use vetro_engine::{Config, Engine};
use vetro_protocol::datagram::FrameInfo;
use vetro_protocol::messages::{Configure, Display, Profile};
use vetro_transport::{Client, Identity};

/// The engine's cap (`Configure` bitrate).
const CAP_KBPS: u32 = 24_000;
/// Link capacity during the drop, on the wire (video + FEC + headers).
const DROP_KBPS: u32 = 12_000;
const OPEN_KBPS: u32 = 1_000_000;
/// When the capacity drops and comes back, after the first frame.
const DROP_AT: Duration = Duration::from_secs(3);
const BACK_AT: Duration = Duration::from_secs(8);
/// The run ends once the bitrate has recovered, or at this deadline. Recovery takes about 35 s
/// (the 20 s congestion ceiling, then +8 %/s); on a loaded machine a CPU stall can read as one
/// more overuse after the link reopened, whose new 20 s ceiling pushes it to about 60 s.
const DEADLINE: Duration = Duration::from_secs(80);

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
///
/// Its threads stand in for the network, which a busy PC does not slow down, so on Windows they
/// run above normal-priority programs. Otherwise they pause for 70 ms and more under load
/// and, with 10 ms of burst, carry a tenth of the capacity: the bitrate rightly went to the floor (#173).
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
            #[cfg(windows)]
            let _hot = Mmcss::register(TASK);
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
            #[cfg(windows)]
            let _hot = Mmcss::register(TASK);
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
            #[cfg(windows)]
            let _hot = Mmcss::register(TASK);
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

/// `(time since the first frame, bitrate)` of every complete host frame line of the engine's
/// JSONL (it is flushed every 10 ms, so it can be read while the engine runs; client reports are
/// skipped).
fn rates(path: &std::path::Path) -> Vec<(Duration, u32)> {
    let mut rates: Vec<_> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("\"host_frame\"") && l.ends_with('}'))
        .map(|l| {
            let at = Duration::from_micros(field(l, "send_us"));
            (at, u32::try_from(field(l, "bitrate_kbps")).unwrap())
        })
        .collect();
    let first = rates.first().map_or(Duration::ZERO, |r| r.0);
    rates.iter_mut().for_each(|r| r.0 -= first);
    rates
}

/// The bitrates once settled at the dropped capacity.
fn settled(rates: &[(Duration, u32)]) -> Vec<u32> {
    let window = DROP_AT + Duration::from_secs(2)..BACK_AT;
    rates
        .iter()
        .filter(|(t, _)| window.contains(t))
        .map(|r| r.1)
        .collect()
}

/// Back above the dropped capacity and at least twice the settled rate.
fn recovered(end: u32, settled_max: u32) -> bool {
    end > DROP_KBPS && end >= 2 * settled_max
}

#[tokio::test(flavor = "multi_thread")]
async fn bitrate_follows_a_capacity_drop_and_recovery() {
    let dir = scratch("rate");
    let tele = dir.join("t.jsonl");
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        telemetry_out: Some(tele.clone()),
        bitrate_kbps: CAP_KBPS,
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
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
        reached_before: false,
        display: Display {
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            density_dpi: 160,
        },
        clock: Clock::new(),
        input: None,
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

    // From the first frame, not from `bind`: on a loaded machine the connection takes seconds.
    let waited = Instant::now();
    while rates(&tele).is_empty() {
        assert!(waited.elapsed() < DEADLINE, "no frame");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let t0 = Instant::now();
    for (at, kbps) in [(DROP_AT, DROP_KBPS), (BACK_AT, OPEN_KBPS)] {
        tokio::time::sleep_until((t0 + at).into()).await;
        relay.kbps.store(kbps, Relaxed);
    }
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let r = rates(&tele);
        let hi = settled(&r).into_iter().max().unwrap_or(u32::MAX / 2);
        if r.last().is_some_and(|l| recovered(l.1, hi)) || t0.elapsed() >= DEADLINE {
            break;
        }
    }
    stop_client.send(()).unwrap();
    let (r, stats) = session.await.unwrap();
    assert!(r.is_ok(), "{r:?}");
    stop_engine.send(()).unwrap();
    engine.await.unwrap().unwrap();
    relay.stop();

    let rates = rates(&tele);
    let before = rates.iter().rev().find(|r| r.0 < DROP_AT).unwrap().1;
    let settled = settled(&rates);
    let (lo, hi) = (
        *settled.iter().min().unwrap(),
        *settled.iter().max().unwrap(),
    );
    let (end_at, end) = *rates.last().unwrap();
    let changes: Vec<String> = rates
        .windows(2)
        .filter(|w| w[0].1 != w[1].1)
        .map(|w| format!("{:.1}s:{}", w[1].0.as_secs_f64(), w[1].1))
        .collect();
    eprintln!(
        "bitrate kbit/s: {before} before the drop, {lo}..={hi} at {DROP_KBPS} capacity, {end} \
         at {:.1} s; changes {changes:?}; client: {stats:?}",
        end_at.as_secs_f64()
    );
    assert!(
        before * 10 >= CAP_KBPS * 8,
        "no cut on an open link: {before}"
    );
    assert!(hi < DROP_KBPS, "under the dropped capacity: {hi}");
    // Above the controller's floor (2,500), or this could not fail. CI runs settle at 6,600 to 9,000.
    assert!(lo * 3 >= DROP_KBPS, "collapsed: {lo}");
    // Relative to where it settled: one cut more or less during the drop (scheduling noise)
    // moves the whole recovery, not its shape.
    assert!(
        recovered(end, hi),
        "back above the dropped capacity and at least twice the settled rate by {DEADLINE:?}: \
         {end} vs {hi}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
