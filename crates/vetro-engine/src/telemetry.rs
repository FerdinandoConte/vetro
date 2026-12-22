//! Telemetry as JSON lines (ARCHITECTURE sections 10 and 11): per sent frame on the host, and
//! what the client reports on its telemetry stream (its frame times, clock samples and link
//! reports), so one file holds a whole HIL run (`tools/hil`).
//!
//! The session loop hands each record to a bounded channel with `try_send` (never blocks, never
//! allocates); a cold thread formats and writes it. A full channel drops the record and counts
//! it, so a slow disk can never stall the frame path. The writer puts the count in the file
//! (`telemetry_drops`, at the start and whenever it grows), so `tools/hil` sees drops even when
//! the engine is killed (ADR-0018).

use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;
use vetro_protocol::messages::{ClientFrameTimes, ClockSample, LinkFeedback};

/// Records buffered between the frame path and the writer: about 4 s at 120 fps with a client
/// frame record next to every host one, far more than one poll interval.
const RING: usize = 1024;
/// How often the writer drains the channel.
const POLL: Duration = Duration::from_millis(10);

/// Host stage times of one sent frame, host clock in microseconds (same clock as the frame
/// header's `capture_ts_us` and as clock-sync answers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRecord {
    /// Counts sessions from 0 since engine start; frame ids restart at 0 in each session.
    pub session: u32,
    pub frame_id: u32,
    pub keyframe: bool,
    pub capture_us: u64,
    pub encode_start_us: u64,
    pub encode_end_us: u64,
    /// After every datagram of the frame was queued in quinn.
    pub send_us: u64,
    pub encoded_bytes: u32,
    pub datagrams: u32,
    /// Encoder bitrate for this frame (rate control).
    pub bitrate_kbps: u32,
    /// Reed–Solomon parity sent with it.
    pub fec_percent: u8,
}

impl FrameRecord {
    /// One JSON object and a newline. Every field is a number or a bool, so nothing needs
    /// escaping.
    pub fn write_jsonl(&self, w: &mut impl Write) -> io::Result<()> {
        writeln!(
            w,
            r#"{{"type":"host_frame","session":{},"frame_id":{},"keyframe":{},"capture_us":{},"encode_start_us":{},"encode_end_us":{},"send_us":{},"encoded_bytes":{},"datagrams":{},"bitrate_kbps":{},"fec_percent":{}}}"#,
            self.session,
            self.frame_id,
            self.keyframe,
            self.capture_us,
            self.encode_start_us,
            self.encode_end_us,
            self.send_us,
            self.encoded_bytes,
            self.datagrams,
            self.bitrate_kbps,
            self.fec_percent,
        )
    }
}

/// One JSONL line. Client times are in the client clock of that session; `tools/hil` aligns them
/// with the clock samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Host(FrameRecord),
    Client {
        session: u32,
        t: ClientFrameTimes,
    },
    Clock {
        session: u32,
        s: ClockSample,
    },
    /// `host_us`: when the report arrived (host clock).
    Link {
        session: u32,
        host_us: u64,
        fb: LinkFeedback,
    },
    /// One input batch (section 5.4).
    Input(InputRecord),
    /// The client's own count of telemetry records it dropped in this session (cumulative).
    ClientDrops {
        session: u32,
        dropped: u64,
    },
}

/// One injected input batch. `client_us` is its newest event's time (client clock); the other
/// times are the host clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputRecord {
    pub session: u32,
    pub client_us: u64,
    /// The batch was decoded.
    pub recv_us: u64,
    /// Its last injection call returned.
    pub inject_us: u64,
    pub events: u32,
    /// `vetro_input::Counts` of the batch.
    pub frames: u32,
    pub rejected: u32,
    pub errors: u32,
}

impl From<FrameRecord> for Record {
    fn from(r: FrameRecord) -> Self {
        Self::Host(r)
    }
}

