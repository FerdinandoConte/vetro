//! The `vetro-hil` program on run folders like the ones `run-hil.ps1` writes: exit codes and the
//! files it leaves, which the script and the performance gate (ADR-0018) act on.

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BEHIND: u64 = 3_000_000_000;

/// 10 s of `gpu-bars` at 100 fps with a perfect clock; `transport_us` on the network.
fn run_folder(root: &Path, name: &str, link: &str, commit: &str, transport_us: u64) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let run = format!(
        r#"{{"date":"2026-12-22","commit":"{commit}","transport":"{link}","pattern":"gpu-bars"}}"#
    );
    std::fs::write(dir.join("run.json"), run).unwrap();
    for g in ["guard-start.json", "guard-end.json"] {
        let ok = r#"{"idle_minutes":12,"on_ac":true,"cpu_load_pct":4,"free_ram_gb":5,"policy":{"bench_ok":true}}"#;
        std::fs::write(dir.join(g), ok).unwrap();
    }
    let mut t = String::from("{\"type\":\"telemetry_drops\",\"dropped\":0}\n");
    t += "{\"type\":\"client_telemetry_drops\",\"session\":0,\"dropped\":0}\n";
    for i in 0..1000u64 {
        let c = BEHIND + 1_000_000 + i * 10_000;
        writeln!(
            t,
            r#"{{"type":"host_frame","session":0,"frame_id":{i},"keyframe":{},"capture_us":{c},"encode_start_us":{},"encode_end_us":{},"send_us":{},"encoded_bytes":50000,"datagrams":40,"bitrate_kbps":50000,"fec_percent":0}}"#,
            i == 0, c + 1_000, c + 4_000, c + 4_100
        )
        .unwrap();
        let r = c + 4_100 + transport_us - BEHIND;
        writeln!(
            t,
            r#"{{"type":"client_frame","session":0,"frame_id":{i},"received_us":{r},"decode_in_us":{},"decode_out_us":{},"rendered_us":{},"fec_recovered":0}}"#,
            r + 200, r + 4_200, r + 6_200
        )
        .unwrap();
        if i % 100 == 0 {
            let at = c - BEHIND;
            writeln!(
                t,
                r#"{{"type":"clock_sample","session":0,"client_us":{at},"offset_us":{BEHIND},"rtt_us":400}}"#
            )
            .unwrap();
        }
    }
    std::fs::write(dir.join("telemetry.jsonl"), t).unwrap();
    dir
}

fn hil(args: &[&Path]) -> (Option<i32>, Output) {
    let out = Command::new(env!("CARGO_BIN_EXE_vetro-hil"))
        .args(args)
        .output()
        .unwrap();
    (out.status.code(), out)
}

#[test]
fn exit_codes_and_files_follow_the_gate() {
    let root = std::env::temp_dir().join(format!("vetro-hil-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let p = Path::new;
    let (run, baseline, write) = (p("--run"), p("--baseline"), p("--write-baseline"));

    let good = run_folder(&root, "good", "wifi", "abc1234", 1_000);
    let (code, out) = hil(&[run, &good]);
    assert_eq!(code, Some(0), "{out:?}");
    let summary = std::fs::read_to_string(good.join("summary.md")).unwrap();
    assert!(
        summary.contains("Wi-Fi") && summary.contains("| transport | 800 |"),
        "{summary}"
    );
    assert_eq!(String::from_utf8(out.stdout).unwrap(), summary);
    assert!(!good.join("failing.json").exists());

    // Over the SLO cap: a rerun is asked for, and only the same failure again is a FAIL.
    let slow = run_folder(&root, "slow", "wifi", "abc1234", 100_000);
    assert_eq!(hil(&[run, &slow]).0, Some(3));
    let failing = slow.join("failing.json");
    assert!(
        std::fs::read_to_string(&failing)
            .unwrap()
            .contains("cap:p50")
    );
    assert_eq!(hil(&[run, &slow, p("--confirm"), &failing]).0, Some(1));
    assert_eq!(
        hil(&[run, &good, p("--confirm"), &failing]).0,
        Some(0),
        "flaky"
    );
    let other = run_folder(&root, "other", "wifi", "def5678", 100_000);
    assert_eq!(
        hil(&[run, &other, p("--confirm"), &failing]).0,
        Some(2),
        "another commit"
    );
    assert_eq!(hil(&[run, &root.join("none")]).0, Some(2), "no such folder");

    // Five good runs make a baseline; four are too few, one from uncommitted code is refused.
    let empty = root.join("empty.json");
    std::fs::write(
        &empty,
        r#"{"schema":2,"about":"test","usb":null,"wifi":null}"#,
    )
    .unwrap();
    let new = root.join("new.json");
    let runs: Vec<PathBuf> = (0..5)
        .map(|i| run_folder(&root, &format!("b{i}"), "wifi", "abc1234", 1_000))
        .collect();
    let dirty = run_folder(&root, "dirty", "wifi", "abc1234-dirty", 1_000);
    let offer = |runs: &[PathBuf]| {
        let mut args: Vec<&Path> = vec![write, &new, baseline, &empty];
        args.extend(runs.iter().flat_map(|r| [run, r.as_path()]));
        hil(&args).0
    };
    assert_eq!(offer(&runs[..4]), Some(3));
    assert_eq!(offer(&[dirty]), Some(2));
    assert!(!new.exists());
    assert_eq!(offer(&runs), Some(0));
    let written = std::fs::read_to_string(&new).unwrap();
    assert!(written.contains(r#""commit": "abc1234""#) && written.contains(r#""usb": null"#));
    // The same run passes against it; a slower one asks for a rerun without breaking the cap.
    assert_eq!(hil(&[run, &good, baseline, &new]).0, Some(0));
    let slower = run_folder(&root, "slower", "wifi", "abc1234", 11_000);
    assert_eq!(hil(&[run, &slower, baseline, &new]).0, Some(3));

    // USB is measured, not gated yet (M1-14).
    let usb = run_folder(&root, "usb", "usb", "abc1234", 100_000);
    assert_eq!(hil(&[run, &usb]).0, Some(0));
    std::fs::remove_dir_all(&root).unwrap();
}
