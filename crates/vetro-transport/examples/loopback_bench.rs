//! Loopback micro-benchmark of the video datagram path: host fragments and sends a frame,
//! client reassembles it; reports per-frame time from "send_frame called" to "frame complete".
//!
//! It runs the path twice, first over QUIC (`vetro-transport`, as the engine sends video), then
//! over raw UDP sockets with the same fragments, datagram size and 4 MiB receive buffer. The
//! difference is what QUIC adds on this machine: the ADR-0006 exit check, which `tools/hil` runs
//! on the PC and, cross-compiled, on the tablet.
//!
//! Run only when `tools/idle-guard.ps1` says `bench_ok` (CLAUDE.md), otherwise the numbers are
//! noisy:
//!
//! ```text
//! cargo run --release -p vetro-transport --features test-util --example loopback_bench -- [frames] [bytes] [fec%]
//! ```
//!
//! Besides the readable lines it prints one JSON line per mode for `tools/hil`.
//!
//! `probe` and `listen` are the two ends of the cross-device probe (`probe/mod.rs`).

mod probe;

use std::net::{SocketAddr, UdpSocket};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use vetro_protocol::datagram::{Datagram, FrameFlags, FrameInfo, decode_datagram};
use vetro_protocol::{Fragmenter, PushOutcome, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, Host, Identity};

const FRAME_INTERVAL: Duration = Duration::from_micros(8333);
/// Same as the transport's sockets (ARCHITECTURE section 9).
const RECEIVE_BUFFER: usize = 4 << 20;

fn now_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn arg(i: usize, default: usize) -> usize {
    std::env::args()
        .nth(i)
        .and_then(|a| a.parse().ok())
        .unwrap_or(default)
}

/// Per-frame latencies (µs), lost frames, send errors.
struct Run {
    lat: Vec<u64>,
    lost: u64,
    send_errors: u32,
}

/// Adds a datagram; the frame it completes, if any, and when.
fn complete(r: &mut Reassembler, dgram: &[u8]) -> Option<(FrameInfo, u64)> {
    let Ok(Datagram::Video { header, payload }) = decode_datagram(dgram) else {
        return None;
    };
    let now = now_us();
    match r.push(now, &header, payload) {
        Ok(PushOutcome::Complete(f)) => Some((f.info, now)),
        _ => None,
    }
}

/// Records a datagram; `true` once the last frame completed.
fn take(r: &mut Reassembler, lat: &mut Vec<u64>, dgram: &[u8], frames: u32) -> bool {
    let Some((info, now)) = complete(r, dgram) else {
        return false;
    };
    lat.push(now - info.capture_ts_us);
    info.frame_id + 1 == frames
}

/// The one pacing loop of both modes: frame `n` is sent at `start + n × interval`, on a plain
/// thread. (A tokio interval on Windows wakes on the ~15.6 ms timer tick, so two frames would go
/// out back to back in the QUIC mode only and bias the comparison.)
fn paced(frames: u32, mut send: impl FnMut(u32)) {
    let start = Instant::now();
    for frame_id in 0..frames {
        let due = start + FRAME_INTERVAL * frame_id;
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        send(frame_id);
    }
}

fn info(frame_id: u32) -> FrameInfo {
    FrameInfo {
        frame_id,
        flags: FrameFlags::empty(),
        capture_ts_us: now_us(),
    }
}

/// QUIC; also returns the datagram size quinn used, for the UDP run.
async fn quic(frames: u32, bytes: usize, fec: u8) -> (Run, usize) {
    let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let t = Instant::now();
    let host_id = Identity::generate().unwrap();
    let client_id = Identity::generate().unwrap();
    let identities = t.elapsed();
    let t = Instant::now();
    let host = Host::bind(local, &host_id, [client_id.fingerprint()]).unwrap();
    let addr = host.local_addr().unwrap();
    let client = Client::bind(local, &client_id).unwrap();
    let (h, c) = tokio::join!(
        async { host.accept().await.unwrap().establish().await },
        client.connect(addr, host_id.fingerprint(), None),
    );
    let (h, c) = (h.expect("host setup"), c.expect("client setup"));
    // Session setup on loopback: bind both endpoints, QUIC + mutual TLS handshake, Hello exchange.
    println!(
        "quic: setup us: two identities={} bind+handshake+hello={}",
        identities.as_micros(),
        t.elapsed().as_micros()
    );

    let rx = tokio::spawn(async move {
        let mut reassembler = Reassembler::new(ReassemblerConfig::for_refresh(120_000));
        let mut lat = Vec::with_capacity(frames as usize);
        while let Ok(Ok(dgram)) =
            tokio::time::timeout(Duration::from_millis(500), c.read_datagram()).await
        {
            if take(&mut reassembler, &mut lat, &dgram, frames) {
                break;
            }
        }
        (lat, reassembler.lost_frames())
    });

    // `send_frame` only queues into quinn, so it runs on the same blocking pacing loop as UDP.
    let (h, send_errors) = tokio::task::spawn_blocking(move || {
        let frame = vec![0x5au8; bytes];
        let mut fragmenter = Fragmenter::new();
        let mut send_errors = 0;
        paced(frames, |frame_id| {
            // E.g. the path MTU shrank mid-frame: the frame is lost, the session goes on.
            if let Err(e) = h.send_frame(&mut fragmenter, info(frame_id), &frame, fec) {
                send_errors += 1;
                eprintln!("frame {frame_id} not sent: {e}");
            }
        });
        (h, send_errors)
    })
    .await
    .unwrap();
    let size = h.max_datagram_size().unwrap_or(1200);
    let (lat, lost) = rx.await.unwrap();
    (
        Run {
            lat,
            lost,
            send_errors,
        },
        size,
    )
}

