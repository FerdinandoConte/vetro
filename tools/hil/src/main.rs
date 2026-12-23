//! `vetro-hil`: one run folder (telemetry JSONL, idle-guard checks, loopback benches, `run.json`)
//! → Markdown summary and the performance gate of ADR-0018; or five run folders → the baseline.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use vetro_hil::analyze::{self, BaselineFile, BaselineRun, Context, Transport, Verdict};
use vetro_hil::parse::{self, Guard, MAX_FILE_BYTES, RunInfo};
use vetro_hil::probe;
use vetro_hil::report::{self, Run};

const USAGE: &str = "\
usage: vetro-hil --run <dir> [--baseline <baseline.json>] [--confirm <failing.json>]
       vetro-hil --write-baseline <baseline.json> --baseline <baseline.json> --run <dir>...
       [--warmup-ms <n>]

  --run             a run folder of run-hil.ps1: run.json, telemetry.jsonl, guard-start.json,
                    guard-end.json, and bench-pc.txt / bench-tablet.txt / bench-probe.txt
                    if the benches ran.
                    Writes <dir>/summary.md (also printed) and, on a first failure,
                    <dir>/failing.json
  --baseline        the current baseline (schema 2); left out, only the SLO cap gates
  --confirm         this run reruns the first failure in that file (same commit and transport)
  --write-baseline  check the runs (valid, complete, gpu-bars, no drops, one clean commit and
                    transport, same setup keys); with five, write the new baseline for their
                    transport there (the other transport is kept from --baseline)
  --warmup-ms       leave each session's first frames out of the stage percentiles (default 2000)

exit code: 0 pass, flaky, noisy, not gated, or baseline written; 1 confirmed performance
failure; 2 usage or input error, or runs refused as a baseline; 3 rerun needed (first failure,
incomplete, stale baseline, a noisy confirming rerun; or fewer than five good baseline runs)";

#[derive(Default)]
struct Args {
    runs: Vec<PathBuf>,
    baseline: Option<PathBuf>,
    confirm: Option<PathBuf>,
    write_baseline: Option<PathBuf>,
    warmup_ms: u64,
}

fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut a = Args {
        warmup_ms: 2_000,
        ..Args::default()
    };
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--run" => a.runs.push(value()?.into()),
            "--baseline" => a.baseline = Some(value()?.into()),
            "--confirm" => a.confirm = Some(value()?.into()),
            "--write-baseline" => a.write_baseline = Some(value()?.into()),
            "--warmup-ms" => a.warmup_ms = value()?.parse().map_err(|_| "--warmup-ms: a number")?,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    match (&a.write_baseline, a.runs.len()) {
        (_, 0) => Err("--run is required".into()),
        (None, 1) => Ok(a),
        (None, _) => Err("one --run, unless --write-baseline".into()),
        (Some(_), _) if a.confirm.is_some() => Err("--confirm is for one run".into()),
        (Some(_), _) if a.baseline.is_none() => {
            Err("--write-baseline needs --baseline (the current file)".into())
        }
        (Some(_), _) => Ok(a),
    }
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

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// One run folder, read and analysed.
struct Loaded {
    name: String,
    info: RunInfo,
    transport: Transport,
    guards: Vec<Guard>,
    quic: analyze::QuicOverhead,
    telemetry: parse::Telemetry,
    analysis: analyze::Analysis,
}

fn load(dir: &Path, warmup_us: u64) -> Result<Loaded, String> {
    let at = |f: &str| dir.join(f);
    let info =
        parse::run_info(&read(&at("run.json"))?).map_err(|e| format!("{}: {e}", dir.display()))?;
    let transport = Transport::parse(&info.transport).ok_or(format!(
        "{}: run.json: transport usb or wifi",
        dir.display()
    ))?;
    let guards = ["guard-start.json", "guard-end.json"]
        .iter()
        .map(|f| read(&at(f)).and_then(|s| parse::guard(&s)))
        .collect::<Result<Vec<_>, _>>()?;
    let mut benches = Vec::new();
    // Only the first run of a baseline session runs the benches.
    for f in ["bench-pc.txt", "bench-tablet.txt"] {
        if at(f).exists() {
            benches.extend(parse::bench(&read(&at(f))?));
        }
    }
    let mut quic = analyze::quic_overhead(&benches);
    if at("bench-probe.txt").exists() {
        quic.probe = Some(probe::read(&read(&at("bench-probe.txt"))?));
    }
    let telemetry = parse::telemetry(&read(&at("telemetry.jsonl"))?);
    let analysis = analyze::analyze(&telemetry, warmup_us);
    Ok(Loaded {
        name: dir
            .file_name()
            .map_or("?".into(), |n| n.to_string_lossy().into_owned()),
        info,
        transport,
        guards,
        quic,
        telemetry,
        analysis,
    })
}

