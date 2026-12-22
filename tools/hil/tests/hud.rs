//! The tablet's HUD and this harness give the same figures for the same frames (#168).

use vetro_client::clock::ClockEstimate;
use vetro_client::hud::{Hud, Record};
use vetro_hil::analyze::analyze;
use vetro_hil::parse::{ClientFrame, ClockSample, HostFrame, Telemetry};
use vetro_protocol::messages::{ClientFrameTimes, HostFrameTimes};

/// Host clock − client clock.
const OFFSET_US: u64 = 3_000_000_000;

#[test]
fn the_hud_and_the_harness_agree_on_every_stage() {
    // Any spread of durations will do, as long as p50 and p99 differ (a fixed LCG).
    let mut seed = 1u64;
    let mut up_to = |max: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        1 + (seed >> 33) % max
    };
    let hud = Hud::default();
    hud.read(4_000_000, None);
    let mut t = Telemetry::default();
    for frame_id in 0..480u32 {
        let capture_us = OFFSET_US + 1_000_000 + u64::from(frame_id) * 8_333;
        let encode_start_us = capture_us + up_to(2_000);
        let encode_end_us = encode_start_us + up_to(9_000);
        let send_us = encode_end_us + up_to(300);
        let received_us = send_us + up_to(30_000) - OFFSET_US;
        let decode_in_us = received_us + up_to(200);
        let decode_out_us = decode_in_us + up_to(12_000);
        // Now and then the render time is unknown.
        let rendered_us = if frame_id % 50 == 7 {
            0
        } else {
            decode_out_us + up_to(8_000)
        };
        t.host.push(HostFrame {
            session: 0,
            frame_id,
            keyframe: frame_id == 0,
            capture_us,
            encode_start_us,
            encode_end_us,
            send_us,
            encoded_bytes: 50_000,
            datagrams: 40,
            bitrate_kbps: 50_000,
            fec_percent: 0,
        });
        t.client.push(ClientFrame {
            session: 0,
            frame_id,
            received_us,
            decode_in_us,
            decode_out_us,
            rendered_us,
            fec_recovered: 0,
        });
        hud.record(Record::Host(HostFrameTimes {
            frame_id,
            capture_us,
            encode_start_us,
            encode_end_us,
            send_us,
            encoded_bytes: 50_000,
        }));
        hud.record(Record::Client {
            capture_us,
            times: ClientFrameTimes {
                frame_id,
                received_us,
                decode_in_us,
                decode_out_us,
                rendered_us,
                fec_recovered: 0,
            },
        });
    }
    let (offset_us, rtt_us) = (OFFSET_US as i64, 400);
    t.clock.push(ClockSample {
        session: 0,
        client_us: 1_000_000,
        offset_us,
        rtt_us,
    });

    let harness = analyze(&t, 0).stages;
    let hud = hud.read(5_000_000, Some(ClockEstimate { offset_us, rtt_us }));
    for (name, shown) in hud.stages {
        let (_, want) = harness.iter().find(|(n, _)| *n == name).unwrap();
        let (want, (p50, p99)) = (want.unwrap(), shown.unwrap());
        assert!(p50 < p99, "{name}");
        assert!((p50 - want.p50).abs() < 1e-6, "{name} p50 {p50} {want:?}");
        assert!((p99 - want.p99).abs() < 1e-6, "{name} p99 {p99} {want:?}");
    }
}
