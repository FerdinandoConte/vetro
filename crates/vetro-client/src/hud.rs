//! Per-stage latency for the app's HUD (#168, ARCHITECTURE sections 6.1 and 11), with the stage
//! definitions of `vetro-hil` (`tools/hil/tests/hud.rs` compares the two).
//!
//! The session thread only queues plain records ([`Hud::record`]). Joining a frame's host and
//! client times and computing percentiles happen in [`Hud::read`], on the thread that asks: with
//! the HUD off nobody asks, the queue stays full and nothing is computed.

use crate::clock::ClockEstimate;
use crate::telemetry::StatsSnapshot;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, PoisonError};
use vetro_protocol::messages::{ClientFrameTimes, HostFrameTimes};

/// Frames completed longer ago than this do not count.
pub const WINDOW_US: u64 = 5_000_000;
/// After a longer pause between two reads (the HUD was off) the queue may have overflowed:
/// everything from before is thrown away.
pub const GAP_US: u64 = 1_000_000;
/// Records waiting for the next read, and frames kept: over [`WINDOW_US`] up to 200 fps.
const SLOTS: usize = 1024;

#[derive(Debug, Clone)]
pub enum Record {
    /// The host sent `Configure`: frame numbers may start again.
    NewStream,
    Host(HostFrameTimes),
    /// `capture_us` is the video header's `capture_ts_us` (host clock); `decode_out_us` is known.
    Client {
        capture_us: u64,
        times: ClientFrameTimes,
    },
}

