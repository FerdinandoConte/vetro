//! The cross-device probe of ADR-0006 over 127.0.0.1: both ends of `examples/loopback_bench.rs`
//! as two processes, and `vetro-hil` reading what they print.

use std::process::Command;
use vetro_hil::probe::{Check, read};

#[test]
fn the_probe_measures_both_transports_over_loopback() {
    // target/<profile>/deps/<this test> -> target/<profile>/examples/loopback_bench
    let me = std::env::current_exe().unwrap();
    let bench = me
        .parent()
        .and_then(|deps| deps.parent())
        .unwrap()
        .join("examples")
        .join(format!("loopback_bench{}", std::env::consts::EXE_SUFFIX));
    let out = Command::new(&bench)
        .args(["probe", "127.0.0.1", "14", "20000"])
        .arg(&bench)
        .output()
        .expect("the example is built by a plain `cargo test`");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let p = read(&text);
    println!("{p:?}");
    // 14 s are three pairs, the first one a warm-up: too few for a verdict.
    assert_eq!((p.pairs, p.compared, p.check), (2, 2, Check::Incomplete));
    for side in [&p.quic, &p.udp] {
        assert_eq!(side.sent, 480);
        assert!(side.received > 240, "{side:?}");
        // The clocks were put together: the same machine, so no frame arrives before it left.
        assert!(side.time.unwrap().p50 > 0.0, "{side:?}");
    }
}