impl Record {
    /// One JSON object and a newline; numbers and bools only, nothing needs escaping.
    pub fn write_jsonl(&self, w: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Host(r) => r.write_jsonl(w),
            Self::Client { session, t } => writeln!(
                w,
                r#"{{"type":"client_frame","session":{session},"frame_id":{},"received_us":{},"decode_in_us":{},"decode_out_us":{},"rendered_us":{},"fec_recovered":{}}}"#,
                t.frame_id,
                t.received_us,
                t.decode_in_us,
                t.decode_out_us,
                t.rendered_us,
                t.fec_recovered,
            ),
            Self::Clock { session, s } => writeln!(
                w,
                r#"{{"type":"clock_sample","session":{session},"client_us":{},"offset_us":{},"rtt_us":{}}}"#,
                s.client_us, s.offset_us, s.rtt_us,
            ),
            Self::Link {
                session,
                host_us,
                fb,
            } => writeln!(
                w,
                r#"{{"type":"link_feedback","session":{session},"host_us":{host_us},"interval_us":{},"delay_gradient_us":{},"loss_permille":{},"received_kbps":{},"frames_lost":{}}}"#,
                fb.interval_us,
                fb.delay_gradient_us,
                fb.loss_permille,
                fb.received_kbps,
                fb.frames_lost,
            ),
            Self::Input(r) => writeln!(
                w,
                r#"{{"type":"input","session":{},"client_us":{},"recv_us":{},"inject_us":{},"events":{},"frames":{},"rejected":{},"errors":{}}}"#,
                r.session,
                r.client_us,
                r.recv_us,
                r.inject_us,
                r.events,
                r.frames,
                r.rejected,
                r.errors,
            ),
            Self::ClientDrops { session, dropped } => writeln!(
                w,
                r#"{{"type":"client_telemetry_drops","session":{session},"dropped":{dropped}}}"#
            ),
        }
    }
}

/// The JSONL sink; [`Telemetry::disabled`] when no `--telemetry-out` was given.
pub struct Telemetry {
    rec: Recorder,
    writer: Option<JoinHandle<io::Result<()>>>,
}

/// A handle that records into the same sink from another thread (the input thread).
#[derive(Clone)]
pub struct Recorder {
    tx: Option<SyncSender<Record>>,
    dropped: Arc<AtomicU64>,
}

impl Recorder {
    /// Never blocks, never allocates, takes no lock (the writer polls, see [`write_all`]).
    pub fn record(&self, r: impl Into<Record>) {
        if let Some(tx) = &self.tx
            && let Err(TrySendError::Full(_)) = tx.try_send(r.into())
        {
            self.count_drop();
        }
    }

