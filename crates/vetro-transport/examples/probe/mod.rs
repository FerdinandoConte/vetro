//! The cross-device probe of the ADR-0006 exit check: this PC sends the same frames over QUIC and
//! over raw UDP, in short alternating blocks, and the tablet writes down when each is complete.
//!
//! ```text
//! loopback_bench probe <tablet IPv4> <seconds> <bytes> <command that runs this program on the tablet>...
//! ```
//!
//! `probe` starts `<command> listen <its own fingerprint> <pairs>`, reads the listener's ports and
//! fingerprint from its output, and at the end prints that output with its own clock samples:
//! JSON lines that `tools/hil/src/probe.rs` turns into the result. Every flow starts here; the
//! listener only answers, so this side needs no firewall rule. Both ends stop by themselves.

use crate::{FRAME_INTERVAL, RECEIVE_BUFFER, complete, info, now_us, paced};
use std::error::Error;
use std::io::{BufRead, BufReader, Lines, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use vetro_protocol::{Fragmenter, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, Fingerprint, Host, HostSession, Identity, close_code};

type Res<T> = Result<T, Box<dyn Error>>;

/// Two seconds: short against a Wi-Fi episode every minute (#154), long enough for a p99.
const BLOCK_FRAMES: u32 = 240;
/// After a block, so that its last frames do not share the link with the next one.
const DRAIN: Duration = Duration::from_millis(100);
const PINGS: u32 = 5;
const PING_INTERVAL: Duration = Duration::from_millis(10);
const PING_TIMEOUT: Duration = Duration::from_millis(200);
/// Clock ping and its answer, the same size: the PC's fingerprint, its time, the listener's time.
const PING_LEN: usize = 48;
const MAX_PAIRS: u32 = 1000;

fn pair_length() -> Duration {
    2 * (BLOCK_FRAMES * FRAME_INTERVAL + PINGS * PING_INTERVAL + DRAIN)
}

fn any() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 0))
}

fn fingerprint(hex: &str) -> Option<Fingerprint> {
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(Fingerprint(out))
}

// ---- The tablet's end ---------------------------------------------------------------------

struct Received {
    id: u32,
    /// The PC's clock.
    sent_us: u64,
    /// This device's clock.
    recv_us: u64,
}

struct Receiver {
    reassembler: Reassembler,
    frames: Vec<Received>,
    max: usize,
}

impl Receiver {
    fn new(max: usize) -> Self {
        Self {
            reassembler: Reassembler::new(ReassemblerConfig::for_refresh(120_000)),
            frames: Vec::with_capacity(max),
            max,
        }
    }

    fn push(&mut self, dgram: &[u8]) {
        if let Some((info, recv_us)) = complete(&mut self.reassembler, dgram)
            && self.frames.len() < self.max
        {
            self.frames.push(Received {
                id: info.frame_id,
                sent_us: info.capture_ts_us,
                recv_us,
            });
        }
    }
}

/// Raw UDP frames and clock pings, only from the first address that knows the PC's fingerprint.
fn receive_udp(socket: &UdpSocket, pc: Fingerprint, max: usize, stop: &AtomicBool) -> Receiver {
    let mut out = Receiver::new(max);
    let mut buf = vec![0u8; 65_536];
    let mut connected = false;
    while !stop.load(Ordering::Relaxed) {
        // A timeout, or an ICMP error from an earlier answer: look at `stop` and go on.
        let Ok((n, from)) = socket.recv_from(&mut buf) else {
            continue;
        };
        let at = now_us();
        if n == PING_LEN && buf[..32] == pc.0 {
            connected = connected || socket.connect(from).is_ok();
            buf[40..PING_LEN].copy_from_slice(&at.to_le_bytes());
            let _ = socket.send(&buf[..PING_LEN]);
        } else if connected {
            out.push(&buf[..n]);
        }
    }
    out
}

