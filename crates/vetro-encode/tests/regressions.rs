//! Regression properties for fixed bugs (#131). One test per bug in
//! `docs/quality/bug-regressions.md`; each fails on the code before its fix.

use proptest::prelude::*;
use vetro_encode::rate::{RateController, SLOW_INCREASE_INTERVAL_US};
use vetro_protocol::messages::{LINK_FEEDBACK_INTERVAL_US, LinkFeedback};

proptest! {
    /// #52 (PR #62): on an encoder without a live retarget (QSV, AMF, MF) every bitrate change
    /// is a new encoder and an IDR. Whatever the reports (any delay, loss, rate, any spacing,
    /// including calm ones arriving just past the timeout), a silence cut comes at least
    /// `SLOW_INCREASE_INTERVAL_US` after the last applied change of any kind. Before the fix a
    /// silence cut came every feedback timeout (an IDR every 500 ms) and right after an overuse
    /// cut.
    #[test]
    fn a_slow_encoder_takes_a_silence_cut_only_five_seconds_after_any_change(
        max_kbps in 2_000u32..200_000,
        events in proptest::collection::vec(
            (1u64..1_200_000, prop::option::weighted(0.3, (-6_000i32..6_000, 0u16..300, 0u32..400_000))),
            1..300,
        ),
    ) {
        let mut rc = RateController::new(max_kbps, false);
        // Like the engine's clock, the timeline starts well after the controller's zero.
        let mut now = 10_000_000u64;
        let mut last_change: Option<u64> = None;
        for (dt, report) in events {
            now += dt;
            if let Some((delay_gradient_us, loss_permille, received_kbps)) = report {
                let fb = LinkFeedback {
                    interval_us: LINK_FEEDBACK_INTERVAL_US,
                    delay_gradient_us,
                    loss_permille,
                    received_kbps,
                    frames_lost: 0,
                };
                let sent = rc.bitrate_kbps();
                if rc.on_feedback(&fb, now, sent).bitrate_kbps.is_some() {
                    last_change = Some(now);
                }
            }
            if let Some(kbps) = rc.on_silence(now) {
                if let Some(last) = last_change {
                    prop_assert!(
                        now >= last + SLOW_INCREASE_INTERVAL_US,
                        "silence cut to {} kbps {} µs after the last change",
                        kbps, now - last
                    );
                }
                last_change = Some(now);
            }
        }
    }
}
