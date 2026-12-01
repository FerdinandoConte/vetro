//! Reading the run's files: the engine's telemetry JSONL, the idle-guard JSON and the loopback
//! bench lines. Everything here is untrusted text (a truncated last line after the engine is
//! killed, a hand-edited file): bad lines are counted and skipped, never a panic.

use serde::Deserialize;

/// Longer lines are skipped unread; the engine's longest line is about 300 bytes.
pub const MAX_LINE_BYTES: usize = 1024;
/// Larger files are refused (a 10-minute run at 120 fps is about 50 MB).
pub const MAX_FILE_BYTES: u64 = 256 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct HostFrame {
    pub session: u32,
    pub frame_id: u32,
    pub keyframe: bool,
    pub capture_us: u64,
    pub encode_start_us: u64,
    pub encode_end_us: u64,
    pub send_us: u64,
    pub encoded_bytes: u32,
    pub datagrams: u32,
    pub bitrate_kbps: u32,
    pub fec_percent: u8,
}

/// Client clock of that session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ClientFrame {
    pub session: u32,
    pub frame_id: u32,
    pub received_us: u64,
    pub decode_in_us: u64,
    pub decode_out_us: u64,
    /// 0: unknown (no render callback).
    pub rendered_us: u64,
    pub fec_recovered: u16,
}

/// `host_us ≈ client_us + offset_us`, within `rtt_us / 2`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ClockSample {
    pub session: u32,
    pub client_us: u64,
    pub offset_us: i64,
    pub rtt_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct LinkReport {
    pub session: u32,
    pub host_us: u64,
    pub interval_us: u32,
    pub delay_gradient_us: i32,
    pub loss_permille: u16,
    pub received_kbps: u32,
    pub frames_lost: u32,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    HostFrame(HostFrame),
    ClientFrame(ClientFrame),
    ClockSample(ClockSample),
    LinkFeedback(LinkReport),
}

#[derive(Debug, Default, PartialEq)]
pub struct Telemetry {
    pub host: Vec<HostFrame>,
    pub client: Vec<ClientFrame>,
    pub clock: Vec<ClockSample>,
    pub link: Vec<LinkReport>,
    /// Lines that were too long, malformed or of an unknown type.
    pub skipped: usize,
}

/// PowerShell 5.1 writes UTF-8 with a byte-order mark.
fn strip_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

pub fn telemetry(text: &str) -> Telemetry {
    let mut t = Telemetry::default();
    for line in strip_bom(text).lines().map(str::trim) {
        if line.is_empty() {
            continue;
        }
        if line.len() > MAX_LINE_BYTES {
            t.skipped += 1;
            continue;
        }
        match serde_json::from_str::<Line>(line) {
            Ok(Line::HostFrame(r)) => t.host.push(r),
            Ok(Line::ClientFrame(r)) => t.client.push(r),
            Ok(Line::ClockSample(r)) => t.clock.push(r),
            Ok(Line::LinkFeedback(r)) => t.link.push(r),
            Err(_) => t.skipped += 1,
        }
    }
    t
}

/// The fields of `tools/idle-guard.ps1`'s output that decide whether a run is valid.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Guard {
    pub idle_minutes: f64,
    pub on_ac: bool,
    pub cpu_load_pct: f64,
    pub policy: Policy,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Policy {
    pub bench_ok: bool,
}

pub fn guard(text: &str) -> Result<Guard, String> {
    let text = strip_bom(text);
    if text.len() > 64 * MAX_LINE_BYTES {
        return Err("idle-guard output too long".into());
    }
    serde_json::from_str(text).map_err(|e| format!("idle-guard output: {e}"))
}

/// One mode of `loopback_bench` (`crates/vetro-transport/examples`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Bench {
    pub os: String,
    pub mode: String,
    pub frames: u32,
    pub received: u64,
    pub lost: u64,
    pub p50_us: Option<u64>,
    pub p99_us: Option<u64>,
}

