//! Regression properties for fixed bugs (#131) that need the crate's private types. One test per
//! bug in `docs/quality/bug-regressions.md`; each fails on the code before its fix.

use crate::{Config, Control, Engine, PairingLease, Sent};
use proptest::prelude::*;
use vetro_protocol::messages::LINK_FEEDBACK_INTERVAL_US;
use vetro_transport::{Fingerprint, Identity};

/// What happens to the pairing window, in any order.
#[derive(Debug, Clone, Copy)]
enum Op {
    /// Tray `n` (an IPC connection) opens a window: `pairing.start`.
    Start(usize),
    /// Tray `n` ends or sends `pairing.stop`: its lease is released.
    Release(usize),
    /// `--pair` opens a window (no lease).
    Pair,
    /// A tablet redeems the open token and its device is saved.
    Redeem,
    /// A token is redeemed, tray `n` opens a window while the device is still being saved, then
    /// the save ends.
    RedeemWhileOpening(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..3usize).prop_map(Op::Start),
        (0..3usize).prop_map(Op::Release),
        Just(Op::Pair),
        Just(Op::Redeem),
        (0..3usize).prop_map(Op::RedeemWhileOpening),
    ]
}

/// The expected state: the open window's number, and the window each tray's lease names.
#[derive(Default)]
struct Model {
    next: u32,
    window: Option<u32>,
    leases: [Option<(PairingLease, u32)>; 3],
}

impl Model {
    fn opened(&mut self) -> u32 {
        self.next += 1;
        self.window = Some(self.next);
        self.next
    }

    fn start(&mut self, control: &Control, n: usize) {
        let (_, lease) = control.start_pairing().unwrap();
        let id = self.opened();
        self.leases[n] = Some((lease, id));
    }
}

/// #175: input stops with the unpair itself. The session loop can be busy for a second or two
/// before it closes the session, so the input thread asks this check before every batch.
#[tokio::test]
async fn only_the_unpaired_device_fails_the_input_check_and_at_once() {
    let [a, b] = [1, 2].map(|n| Fingerprint([n; 32]));
    let file = std::env::temp_dir().join(format!("vetro-175-{}.json", std::process::id()));
    crate::paired::save(&file, &[a, b]).unwrap();
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        paired_file: Some(file.clone()),
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
    let (mut is_a, mut is_b) = (engine.shared.paired_check(a), engine.shared.paired_check(b));
    assert!(is_a() && is_b());
    assert!(engine.control().unpair(&a).await.unwrap());
    assert!(!is_a());
    assert!(!is_a(), "and it stays so");
    assert!(is_b(), "the other device goes on");
    std::fs::remove_file(file).unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// #26 (PR #61), both bugs: whatever the interleaving of trays opening and releasing
    /// windows, `--pair` and redeemed tokens, (1) the tray shows a window exactly when the host
    /// holds a live token, and (2) that is exactly when the newest window was neither released
    /// by the tray that opened it nor redeemed. Before the fix a tray that ended left its window
    /// and token open (a security bug), and the save of a redeemed token closed a window opened
    /// meanwhile in the status only, leaving its token live behind a UI that showed none.
    #[test]
    fn the_pairing_window_is_open_exactly_while_its_opener_holds_it(
        ops in proptest::collection::vec(op(), 1..24),
    ) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let cfg = Config { bind: "127.0.0.1:0".parse().unwrap(), ..Config::default() };
            let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
            let control = engine.control();
            let mut m = Model::default();
            for (i, op) in ops.iter().enumerate() {
                match *op {
                    Op::Start(n) => m.start(&control, n),
                    Op::Release(n) => {
                        if let Some((lease, id)) = m.leases[n].take() {
                            control.release_pairing(lease);
                            if m.window == Some(id) {
                                m.window = None;
                            }
                        }
                    }
                    Op::Pair => {
                        engine.start_pairing().unwrap();
                        m.opened();
                    }
                    Op::Redeem => {
                        if m.window.take().is_some() {
                            control.0.host.stop_pairing();
                            control.0.token_used();
                        }
                    }
                    Op::RedeemWhileOpening(n) => {
                        control.0.host.stop_pairing();
                        m.start(&control, n);
                        control.0.token_used();
                    }
                }
                let why = format!("after step {i} of {ops:?}");
                prop_assert_eq!(control.status().pairing, m.window.is_some(), "status {}", why);
                prop_assert_eq!(control.0.host.pairing_open(), m.window.is_some(), "token {}", why);
            }
            Ok::<(), TestCaseError>(())
        })?;
    }

    /// #52 (PR #62): the sent rate a report sees. A report within half an interval of the last
    /// measurement (several drained at once after a stall of the session loop) gets that
    /// measurement again; any later one measures the bytes since then over the time since then.
    /// Before the fix every report measured its own window, so the reports drained after the
    /// first read about 0 sent and looked app-limited.
    #[test]
    fn reports_drained_together_share_the_last_sent_rate(
        steps in proptest::collection::vec((0u64..300_000, 0u64..500_000), 1..64),
    ) {
        let mut sent = Sent::new(0);
        let (mut now, mut measured_at, mut bytes, mut last) = (0u64, 0u64, 0u64, 0u32);
        for (dt, b) in steps {
            now += dt;
            sent.bytes += b;
            bytes += b;
            let want = if now - measured_at >= u64::from(LINK_FEEDBACK_INTERVAL_US / 2) {
                let kbps = u32::try_from(bytes * 8_000 / (now - measured_at)).unwrap_or(u32::MAX);
                (measured_at, bytes) = (now, 0);
                kbps
            } else {
                last
            };
            prop_assert_eq!(sent.kbps(now), want, "at {} µs", now);
            last = want;
        }
    }
}