/// `listen <the PC's fingerprint> <pairs>`
pub async fn listen(args: &[String]) -> Res<()> {
    let [pc, pairs] = args else {
        return Err("usage: listen <fingerprint> <pairs>".into());
    };
    let pc = fingerprint(pc).ok_or("listen: bad fingerprint")?;
    let pairs: u32 = pairs.parse()?;
    if !(1..=MAX_PAIRS).contains(&pairs) {
        return Err("listen: too many pairs".into());
    }
    // Lost pings can lengthen the probe by half; after that nobody is coming any more.
    let limit = pairs * pair_length() * 3 / 2 + Duration::from_secs(30);
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        eprintln!("listen: time is up");
        std::process::exit(1);
    });
    let max = (pairs * BLOCK_FRAMES) as usize;

    let id = Identity::generate()?;
    let host = Host::bind_video_receiver(any(), &id, [pc])?;
    let socket = UdpSocket::bind(any())?;
    let _ = socket2::SockRef::from(&socket).set_recv_buffer_size(RECEIVE_BUFFER);
    socket.set_read_timeout(Some(DRAIN))?;
    println!(
        "ready {} {} {}",
        host.local_addr()?.port(),
        socket.local_addr()?.port(),
        id.fingerprint()
    );
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let udp = std::thread::spawn(move || receive_udp(&socket, pc, max, &stopped));

    let session = loop {
        let connecting = host.accept().await.ok_or("listen: endpoint closed")?;
        // Any other device on the network fails here: only the PC's certificate is pinned.
        if let Ok(s) = connecting.establish().await {
            break s;
        }
    };
    let link = session.video_receiver();
    let quic = tokio::spawn(async move {
        let mut out = Receiver::new(max);
        while let Ok(dgram) = link.read_datagram().await {
            out.push(&dgram);
        }
        out
    })
    .await?;
    stop.store(true, Ordering::Relaxed);
    let udp = udp.join().map_err(|_| "listen: UDP thread")?;

    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for (mode, r) in [("quic", quic), ("udp", udp)] {
        for f in r.frames {
            writeln!(
                out,
                r#"{{"bench":"probe-frame","mode":"{mode}","id":{},"sent_us":{},"recv_us":{}}}"#,
                f.id, f.sent_us, f.recv_us
            )?;
        }
    }
    out.flush()?;
    Ok(())
}

// ---- The PC's end -------------------------------------------------------------------------

/// One NTP-style exchange, as a `clock_sample` line like those of the engine's telemetry.
fn ping(socket: &UdpSocket, pc: Fingerprint) -> Option<String> {
    let mut buf = [0u8; PING_LEN];
    buf[..32].copy_from_slice(&pc.0);
    let t0 = now_us();
    buf[32..40].copy_from_slice(&t0.to_le_bytes());
    socket.send(&buf).ok()?;
    loop {
        let n = socket.recv(&mut buf).ok()?;
        let t2 = now_us();
        // Anything else is a late answer to an earlier ping.
        if n == PING_LEN && buf[32..40] == t0.to_le_bytes() {
            let listener_us = u64::from_le_bytes(buf[40..].try_into().ok()?);
            let offset_us = t0.midpoint(t2) as i64 - listener_us as i64;
            return Some(format!(
                r#"{{"type":"clock_sample","session":0,"client_us":{listener_us},"offset_us":{offset_us},"rtt_us":{}}}"#,
                t2 - t0
            ));
        }
    }
}

