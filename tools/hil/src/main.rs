//! `vetro-hil`: telemetry JSONL + idle-guard checks + loopback benches → Markdown summary and
//! the performance gate. Exit code: 0 pass, noisy or no baseline yet; 1 the gate failed;
//! 2 usage or input error.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use vetro_hil::analyze::{self, Transport, Verdict};
use vetro_hil::parse::{self, MAX_FILE_BYTES};
use vetro_hil::report::{self, Run};

const USAGE: &str = "\
usage: vetro-hil --telemetry <file.jsonl> --transport usb|wifi --baseline <baseline.json>
                 [--guard <idle-guard.json>]... [--bench <loopback_bench output>]...
                 [--date <text>] [--commit <text>] [--device <text>] [--pattern <text>]
                 [--warmup-ms <n>] [--out <summary.md>] [--write-baseline <baseline.json>]

  --guard           idle-guard output taken before and after the run; any check that is not
                    bench_ok makes the run NOISY (never gated)
  --bench           loopback_bench output (PC and tablet) for the ADR-0006 exit check
  --pattern         the engine's --test-pattern (default gpu-bars); scripted adds the
                    per-phase section, and only gpu-bars runs gate or write the baseline
  --warmup-ms       leave each session's first frames out of the stage percentiles (default 2000)
  --write-baseline  store this run's percentiles as the new baseline (valid runs only)

exit code: 0 pass, noisy or no baseline yet; 1 performance gate failed; 2 usage or input error";

#[derive(Default)]
struct Args {
    telemetry: Option<PathBuf>,
    transport: Option<Transport>,
    baseline: Option<PathBuf>,
    guards: Vec<PathBuf>,
    benches: Vec<PathBuf>,
    date: String,
    commit: String,
    device: String,
    pattern: String,
    warmup_ms: u64,
    out: Option<PathBuf>,
    write_baseline: Option<PathBuf>,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        warmup_ms: 2_000,
        pattern: analyze::GATED_PATTERN.into(),
        ..Args::default()
    };
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--telemetry" => a.telemetry = Some(value()?.into()),
            "--transport" => {
                a.transport = Some(Transport::parse(&value()?).ok_or("--transport: usb or wifi")?)
            }
            "--baseline" => a.baseline = Some(value()?.into()),
            "--guard" => a.guards.push(value()?.into()),
            "--bench" => a.benches.push(value()?.into()),
            "--date" => a.date = value()?,
            "--commit" => a.commit = value()?,
            "--device" => a.device = value()?,
            "--pattern" => a.pattern = value()?,
            "--warmup-ms" => a.warmup_ms = value()?.parse().map_err(|_| "--warmup-ms: a number")?,
            "--out" => a.out = Some(value()?.into()),
            "--write-baseline" => a.write_baseline = Some(value()?.into()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.write_baseline.is_some() && a.pattern != analyze::GATED_PATTERN {
        return Err(format!(
            "--write-baseline needs --pattern {}",
            analyze::GATED_PATTERN
        ));
    }
    Ok(a)
}

fn read(path: &Path) -> Result<String, String> {
    let len = std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .len();
    if len > MAX_FILE_BYTES {
        return Err(format!(
            "{}: larger than {MAX_FILE_BYTES} bytes",
            path.display()
        ));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // A killed engine can cut a line mid-character; the parser skips that line.
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn run(a: Args) -> Result<bool, String> {
    let (Some(telemetry), Some(transport), Some(baseline_path)) =
        (&a.telemetry, a.transport, &a.baseline)
    else {
        return Err("--telemetry, --transport and --baseline are required".into());
    };
    let t = parse::telemetry(&read(telemetry)?);
    let baseline: serde_json::Value =
        serde_json::from_str(read(baseline_path)?.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("{}: {e}", baseline_path.display()))?;
    if baseline["schema"] != 1 {
        return Err(format!("{}: schema 1 expected", baseline_path.display()));
    }
    let guards = a
        .guards
        .iter()
        .map(|p| read(p).and_then(|s| parse::guard(&s)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut benches = Vec::new();
    for p in &a.benches {
        benches.extend(parse::bench(&read(p)?));
    }

    let warmup_us = a.warmup_ms.saturating_mul(1000);
    let analysis = analyze::analyze(&t, warmup_us);
    let valid = analyze::valid(&guards);
    let (verdict, rows) = analyze::gate(valid, &analysis.stages, &baseline, transport);
    let verdict = analyze::for_pattern(verdict, &a.pattern);
    let quic = analyze::quic_overhead(&benches);
    let info = Run {
        transport,
        date: &a.date,
        commit: &a.commit,
        device: &a.device,
        pattern: &a.pattern,
    };
    let scripted = (a.pattern == "scripted").then(|| analyze::scripted(&t, warmup_us));
    let md = report::render(
        &info,
        &guards,
        &analysis,
        scripted.as_ref(),
        verdict,
        &rows,
        &quic,
    );
    match &a.out {
        Some(p) => std::fs::write(p, &md).map_err(|e| format!("{}: {e}", p.display()))?,
        None => print!("{md}"),
    }
    if let Some(p) = &a.write_baseline {
        if !valid {
            // Warn and go on: the summary of a noisy run is still worth posting.
            eprintln!("vetro-hil: baseline not written: the run is noisy");
            return Ok(verdict != Verdict::Fail);
        }
        let new = analyze::updated_baseline(
            baseline,
            transport,
            &analysis.stages,
            &report::label(&a.date),
            &report::label(&a.commit),
        );
        let text = serde_json::to_string_pretty(&new).map_err(|e| e.to_string())? + "\n";
        std::fs::write(p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(verdict != Verdict::Fail)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let args = match parse_args(args.into_iter()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("vetro-hil: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("vetro-hil: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Result<Args, String> {
        parse_args(s.split_whitespace().map(String::from))
    }

    #[test]
    fn only_gpu_bars_runs_write_the_baseline() {
        assert_eq!(args("--telemetry t").unwrap().pattern, "gpu-bars");
        assert!(args("--write-baseline b.json").is_ok());
        assert!(args("--pattern gpu-bars --write-baseline b.json").is_ok());
        let e = args("--pattern scripted --write-baseline b.json")
            .err()
            .unwrap();
        assert!(e.contains("--pattern gpu-bars"), "{e}");
        assert!(args("--write-baseline b.json --pattern scripted").is_err());
        assert!(args("--pattern scripted").is_ok());
    }
}
