//! Contract with the engine: whatever `vetro_engine::telemetry` writes, the harness reads back
//! unchanged.

use proptest::prelude::*;
use vetro_engine::telemetry::{FrameRecord, Record};
use vetro_hil::parse;
use vetro_protocol::messages::{ClientFrameTimes, ClockSample, LinkFeedback};

fn line(r: &Record) -> String {
    let mut out = Vec::new();
    r.write_jsonl(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

proptest! {
    #[test]
    fn host_frames_round_trip(
        session: u32, frame_id: u32, keyframe: bool,
        times in any::<[u64; 4]>(), encoded_bytes: u32, datagrams: u32, bitrate_kbps: u32, fec_percent: u8,
    ) {
        let r = FrameRecord {
            session, frame_id, keyframe,
            capture_us: times[0], encode_start_us: times[1], encode_end_us: times[2], send_us: times[3],
            encoded_bytes, datagrams, bitrate_kbps, fec_percent,
        };
        let text = line(&r.into());
        prop_assert!(text.len() <= parse::MAX_LINE_BYTES);
        let t = parse::telemetry(&text);
        prop_assert_eq!(t.skipped, 0);
        let h = t.host[0];
        prop_assert_eq!(
            (h.session, h.frame_id, h.keyframe, h.capture_us, h.encode_start_us, h.encode_end_us, h.send_us),
            (session, frame_id, keyframe, times[0], times[1], times[2], times[3])
        );
        prop_assert_eq!((h.encoded_bytes, h.datagrams, h.bitrate_kbps, h.fec_percent), (encoded_bytes, datagrams, bitrate_kbps, fec_percent));
    }

    #[test]
    fn client_records_round_trip(
        session: u32, frame_id: u32, times in any::<[u64; 4]>(), fec_recovered: u16,
        client_us: u64, offset_us: i64, rtt_us: u64,
        host_us: u64, interval_us: u32, delay_gradient_us: i32, loss_permille in 0u16..=1000, received_kbps: u32, frames_lost: u32,
    ) {
        let recs = [
            Record::Client { session, t: ClientFrameTimes {
                frame_id, received_us: times[0], decode_in_us: times[1], decode_out_us: times[2], rendered_us: times[3], fec_recovered,
            } },
            Record::Clock { session, s: ClockSample { client_us, offset_us, rtt_us } },
            Record::Link { session, host_us, fb: LinkFeedback { interval_us, delay_gradient_us, loss_permille, received_kbps, frames_lost } },
        ];
        let text: String = recs.iter().map(line).collect();
        let t = parse::telemetry(&text);
        prop_assert_eq!(t.skipped, 0);
        let c = t.client[0];
        prop_assert_eq!(
            (c.session, c.frame_id, c.received_us, c.decode_in_us, c.decode_out_us, c.rendered_us, c.fec_recovered),
            (session, frame_id, times[0], times[1], times[2], times[3], fec_recovered)
        );
        let s = t.clock[0];
        prop_assert_eq!((s.session, s.client_us, s.offset_us, s.rtt_us), (session, client_us, offset_us, rtt_us));
        let l = t.link[0];
        prop_assert_eq!(
            (l.session, l.host_us, l.interval_us, l.delay_gradient_us, l.loss_permille, l.received_kbps, l.frames_lost),
            (session, host_us, interval_us, delay_gradient_us, loss_permille, received_kbps, frames_lost)
        );
    }
}

#[test]
fn copied_schedule_and_timeout_match_the_engine() {
    use vetro_engine::source;
    use vetro_hil::analyze;
    assert_eq!(analyze::SCRIPT_PHASE_US, source::SCRIPT_PHASE_US);
    assert_eq!(analyze::TRAIL_US, source::TRAIL_US);
    assert_eq!(analyze::SILENCE_US, vetro_encode::rate::FEEDBACK_TIMEOUT_US);
    for t in (0..100).map(|i| i * analyze::SCRIPT_PHASE_US / 4) {
        for t in [t.saturating_sub(1), t] {
            assert_eq!(
                analyze::script_moving(t),
                source::script_moving(t),
                "{t} µs"
            );
        }
    }
}

/// The summary's "not app-limited" is rate control's own rule: a congested report cuts exactly
/// when it is not app-limited.
#[test]
fn app_limited_matches_rate_control() {
    use vetro_encode::rate::RateController;
    for sent in [0, 14_000, 24_999, 25_000, 25_001, 50_000, 80_000] {
        let congested = LinkFeedback {
            interval_us: 100_000,
            delay_gradient_us: 10_000,
            loss_permille: 0,
            received_kbps: 40_000,
            frames_lost: 0,
        };
        let d = RateController::new(50_000, true).on_feedback(&congested, 10_000_000, sent);
        assert_eq!(
            vetro_hil::analyze::app_limited(u64::from(sent), 50_000),
            d.bitrate_kbps.is_none(),
            "{sent} kbit/s"
        );
    }
}

#[test]
fn both_drop_counters_round_trip() {
    use vetro_engine::telemetry::Telemetry;
    let dir = std::env::temp_dir().join(format!("vetro-hil-drops-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.jsonl");
    let t = Telemetry::to_file(&path).unwrap();
    t.record(Record::ClientDrops {
        session: 4,
        dropped: 17,
    });
    t.finish().unwrap();
    let parsed = parse::telemetry(&std::fs::read_to_string(&path).unwrap());
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(parsed.skipped, 0);
    assert_eq!(
        parsed.host_drops,
        Some(0),
        "the engine's counter opens the file"
    );
    assert_eq!(parsed.client_drops.get(&4), Some(&17));
}
