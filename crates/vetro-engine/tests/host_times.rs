//! ARCHITECTURE section 10 for the frame times sent to the client's HUD (#168): queueing one
//! allocates nothing, and a client that never reads its telemetry stream holds up neither the
//! video nor the session loop. A counting global allocator checks the first; this binary holds
//! one test, on a current-thread runtime, so nothing else allocates while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use vetro_engine::host_times::{HostTimes, POLL, QUEUE};
use vetro_engine::telemetry::Telemetry;
use vetro_protocol::datagram::{Datagram, FrameFlags, FrameInfo, decode_datagram};
use vetro_protocol::messages::{HostFrameTimes, TelemetryMessage};
use vetro_protocol::{Fragmenter, PushOutcome, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, Host, Identity};

struct Counting;
static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to `System` unchanged; it only counts. `realloc` and
// `alloc_zeroed` keep their default bodies, which call `alloc`.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Relaxed) {
            ALLOCS.fetch_add(1, Relaxed);
        }
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

const WAIT: Duration = Duration::from_secs(10);

fn times(frame_id: u32) -> HostFrameTimes {
    HostFrameTimes {
        frame_id,
        capture_us: 1,
        encode_start_us: 2,
        encode_end_us: 3,
        send_us: 4,
        encoded_bytes: 5,
    }
}

#[tokio::test]
async fn a_client_that_never_reads_its_telemetry_holds_up_nothing() {
    let local: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let (host_id, client_id) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let host = Host::bind(local, &host_id, Some(client_id.fingerprint())).unwrap();
    let client = Client::bind(local, &client_id).unwrap();
    let addr = host.local_addr().unwrap();
    let (mut h, c) = tokio::join!(
        async { host.accept().await.unwrap().establish().await.unwrap() },
        async {
            client
                .connect(addr, host_id.fingerprint(), None)
                .await
                .unwrap()
        },
    );

    // Use up the stream's flow-control credit, which takes minutes of real frames: the client
    // never accepts the stream, so in the end a write no longer returns.
    let mut stream = h.telemetry_tx.take().unwrap();
    let filler = TelemetryMessage::HostFrame(times(0));
    let long = Duration::from_millis(500);
    while let Ok(sent) = tokio::time::timeout(long, stream.send(&filler)).await {
        sent.unwrap();
    }

    let sink = Telemetry::disabled();
    let out = HostTimes::start(stream, sink.recorder());
    const RECORDS: u32 = 1_000;
    COUNTING.store(true, Relaxed);
    for id in 0..RECORDS {
        out.record(times(id)); // no await: the task cannot take any meanwhile
    }
    COUNTING.store(false, Relaxed);
    assert_eq!(ALLOCS.load(Relaxed), 0);
    assert_eq!(sink.dropped(), u64::from(RECORDS) - QUEUE as u64);

    // The task takes one record, blocks on it for good, and the queue stays bounded.
    tokio::time::sleep(4 * POLL).await;
    let before = sink.dropped();
    for id in 0..RECORDS {
        out.record(times(id));
    }
    assert_eq!(sink.dropped() - before, u64::from(RECORDS) - 1);

    // Meanwhile every video frame arrives.
    let mut fragmenter = Fragmenter::new();
    let mut reassembler = Reassembler::new(ReassemblerConfig::for_refresh(1_000));
    for frame_id in 0..120 {
        let info = FrameInfo {
            frame_id,
            flags: FrameFlags::empty(),
            capture_ts_us: 0,
        };
        h.send_frame(&mut fragmenter, info, &[7; 5_000], 0).unwrap();
        out.record(times(frame_id));
        let arrived = async {
            loop {
                let d = c.read_datagram().await.unwrap();
                let Ok(Datagram::Video { header, payload }) = decode_datagram(&d) else {
                    panic!("not a video datagram");
                };
                let r = reassembler.push(u64::from(frame_id), &header, payload);
                if matches!(r, Ok(PushOutcome::Complete(_))) {
                    break;
                }
            }
        };
        let r = tokio::time::timeout(WAIT, arrived).await;
        r.unwrap_or_else(|_| panic!("frame {frame_id} did not arrive"));
    }
}