    /// Counts a record that another bounded queue could not take ([`crate::host_times`]).
    pub fn count_drop(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

impl Telemetry {
    pub fn disabled() -> Self {
        Self {
            rec: Recorder {
                tx: None,
                dropped: Arc::default(),
            },
            writer: None,
        }
    }

    /// Creates (truncates) `path` and starts the writer thread.
    pub fn to_file(path: &Path) -> io::Result<Self> {
        let file = File::create(path)?;
        let (tx, rx) = sync_channel(RING);
        let dropped = Arc::<AtomicU64>::default();
        let counter = Arc::clone(&dropped);
        let writer = std::thread::Builder::new()
            .name("vetro-telemetry".into())
            .spawn(move || write_all(&rx, &counter, BufWriter::new(file)))?;
        Ok(Self {
            rec: Recorder {
                tx: Some(tx),
                dropped,
            },
            writer: Some(writer),
        })
    }

    /// See [`Recorder::record`].
    pub fn record(&self, r: impl Into<Record>) {
        self.rec.record(r);
    }

    /// A handle for another thread. The file is finished once [`Telemetry::finish`] ran and
    /// every handle is gone.
    pub fn recorder(&self) -> Recorder {
        self.rec.clone()
    }

    /// Records dropped because a writer fell behind: this one's, or the client stream's.
    pub fn dropped(&self) -> u64 {
        self.rec.dropped.load(Ordering::Relaxed)
    }

    /// Writes out everything recorded, flushes and stops the writer.
    pub fn finish(mut self) -> io::Result<()> {
        drop(self.rec.tx.take());
        match self.writer.take().map(JoinHandle::join) {
            Some(Ok(res)) => res,
            Some(Err(_)) => Err(io::Error::other("telemetry writer panicked")),
            None => Ok(()),
        }
    }
}

/// Writes records until every sender is gone, flushing after each poll so the file is readable
/// while the engine runs. The writer polls instead of parking in `recv`: with no parked
/// receiver, the frame path's `try_send` takes no lock and makes no wake-up syscall. After each
/// poll it writes the drop count when it changed (and once at the start, so a reader can tell
/// "no drops" from "no counter").
fn write_all(rx: &Receiver<Record>, dropped: &AtomicU64, mut w: impl Write) -> io::Result<()> {
    let mut line = DropLine::default();
    line.write(dropped.load(Ordering::Relaxed), &mut w)?;
    loop {
        std::thread::sleep(POLL);
        loop {
            match rx.try_recv() {
                Ok(r) => r.write_jsonl(&mut w)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    line.write(dropped.load(Ordering::Relaxed), &mut w)?;
                    return w.flush();
                }
            }
        }
        line.write(dropped.load(Ordering::Relaxed), &mut w)?;
        w.flush()?;
    }
}

/// The `telemetry_drops` line, written only when the count differs from the last one written.
#[derive(Default)]
struct DropLine {
    written: Option<u64>,
}

impl DropLine {
    fn write(&mut self, n: u64, w: &mut impl Write) -> io::Result<()> {
        if self.written == Some(n) {
            return Ok(());
        }
        self.written = Some(n);
        writeln!(w, r#"{{"type":"telemetry_drops","dropped":{n}}}"#)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(frame_id: u32) -> FrameRecord {
        FrameRecord {
            session: 3,
            frame_id,
            keyframe: frame_id == 0,
            capture_us: 1_000 + u64::from(frame_id),
            encode_start_us: 1_001,
            encode_end_us: 1_002,
            send_us: 1_003,
            encoded_bytes: 52_083,
            datagrams: 41,
            bitrate_kbps: 50_000,
            fec_percent: 10,
        }
    }

    #[test]
    fn a_record_is_one_json_line() {
        let mut out = Vec::new();
        rec(0).write_jsonl(&mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"type\":\"host_frame\",\"session\":3,\"frame_id\":0,\"keyframe\":true,\"capture_us\":1000,\
             \"encode_start_us\":1001,\"encode_end_us\":1002,\"send_us\":1003,\
             \"encoded_bytes\":52083,\"datagrams\":41,\"bitrate_kbps\":50000,\"fec_percent\":10}\n"
        );
    }

    #[test]
    fn largest_values_stay_on_one_line() {
        let r = FrameRecord {
            frame_id: u32::MAX,
            capture_us: u64::MAX,
            ..rec(1)
        };
        let mut out = Vec::new();
        r.write_jsonl(&mut out).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert_eq!(s.matches('\n').count(), 1);
        assert!(s.contains("\"capture_us\":18446744073709551615,"));
        assert!(s.contains("\"keyframe\":false,"));
    }

    #[test]
    fn client_records_are_one_json_line_each() {
        let recs = [
            Record::Client {
                session: 1,
                t: ClientFrameTimes {
                    frame_id: 7,
                    received_us: 10,
                    decode_in_us: 11,
                    decode_out_us: 12,
                    rendered_us: 13,
                    fec_recovered: 2,
                },
            },
            Record::Clock {
                session: 1,
                s: ClockSample {
                    client_us: 5,
                    offset_us: -4_000_000_000,
                    rtt_us: 900,
                },
            },
            Record::Link {
                session: 1,
                host_us: 99,
                fb: LinkFeedback {
                    interval_us: 100_000,
                    delay_gradient_us: -3,
                    loss_permille: 1000,
                    received_kbps: 8_000,
                    frames_lost: 1,
                },
            },
        ];
        let mut out = Vec::new();
        for r in &recs {
            r.write_jsonl(&mut out).unwrap();
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"type\":\"client_frame\",\"session\":1,\"frame_id\":7,\"received_us\":10,\
             \"decode_in_us\":11,\"decode_out_us\":12,\"rendered_us\":13,\"fec_recovered\":2}\n\
             {\"type\":\"clock_sample\",\"session\":1,\"client_us\":5,\"offset_us\":-4000000000,\
             \"rtt_us\":900}\n\
             {\"type\":\"link_feedback\",\"session\":1,\"host_us\":99,\"interval_us\":100000,\
             \"delay_gradient_us\":-3,\"loss_permille\":1000,\"received_kbps\":8000,\"frames_lost\":1}\n"
        );
    }

    #[test]
    fn file_gets_every_record_in_order() {
        let dir = std::env::temp_dir().join(format!("vetro-tele-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let t = Telemetry::to_file(&path).unwrap();
        for i in 0..100 {
            t.record(rec(i));
        }
        assert_eq!(t.dropped(), 0);
        t.finish().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 101);
        assert_eq!(lines[0], r#"{"type":"telemetry_drops","dropped":0}"#);
        for (i, l) in lines[1..].iter().enumerate() {
            assert!(l.contains(&format!("\"frame_id\":{i},")), "{l}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_input_record_from_another_thread_reaches_the_file() {
        let dir = std::env::temp_dir().join(format!("vetro-tele-in-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.jsonl");
        let t = Telemetry::to_file(&path).unwrap();
        let r = t.recorder();
        std::thread::spawn(move || {
            r.record(Record::Input(InputRecord {
                session: 2,
                client_us: 10,
                recv_us: 20,
                inject_us: 21,
                events: 3,
                frames: 2,
                rejected: 1,
                errors: 0,
            }))
        })
        .join()
        .unwrap();
        t.finish().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"type\":\"telemetry_drops\",\"dropped\":0}\n{\"type\":\"input\",\"session\":2,\"client_us\":10,\"recv_us\":20,\"inject_us\":21,\
             \"events\":3,\"frames\":2,\"rejected\":1,\"errors\":0}\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_full_channel_drop_is_counted_and_reaches_the_file() {
        let (tx, rx) = sync_channel(1);
        let dropped = Arc::new(AtomicU64::new(0));
        let r = Recorder {
            tx: Some(tx),
            dropped: Arc::clone(&dropped),
        };
        // Nothing drains the channel yet: the second record is dropped and counted.
        r.record(rec(0));
        r.record(rec(1));
        let t = Telemetry {
            rec: r,
            writer: None,
        };
        assert_eq!(t.dropped(), 1);
        drop(t);
        let mut out = Vec::new();
        write_all(&rx, &dropped, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2, "unchanged at the end: written once; {text}");
        assert_eq!(lines[0], r#"{"type":"telemetry_drops","dropped":1}"#);
        assert!(lines[1].contains("\"frame_id\":0,"), "{text}");
    }

    #[test]
    fn the_drop_line_is_written_only_when_the_count_changes() {
        let (mut line, mut out) = (DropLine::default(), Vec::new());
        for n in [0, 0, 2, 2, 5] {
            line.write(n, &mut out).unwrap();
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"type\":\"telemetry_drops\",\"dropped\":0}\n\
             {\"type\":\"telemetry_drops\",\"dropped\":2}\n\
             {\"type\":\"telemetry_drops\",\"dropped\":5}\n"
        );
    }

    #[test]
    fn a_client_drop_count_is_one_json_line() {
        let mut out = Vec::new();
        Record::ClientDrops {
            session: 2,
            dropped: 7,
        }
        .write_jsonl(&mut out)
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "{\"type\":\"client_telemetry_drops\",\"session\":2,\"dropped\":7}\n"
        );
    }

    #[test]
    fn disabled_sink_accepts_records() {
        let t = Telemetry::disabled();
        t.record(rec(0));
        assert_eq!(t.dropped(), 0);
        t.finish().unwrap();
    }
}