/// Sends every block and prints the clock samples; returns the datagram size and send errors.
fn send_blocks(
    session: &HostSession,
    udp: &UdpSocket,
    pc: Fingerprint,
    pairs: u32,
    bytes: usize,
) -> (usize, u32) {
    let frame = vec![0x5au8; bytes];
    let mut fragmenter = Fragmenter::new();
    let mut errors = 0;
    let mut size = 0;
    for block in 0..2 * pairs {
        for _ in 0..PINGS {
            if let Some(line) = ping(udp, pc) {
                println!("{line}");
            }
            std::thread::sleep(PING_INTERVAL);
        }
        // A B B A: neither transport always comes first. Frames are numbered per transport, so
        // id / BLOCK_FRAMES is the pair.
        let pair = block / 2;
        let quic = (block + pair).is_multiple_of(2);
        size = session.max_datagram_size().unwrap_or(1200);
        paced(BLOCK_FRAMES, |i| {
            let frame_info = info(pair * BLOCK_FRAMES + i);
            if quic {
                let sent = session.send_frame(&mut fragmenter, frame_info, &frame, 0);
                errors += u32::from(sent.is_err());
            } else {
                let chunks = fragmenter
                    .fragment(frame_info, &frame, size, 0)
                    .expect("the size of a test frame is checked at the start");
                for c in chunks {
                    errors += u32::from(udp.send(c).is_err());
                }
            }
        });
        std::thread::sleep(DRAIN);
    }
    (size, errors)
}

async fn run(
    lines: &mut Lines<BufReader<ChildStdout>>,
    id: &Identity,
    ip: IpAddr,
    pairs: u32,
    bytes: usize,
) -> Res<()> {
    let ready = loop {
        let line = lines.next().ok_or("the listener did not start")??;
        if let Some(rest) = line.strip_prefix("ready ") {
            break rest.trim().to_string();
        }
    };
    let ready: Vec<&str> = ready.split(' ').collect();
    let [quic_port, udp_port, listener] = ready[..] else {
        return Err("the listener's first line is not understood".into());
    };
    let listener = fingerprint(listener).ok_or("the listener's fingerprint is not understood")?;

    let udp = UdpSocket::bind(any())?;
    udp.connect(SocketAddr::new(ip, udp_port.parse()?))?;
    udp.set_read_timeout(Some(PING_TIMEOUT))?;
    let client = Client::bind(any(), id)?;
    let session = client
        .connect(SocketAddr::new(ip, quic_port.parse()?), listener, None)
        .await?
        .into_video_sender()?;

    // Blocks this thread, which is not one of the runtime's workers.
    let (size, errors) = send_blocks(&session, &udp, id.fingerprint(), pairs, bytes);
    tokio::time::sleep(Duration::from_millis(500)).await;
    session.close(close_code::NORMAL);
    let _ = tokio::time::timeout(Duration::from_secs(2), client.wait_idle()).await;

    for line in lines {
        println!("{}", line?);
    }
    println!(
        r#"{{"bench":"probe-run","frames_per_block":{BLOCK_FRAMES},"pairs":{pairs},"bytes":{bytes},"datagram":{size},"send_errors":{errors}}}"#
    );
    Ok(())
}

/// `probe <ip> <seconds> <bytes> <command>...`
pub async fn send(args: &[String]) -> Res<()> {
    let [ip, seconds, bytes, program, rest @ ..] = args else {
        return Err("usage: probe <ip> <seconds> <bytes> <command>...".into());
    };
    let ip: IpAddr = ip.parse()?;
    let seconds: f64 = seconds.parse()?;
    let bytes: usize = bytes.parse()?;
    if !(1..=1_000_000).contains(&bytes) {
        return Err("probe: 1 to 1000000 bytes a frame".into());
    }
    let pairs = ((seconds / pair_length().as_secs_f64()) as u32).clamp(1, MAX_PAIRS);
    let id = Identity::generate()?;
    let mut child: Child = Command::new(program)
        .args(rest)
        .args(["listen", &id.fingerprint().to_string(), &pairs.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().ok_or("no output from the listener")?;
    let mut lines = BufReader::new(stdout).lines();
    let done = run(&mut lines, &id, ip, pairs, bytes).await;
    if done.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    done?;
    if !status.success() {
        return Err("the listener failed".into());
    }
    Ok(())
}