fn baseline_file(path: &Path) -> Result<BaselineFile, String> {
    BaselineFile::parse(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

/// The first failure, written next to its summary; `--confirm` reads it back.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Failing {
    commit: String,
    transport: String,
    failed: Vec<String>,
}

fn one_run(a: &Args) -> Result<u8, String> {
    let dir = &a.runs[0];
    let r = load(dir, a.warmup_ms.saturating_mul(1000))?;
    let file = a.baseline.as_deref().map(baseline_file).transpose()?;
    let confirm = match &a.confirm {
        None => None,
        Some(p) => {
            let f: Failing = serde_json::from_str(read(p)?.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("{}: {e}", p.display()))?;
            if f.commit != r.info.commit || f.transport != r.info.transport {
                return Err(format!(
                    "--confirm: the first failure was {} on {}, this run is {} on {}: a new commit starts without --confirm",
                    f.commit, f.transport, r.info.commit, r.info.transport
                ));
            }
            Some(f.failed)
        }
    };
    let valid = analyze::valid(&r.guards);
    let g = analyze::gate(
        &r.analysis,
        &Context {
            valid,
            pattern: &r.info.pattern,
            transport: r.transport,
            setup: &r.info.setup,
            baseline: file.as_ref().and_then(|f| f.get(r.transport)),
            confirm: confirm.as_deref(),
        },
    );
    let motion = r.info.motion.as_ref();
    let scripted = (r.info.pattern == "scripted" || motion.is_some())
        .then(|| analyze::scripted(&r.telemetry, a.warmup_ms.saturating_mul(1000), motion));
    let info = Run {
        transport: r.transport,
        date: &r.info.date,
        commit: &r.info.commit,
        device: &r.info.device,
        pattern: &r.info.pattern,
        setup: &r.info.setup,
        motion,
    };
    let md = report::render(
        &info,
        &r.guards,
        &r.analysis,
        scripted.as_ref(),
        &g,
        &r.quic,
    );
    write(&dir.join("summary.md"), &md)?;
    print!("{md}");
    if g.verdict == Verdict::Unconfirmed {
        let f = Failing {
            commit: r.info.commit.clone(),
            transport: r.info.transport.clone(),
            failed: g.failed.clone(),
        };
        let text = serde_json::to_string_pretty(&f).map_err(|e| e.to_string())? + "\n";
        write(&dir.join("failing.json"), &text)?;
    }
    Ok(match g.verdict {
        Verdict::Fail => 1,
        Verdict::Unconfirmed | Verdict::Incomplete | Verdict::StaleBaseline => 3,
        // ADR-0018: a NOISY rerun does not count; the owner repeats it.
        Verdict::Noisy if confirm.is_some() => 3,
        _ => 0,
    })
}

fn write_baseline(a: &Args, out: &Path) -> Result<u8, String> {
    let runs = a
        .runs
        .iter()
        .map(|d| load(d, a.warmup_ms.saturating_mul(1000)))
        .collect::<Result<Vec<_>, _>>()?;
    let offered: Vec<BaselineRun> = runs
        .iter()
        .map(|r| BaselineRun {
            name: &r.name,
            info: &r.info,
            analysis: &r.analysis,
            guards: &r.guards,
        })
        .collect();
    let mut file = baseline_file(a.baseline.as_deref().ok_or("--baseline")?)?;
    match analyze::baseline_from(&offered) {
        Err(why) => {
            for w in why {
                eprintln!("vetro-hil: refused: {w}");
            }
            eprintln!("vetro-hil: baseline not written");
            Ok(2)
        }
        Ok(None) => {
            eprintln!(
                "vetro-hil: {} of {} runs qualify; baseline not written yet",
                runs.len(),
                analyze::BASELINE_RUNS
            );
            Ok(3)
        }
        Ok(Some(b)) => {
            let t = runs[0].transport;
            print!("{}", report::baseline_summary(t, &b, file.get(t)));
            file.set(t, b);
            let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())? + "\n";
            write(out, &text)?;
            Ok(0)
        }
    }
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
    let result = match &args.write_baseline {
        Some(out) => write_baseline(&args, out),
        None => one_run(&args),
    };
    match result {
        Ok(code) => ExitCode::from(code),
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
    fn one_run_is_gated_and_several_only_make_a_baseline() {
        assert_eq!(args("--run d").unwrap().warmup_ms, 2_000);
        assert!(args("--run d --baseline b.json --confirm f.json").is_ok());
        assert!(args("--baseline b.json").is_err(), "no run");
        assert!(
            args("--run a --run b").is_err(),
            "several runs only for a baseline"
        );
        assert!(args("--write-baseline b.json --baseline b.json --run a --run b").is_ok());
        assert!(
            args("--write-baseline b.json --run a").is_err(),
            "needs the current file"
        );
        assert!(args("--write-baseline b.json --baseline b.json --run a --confirm f").is_err());
        assert!(args("--run a --telemetry t").is_err());
    }
}