/// What the HUD shows, over the last [`WINDOW_US`].
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    /// Frames decoded in the last second.
    pub fps: usize,
    /// (`vetro-hil` stage name, p50 and p99 in ms); `None`: not known.
    pub stages: [(&'static str, Option<(f64, f64)>); 6],
}

/// Stage names, and whether the stage compares the two devices' clocks.
const STAGES: [(&str, bool); 6] = [
    ("capture", false),
    ("encode", false),
    ("transport", true),
    ("decode", false),
    ("present", false),
    ("total", true),
];

#[derive(Debug)]
pub struct Hud {
    tx: SyncSender<Record>,
    /// Only the reading thread locks it.
    frames: Mutex<Frames>,
}

/// The newest records, indexed by frame id modulo [`SLOTS`].
#[derive(Debug)]
struct Frames {
    rx: Receiver<Record>,
    host: Vec<Option<HostFrameTimes>>,
    client: Vec<Option<(u64, ClientFrameTimes)>>,
    read_us: u64,
}

impl Default for Hud {
    fn default() -> Self {
        let (tx, rx) = sync_channel(SLOTS);
        Self {
            tx,
            frames: Mutex::new(Frames {
                rx,
                host: vec![None; SLOTS],
                client: vec![None; SLOTS],
                read_us: 0,
            }),
        }
    }
}

impl Frames {
    fn clear(&mut self) {
        self.host.fill(None);
        self.client.fill(None);
    }

    fn update(&mut self, now_us: u64) {
        if now_us.saturating_sub(self.read_us) > GAP_US {
            while self.rx.try_recv().is_ok() {}
            self.clear();
        }
        self.read_us = now_us;
        while let Ok(r) = self.rx.try_recv() {
            match r {
                Record::NewStream => self.clear(),
                Record::Host(h) => {
                    let i = h.frame_id as usize % SLOTS;
                    self.host[i] = Some(h);
                }
                Record::Client { capture_us, times } => {
                    let i = times.frame_id as usize % SLOTS;
                    self.client[i] = Some((capture_us, times));
                }
            }
        }
    }
}

impl Hud {
    /// Queues a record without waiting; dropped when nobody reads. No lock, no allocation
    /// (ARCHITECTURE section 10).
    pub fn record(&self, r: Record) {
        let _ = self.tx.try_send(r);
    }

    /// `now_us`: the session clock. A stage between the two devices is `None` without a clock
    /// estimate, and also when its p50 is below the estimate's own error (RTT / 2): such a
    /// number, negative ones included, says nothing.
    pub fn read(&self, now_us: u64, clock: Option<ClockEstimate>) -> Reading {
        let mut frames = self.frames.lock().unwrap_or_else(PoisonError::into_inner);
        frames.update(now_us);
        let mut fps = 0;
        let mut v: [Vec<i128>; 6] = Default::default();
        // Signed and wide: the host's times are not trusted to be in order.
        let us = |from: u64, to: u64| i128::from(to) - i128::from(from);
        for (capture_us, c) in frames.client.iter().flatten() {
            if now_us.saturating_sub(c.received_us) > WINDOW_US {
                continue;
            }
            fps += usize::from(now_us.saturating_sub(c.decode_out_us) < 1_000_000);
            let host = frames.host[c.frame_id as usize % SLOTS]
                .as_ref()
                .filter(|h| h.frame_id == c.frame_id);
            // 0: this device has no render callback.
            let rendered_us = Some(c.rendered_us).filter(|&r| r > 0);
            if let Some(h) = host {
                v[0].push(us(h.capture_us, h.encode_start_us));
                v[1].push(us(h.encode_start_us, h.encode_end_us));
            }
            v[3].push(us(c.decode_in_us, c.decode_out_us));
            if let Some(r) = rendered_us {
                v[4].push(us(c.decode_out_us, r));
            }
            if let Some(e) = clock {
                let offset = i128::from(e.offset_us);
                if let Some(h) = host {
                    v[2].push(us(h.send_us, c.received_us) + offset);
                }
                if let Some(r) = rendered_us {
                    v[5].push(us(*capture_us, r) + offset);
                }
            }
        }
        let error = clock.map_or(0, |e| i128::from(e.rtt_us.div_ceil(2)));
        let mut v = v.into_iter();
        let stages = STAGES.map(|(name, two_clocks)| {
            let least = if two_clocks { error } else { 0 };
            let p = v.next().and_then(percentiles).filter(|p| p.0 >= least);
            (name, p.map(|(a, b)| (a as f64 / 1e3, b as f64 / 1e3)))
        });
        Reading { fps, stages }
    }

    /// The HUD's lines under the session state.
    pub fn text(&self, now_us: u64, stats: &StatsSnapshot) -> String {
        let r = self.read(now_us, stats.clock);
        let clock = stats.clock.map_or(String::new(), |c| {
            format!(", clock ±{:.1} ms", c.rtt_us.div_ceil(2) as f64 / 1e3)
        });
        let stages = r.stages.map(|(name, p)| match p {
            Some((p50, p99)) => format!("{name} {p50:.1}/{p99:.1}"),
            None => format!("{name} n/a"),
        });
        format!(
            "{} fps, {} lost{clock}\np50/p99 ms: {}",
            r.fps,
            stats.frames_lost,
            stages.join(", ")
        )
    }
}

/// p50 and p99, nearest rank like `vetro_hil::analyze::percentiles`.
fn percentiles(mut v: Vec<i128>) -> Option<(i128, i128)> {
    v.sort_unstable();
    let at = |p: usize| v.get((v.len() * p).div_ceil(100).max(1) - 1).copied();
    Some((at(50)?, at(99)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;
    const CLOCK: ClockEstimate = ClockEstimate {
        offset_us: 0,
        rtt_us: 1_000,
    };

    /// Frame `id` received at `at_us`, captured 10 ms earlier; both clocks are equal.
    fn client(id: u32, at_us: u64) -> Record {
        Record::Client {
            capture_us: at_us - 10_000,
            times: ClientFrameTimes {
                frame_id: id,
                received_us: at_us,
                decode_in_us: at_us + 100,
                decode_out_us: at_us + 5_100,
                rendered_us: at_us + 7_100,
                fec_recovered: 0,
            },
        }
    }

    fn host(id: u32, send_us: u64) -> Record {
        Record::Host(HostFrameTimes {
            frame_id: id,
            capture_us: send_us - 5_000,
            encode_start_us: send_us - 4_000,
            encode_end_us: send_us - 100,
            send_us,
            encoded_bytes: 1,
        })
    }

    fn stage(r: &Reading, name: &str) -> Option<(f64, f64)> {
        r.stages.iter().find(|s| s.0 == name).unwrap().1
    }

    #[test]
    fn a_stage_without_data_reads_as_missing_never_as_zero() {
        let h = Hud::default();
        let mut s = StatsSnapshot::default();
        h.read(10 * S, None);
        assert_eq!(
            h.text(10 * S, &s),
            "0 fps, 0 lost\np50/p99 ms: capture n/a, encode n/a, transport n/a, \
             decode n/a, present n/a, total n/a"
        );
        // A host that sends no frame times: the tablet's own stages, and the total from the
        // capture time in the video header.
        h.record(client(1, 10 * S));
        s.clock = Some(CLOCK);
        s.frames_lost = 3;
        assert_eq!(
            h.text(10 * S + 10_000, &s),
            "1 fps, 3 lost, clock ±0.5 ms\np50/p99 ms: capture n/a, encode n/a, transport n/a, \
             decode 5.0/5.0, present 2.0/2.0, total 17.1/17.1"
        );
        // Without a clock the total is unknown.
        assert_eq!(stage(&h.read(10 * S + 10_000, None), "total"), None);
    }

    #[test]
    fn a_device_without_render_times_has_no_present_and_no_total() {
        let h = Hud::default();
        h.read(10 * S, None);
        let Record::Client {
            capture_us,
            mut times,
        } = client(1, 10 * S)
        else {
            unreachable!()
        };
        times.rendered_us = 0;
        h.record(Record::Client { capture_us, times });
        let r = h.read(10 * S + 10_000, Some(CLOCK));
        assert_eq!(stage(&r, "decode"), Some((5.0, 5.0)));
        assert_eq!((stage(&r, "present"), stage(&r, "total")), (None, None));
    }

    #[test]
    fn a_transport_below_the_clock_error_is_missing() {
        let h = Hud::default();
        h.read(10 * S, None);
        h.record(host(1, 10 * S - 2_000));
        h.record(client(1, 10 * S));
        let at = |offset_us, rtt_us| {
            let e = ClockEstimate { offset_us, rtt_us };
            stage(&h.read(10 * S, Some(e)), "transport")
        };
        assert_eq!(at(0, 4_000), Some((2.0, 2.0)));
        assert_eq!(at(0, 4_001), None, "could as well be 0");
        assert_eq!(at(-3_000, 0), None, "negative");
    }

    #[test]
    fn only_the_same_frame_of_the_same_stream_is_joined() {
        let h = Hud::default();
        h.read(10 * S, None);
        let capture = |h: &Hud| stage(&h.read(10 * S, Some(CLOCK)), "capture");
        h.record(host(1, 10 * S));
        h.record(client(1 + SLOTS as u32, 10 * S));
        assert_eq!(capture(&h), None, "same slot, another frame");
        h.record(Record::NewStream);
        h.record(client(1, 10 * S));
        assert_eq!(capture(&h), None, "the old stream's frame 1");
        h.record(host(1, 10 * S));
        assert_eq!(capture(&h), Some((1.0, 1.0)), "in either order");
    }

    #[test]
    fn old_frames_leave_the_window() {
        let h = Hud::default();
        h.read(10 * S, None);
        h.record(client(1, 10 * S));
        let mut now = 10 * S;
        while now < 10 * S + WINDOW_US {
            now += GAP_US;
            let decode = stage(&h.read(now, None), "decode");
            assert_eq!(decode, Some((5.0, 5.0)), "{now}");
        }
        let r = h.read(now + 1, None);
        assert_eq!((r.fps, stage(&r, "decode")), (0, None));
    }

    /// The HUD was off: the queue holds the first records since then, not the newest.
    #[test]
    fn switching_the_hud_on_starts_from_fresh_records() {
        let h = Hud::default();
        h.read(10 * S, None);
        for id in 0..2 * SLOTS as u32 {
            h.record(client(id, 12 * S));
        }
        assert_eq!(h.read(12 * S, None).fps, 0);
        h.record(client(9_999, 12 * S));
        assert_eq!(h.read(12 * S + 250_000, None).fps, 1);
    }
}