/// The JSON lines of a bench's output; other lines (the readable ones, adb noise) are ignored.
/// Only modes `quic`/`udp` and short alphanumeric OS names are kept, since both end up in the
/// Markdown.
pub fn bench(text: &str) -> Vec<Bench> {
    strip_bom(text)
        .lines()
        .map(str::trim)
        .filter(|l| l.len() <= MAX_LINE_BYTES && l.starts_with(r#"{"bench":"loopback""#))
        .filter_map(|l| serde_json::from_str::<Bench>(l).ok())
        .filter(|b| {
            matches!(b.mode.as_str(), "quic" | "udp")
                && !b.os.is_empty()
                && b.os.len() <= 16
                && b.os.bytes().all(|c| c.is_ascii_alphanumeric())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HOST: &str = r#"{"type":"host_frame","session":0,"frame_id":1,"keyframe":true,"capture_us":10,"encode_start_us":11,"encode_end_us":12,"send_us":13,"encoded_bytes":500,"datagrams":1,"bitrate_kbps":50000,"fec_percent":0}"#;

    #[test]
    fn every_line_type_is_read_and_bad_lines_are_counted() {
        let text = format!(
            "\u{feff}{HOST}\r\n\
             {{\"type\":\"client_frame\",\"session\":0,\"frame_id\":1,\"received_us\":5,\"decode_in_us\":6,\"decode_out_us\":7,\"rendered_us\":8,\"fec_recovered\":0}}\n\
             {{\"type\":\"clock_sample\",\"session\":0,\"client_us\":4,\"offset_us\":-3,\"rtt_us\":900}}\n\
             {{\"type\":\"link_feedback\",\"session\":0,\"host_us\":9,\"interval_us\":100000,\"delay_gradient_us\":-2,\"loss_permille\":3,\"received_kbps\":7000,\"frames_lost\":0}}\n\
             \n\
             {{\"type\":\"cursor\",\"x\":1}}\n\
             {{\"type\":\"host_frame\",\"session\":0,\"frame_id\":2,\"keyfr"
        );
        let t = telemetry(&text);
        assert_eq!(t.host.len(), 1);
        assert!(t.host[0].keyframe);
        assert_eq!(t.client[0].rendered_us, 8);
        assert_eq!(t.clock[0].offset_us, -3);
        assert_eq!(t.link[0].delay_gradient_us, -2);
        assert_eq!(t.skipped, 2, "unknown type and truncated last line");
    }

    #[test]
    fn unknown_fields_are_ignored_for_later_engines() {
        let line = HOST.replace("\"fec_percent\":0", "\"fec_percent\":0,\"new_field\":[1,2]");
        assert_eq!(telemetry(&line).host.len(), 1);
    }

    #[test]
    fn a_line_over_the_limit_is_skipped() {
        let long = HOST.replace(
            "\"session\":0",
            &format!("\"pad\":\"{}\",\"session\":0", "x".repeat(MAX_LINE_BYTES)),
        );
        let t = telemetry(&long);
        assert_eq!((t.host.len(), t.skipped), (0, 1));
    }

    #[test]
    fn guard_output_is_read_with_bom_and_powershell_spacing() {
        let g = guard(
            "\u{feff}{\r\n    \"checked_at\":  \"2026-12-01T03:05:09+01:00\",\r\n    \"idle_minutes\":  23.6,\r\n    \"on_ac\":  true,\r\n    \"free_ram_gb\":  2.96,\r\n    \"cpu_load_pct\":  3,\r\n    \"policy\":  { \"mode\": \"idle\", \"max_jobs\": 16, \"priority\": \"normal\", \"pause\": false, \"bench_ok\": true }\r\n}",
        )
        .unwrap();
        assert!(g.policy.bench_ok && g.on_ac);
        assert_eq!(g.cpu_load_pct, 3.0);
        assert!(guard("not json").is_err());
    }

    #[test]
    fn bench_keeps_only_valid_json_lines() {
        let text = "quic: frames=10\n\
            {\"bench\":\"loopback\",\"os\":\"android\",\"mode\":\"quic\",\"frames\":10,\"bytes\":1,\"datagram\":1200,\"received\":10,\"lost\":0,\"send_errors\":0,\"p50_us\":100,\"p95_us\":150,\"p99_us\":200,\"max_us\":300}\r\n\
            {\"bench\":\"loopback\",\"os\":\"an droid\",\"mode\":\"quic\",\"frames\":10,\"received\":10,\"lost\":0,\"p50_us\":1,\"p99_us\":2}\n\
            {\"bench\":\"loopback\",\"os\":\"windows\",\"mode\":\"tcp\",\"frames\":10,\"received\":10,\"lost\":0,\"p50_us\":1,\"p99_us\":2}\n\
            {\"bench\":\"loopback\",\"os\":\"windows\",\"mode\":\"udp\",\"frames\":10,\"received\":0,\"lost\":10,\"p50_us\":null,\"p99_us\":null}\n";
        let b = bench(text);
        assert_eq!(b.len(), 2);
        assert_eq!((b[0].os.as_str(), b[0].p99_us), ("android", Some(200)));
        assert_eq!((b[1].mode.as_str(), b[1].p99_us), ("udp", None));
    }

    proptest! {
        #[test]
        fn any_text_never_panics_and_counts_add_up(text in "\\PC{0,400}") {
            let t = telemetry(&text);
            let lines = text.strip_prefix('\u{feff}').unwrap_or(&text).lines().filter(|l| !l.trim().is_empty()).count();
            prop_assert_eq!(t.host.len() + t.client.len() + t.clock.len() + t.link.len() + t.skipped, lines);
            let _ = guard(&text);
            let _ = bench(&text);
        }

        #[test]
        // A newline would make two lines; the test above covers counting those.
        fn mutated_lines_never_panic(cut in 0usize..300, byte in any::<u8>().prop_filter("one line", |b| *b != b'\n')) {
            let mut b = HOST.as_bytes().to_vec();
            let i = cut.min(b.len() - 1);
            b[i] = byte;
            let text = String::from_utf8_lossy(&b);
            let t = telemetry(&text);
            prop_assert_eq!(t.host.len() + t.skipped, 1);
        }
    }
}