/// Raw UDP with the same fragments: no encryption, no QUIC framing, no quinn task.
fn udp(frames: u32, bytes: usize, fec: u8, size: usize) -> Run {
    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    let _ = socket2::SockRef::from(&rx).set_recv_buffer_size(RECEIVE_BUFFER);
    rx.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let addr = rx.local_addr().unwrap();
    let receiver = std::thread::spawn(move || {
        let mut reassembler = Reassembler::new(ReassemblerConfig::for_refresh(120_000));
        let mut lat = Vec::with_capacity(frames as usize);
        let mut buf = vec![0u8; 65_536];
        while let Ok(n) = rx.recv(&mut buf) {
            if take(&mut reassembler, &mut lat, &buf[..n], frames) {
                break;
            }
        }
        (lat, reassembler.lost_frames())
    });

    let tx = UdpSocket::bind("127.0.0.1:0").unwrap();
    tx.connect(addr).unwrap();
    let frame = vec![0x5au8; bytes];
    let mut fragmenter = Fragmenter::new();
    let mut send_errors = 0;
    paced(frames, |frame_id| {
        let chunks = fragmenter
            .fragment(info(frame_id), &frame, size, fec)
            .unwrap();
        for c in chunks {
            if tx.send(c).is_err() {
                send_errors += 1;
            }
        }
    });
    let (lat, lost) = receiver.join().unwrap();
    Run {
        lat,
        lost,
        send_errors,
    }
}

fn report(mode: &str, frames: u32, bytes: usize, fec: u8, size: usize, mut r: Run) {
    r.lat.sort_unstable();
    // Nearest rank, as tools/hil computes it.
    let pct = |p: usize| {
        let rank = (r.lat.len() * p).div_ceil(100).max(1);
        r.lat.get(rank - 1).copied()
    };
    let json = |v: Option<u64>| v.map_or("null".to_string(), |v| v.to_string());
    println!(
        "{mode}: frames={frames} bytes={bytes} fec={fec}% datagram={size} send_errors={} received={} lost={}",
        r.send_errors,
        r.lat.len(),
        r.lost
    );
    println!(
        "{mode}: send->complete us: p50={:?} p95={:?} p99={:?} max={:?}",
        pct(50),
        pct(95),
        pct(99),
        r.lat.last()
    );
    println!(
        r#"{{"bench":"loopback","os":"{}","mode":"{mode}","frames":{frames},"bytes":{bytes},"datagram":{size},"received":{},"lost":{},"send_errors":{},"p50_us":{},"p95_us":{},"p99_us":{},"max_us":{}}}"#,
        std::env::consts::OS,
        r.lat.len(),
        r.lost,
        r.send_errors,
        json(pct(50)),
        json(pct(95)),
        json(pct(99)),
        json(r.lat.last().copied()),
    );
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => return probe::send(&args[1..]).await,
        Some("listen") => return probe::listen(&args[1..]).await,
        _ => {}
    }
    let frames = arg(1, 2400) as u32; // 20 s at 120 fps
    let bytes = arg(2, 52_000); // ~50 Mbit/s at 120 fps
    let fec = arg(3, 0) as u8;

    let (q, size) = quic(frames, bytes, fec).await;
    report("quic", frames, bytes, fec, size, q);
    let u = tokio::task::spawn_blocking(move || udp(frames, bytes, fec, size))
        .await
        .unwrap();
    report("udp", frames, bytes, fec, size, u);
    Ok(())
}
