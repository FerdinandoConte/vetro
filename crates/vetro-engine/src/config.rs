//! Command line and on-disk paths (ARCHITECTURE sections 5.5 and 8).

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

/// Default listening address: every IPv4 interface (Wi-Fi and USB tethering), fixed port so a
/// paired tablet finds the engine again after a restart. mDNS (M1-13) advertises it too, with
/// A records only (this socket is IPv4-only). Why all interfaces is acceptable: ARCHITECTURE
/// section 8, "Listening address".
pub const DEFAULT_BIND: &str = "0.0.0.0:47800";

/// The stream's starting bitrate and the cap of delay-based rate control (`LinkFeedback`,
/// `vetro_encode::rate`).
/// 15 Mbit/s: larger frames cost latency (#184, measured in ARCHITECTURE
/// section 9). `settings.set` changes it for the next stream.
/// shortcut: one cap for Wi-Fi and USB, chosen on Wi-Fi; set a USB cap once a USB run compares
/// some (#114).
pub const DEFAULT_BITRATE_KBPS: u32 = 15_000;

/// How long the virtual monitor outlives its session (ARCHITECTURE section 5.1).
pub const VDD_GRACE: Duration = Duration::from_secs(10);

pub const USAGE: &str = "\
usage: vetro-engine [--no-vdd] [--test-pattern moving-bars|gpu-bars|gpu-noise|scripted]
                    [--bind <addr:port>] [--telemetry-out <file.jsonl>] [--pair]
                    [--pipe <name>] [--errors-on-stdout] [--ignore-settings]

  --no-vdd                  no virtual monitor. Without it each session gets one in the tablet's
                            mode (Windows, needs the Virtual Display Driver) and, with no
                            --test-pattern, the tablet shows that monitor's desktop (needs
                            FFmpeg); with --no-vdd the default pattern is moving-bars
  --test-pattern <name>     a test pattern instead of the desktop:
                            moving-bars: opaque frames, no codec
                            gpu-bars: bars drawn on the GPU and encoded by the GPU's
                            hardware encoder through FFmpeg (Windows, needs FFmpeg)
                            gpu-noise: like gpu-bars, but so detailed that the encoder
                            needs the whole bitrate (for measurements of rate control)
                            scripted: gpu-bars moving for 10 s, then a still screen (no
                            frames) for 10 s, repeated from the session's first frame
  --bind <addr:port>        listening address (default 0.0.0.0:47800)
  --telemetry-out <file>    write one JSON line per sent frame (host clock, microseconds)
  --pair                    open a pairing window and print the pairing URI on stdout
                            (what the tray's QR code shows); the address in it is the --bind
                            address, or this PC's LAN IPv4 addresses, USB tethering first
  --pipe <name>             named pipe for the tray (default \\\\.\\pipe\\vetro-engine, Windows)
  --errors-on-stdout        an engine that fails also writes why on stdout (for the tray)
  --ignore-settings         neither read nor write settings.json: the default bitrate cap, and one
                            set in the tray lasts until the engine stops (for measurements)

The engine announces itself on the LAN as _vetro._udp (mDNS) when it has a LAN IPv4 address,
and keeps the paired tablets in paired.json and the bitrate cap set in the tray in settings.json,
next to its identity.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestPattern {
    MovingBars,
    /// Real encoder: GPU-drawn bars through FFmpeg, zero-copy (Windows).
    GpuBars,
    /// `GpuBars` with a picture that fills the bitrate (#184).
    GpuNoise,
    /// `GpuBars` with still phases (`source::Scripted`), for the HIL run (ARCHITECTURE section 11).
    Scripted,
    /// Not a test pattern: the virtual monitor's desktop (`source::Desktop`, M1-9). The command
    /// line's default when there is a virtual monitor (Windows).
    Desktop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub bind: SocketAddr,
    /// A virtual monitor per session (`false`: `--no-vdd`). `main` acts on it; a library user
    /// passes its own display to `Engine::with_display`.
    pub vdd: bool,
    pub vdd_grace: Duration,
    /// What the next engine needs to undo this one's change of the desktop if this one is killed
    /// (`marker.rs`). `None` (tests): nothing is undone then.
    pub vdd_marker: Option<PathBuf>,
    /// The library default is `MovingBars`; [`parse`] makes `Desktop` the default with a
    /// virtual monitor.
    pub pattern: TestPattern,
    pub telemetry_out: Option<PathBuf>,
    pub pair: bool,
    /// For the tray, which reads why the engine failed from its stdout.
    pub errors_on_stdout: bool,
    /// The tray's pipe (Windows only); a second engine on the same name refuses to start.
    pub pipe: String,
    /// Where paired fingerprints persist; `None` (tests): in memory only.
    pub paired_file: Option<PathBuf>,
    /// Where the cap set by the user persists (`settings.rs`); `None` (tests): in memory only.
    pub settings_file: Option<PathBuf>,
    /// `settings_file` is neither read nor written: a measurement gets its build's defaults.
    pub ignore_settings: bool,
    /// The cap while the user has set none.
    pub bitrate_kbps: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.parse().expect("valid default address"),
            vdd: true,
            vdd_grace: VDD_GRACE,
            vdd_marker: None,
            pattern: TestPattern::MovingBars,
            telemetry_out: None,
            pair: false,
            errors_on_stdout: false,
            pipe: vetro_ipc::PIPE_NAME.into(),
            paired_file: None,
            settings_file: None,
            ignore_settings: false,
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
        }
    }
}

/// Parses the arguments after the program name. `Ok(None)` means `--help`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Option<Config>, String> {
    let mut cfg = Config::default();
    let mut pattern = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let flag = arg
            .to_str()
            .ok_or_else(|| format!("unknown argument {arg:?}"))?;
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match flag {
            "-h" | "--help" => return Ok(None),
            "--no-vdd" => cfg.vdd = false,
            "--pair" => cfg.pair = true,
            vetro_ipc::ERRORS_FLAG => cfg.errors_on_stdout = true,
            "--ignore-settings" => cfg.ignore_settings = true,
            "--test-pattern" => {
                pattern = Some(match value(flag)?.to_str() {
                    Some("moving-bars") => TestPattern::MovingBars,
                    Some("gpu-bars") if cfg!(windows) => TestPattern::GpuBars,
                    Some("gpu-noise") if cfg!(windows) => TestPattern::GpuNoise,
                    Some("scripted") if cfg!(windows) => TestPattern::Scripted,
                    Some(p @ ("gpu-bars" | "gpu-noise" | "scripted")) => {
                        return Err(format!("--test-pattern {p} needs Windows"));
                    }
                    _ => {
                        return Err("--test-pattern: unknown pattern (known: moving-bars, \
                                    gpu-bars, gpu-noise, scripted)"
                            .into());
                    }
                })
            }
            "--bind" => {
                let v = value(flag)?;
                cfg.bind = v
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| format!("--bind: {v:?} is not an addr:port"))?;
            }
            "--telemetry-out" => cfg.telemetry_out = Some(value(flag)?.into()),
            "--pipe" => {
                let v = value(flag)?;
                cfg.pipe = v
                    .to_str()
                    .filter(|s| s.starts_with(r"\\.\pipe\") && s.len() > 9 && s.len() <= 256)
                    .ok_or_else(|| format!(r"--pipe: {v:?} is not \\.\pipe\<name>"))?
                    .into();
            }
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    if cfg.vdd && !cfg!(windows) {
        return Err("the virtual monitor needs Windows; pass --no-vdd".into());
    }
    cfg.pattern = pattern.unwrap_or(if cfg.vdd {
        TestPattern::Desktop
    } else {
        TestPattern::MovingBars
    });
    Ok(Some(cfg))
}

/// The paired devices file, next to the identity (same per-user directory and rules).
pub fn paired_path(env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    Ok(identity_path(env)?.with_file_name("paired.json"))
}

/// Where the host identity (certificate + unencrypted private key) lives.
///
/// Windows: `%LOCALAPPDATA%\Vetro\identity.bin`, protected by the per-user ACL of the profile
/// (never ProgramData or a temp directory, ARCHITECTURE section 8). Elsewhere (CI, a later Linux
/// host): `$XDG_DATA_HOME/vetro/identity.bin`, else `$HOME/.local/share/vetro/identity.bin`.
/// `env` reads an environment variable; an unset or relative base is an error, never a
/// fallback to a shared directory.
pub fn identity_path(env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, String> {
    let abs = |key: &str| env(key).map(PathBuf::from).filter(|p| p.is_absolute());
    let dir = if cfg!(windows) {
        abs("LOCALAPPDATA")
            .ok_or("%LOCALAPPDATA% is not set to an absolute path")?
            .join("Vetro")
    } else {
        abs("XDG_DATA_HOME")
            .or_else(|| abs("HOME").map(|h| h.join(".local").join("share")))
            .ok_or("neither $XDG_DATA_HOME nor $HOME is an absolute path")?
            .join("vetro")
    };
    Ok(dir.join("identity.bin"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn args(s: &str) -> Vec<OsString> {
        s.split_whitespace().map(OsString::from).collect()
    }

    #[test]
    fn acceptance_command_line_parses_to_defaults() {
        let cfg = parse(args("--no-vdd --test-pattern moving-bars")).unwrap();
        let no_vdd = Config {
            vdd: false,
            ..Config::default()
        };
        assert_eq!(cfg, Some(no_vdd));
    }

    #[test]
    fn every_flag_is_read() {
        let cfg = parse(args(
            r"--pair --bind 127.0.0.1:0 --telemetry-out t.jsonl --no-vdd --pipe \\.\pipe\x --errors-on-stdout --ignore-settings",
        ))
        .unwrap()
        .unwrap();
        assert_eq!(cfg.pipe, r"\\.\pipe\x");
        assert_eq!(cfg.bind, "127.0.0.1:0".parse().unwrap());
        assert_eq!(cfg.telemetry_out.as_deref(), Some(Path::new("t.jsonl")));
        assert!(cfg.pair && cfg.errors_on_stdout && cfg.ignore_settings);
        assert!(!cfg.vdd);
        for (name, want) in [
            ("gpu-bars", TestPattern::GpuBars),
            ("gpu-noise", TestPattern::GpuNoise),
            ("scripted", TestPattern::Scripted),
        ] {
            let p = parse(args(&format!("--no-vdd --test-pattern {name}")));
            if cfg!(windows) {
                assert_eq!(p.unwrap().unwrap().pattern, want);
            } else {
                assert!(p.unwrap_err().contains("needs Windows"));
            }
        }
    }

    #[test]
    fn help_and_errors() {
        assert_eq!(parse(args("--help")), Ok(None));
        assert_eq!(parse(args("--no-vdd -h")), Ok(None));
        for bad in [
            "--no-vdd --test-pattern stripes",
            "--no-vdd --test-pattern gpu",
            "--no-vdd --test-pattern",
            "--no-vdd --bind",
            "--no-vdd --bind localhost",
            "--no-vdd --bind 1.2.3.4",
            "--no-vdd --telemetry-out",
            "--no-vdd --fast",
            "--no-vdd --pipe",
            "--no-vdd --pipe vetro",
            r"--no-vdd --pipe \\.\pipe\",
            r"--no-vdd --pipe \\server\pipe\vetro",
            "--no-vdd extra",
        ] {
            assert!(parse(args(bad)).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn the_virtual_monitor_is_on_unless_switched_off() {
        let p = parse(args("--test-pattern moving-bars"));
        if cfg!(windows) {
            assert_eq!(p, Ok(Some(Config::default())));
        } else {
            assert!(p.unwrap_err().contains("needs Windows"));
        }
    }

    #[test]
    fn the_desktop_is_the_default_with_a_virtual_monitor() {
        let p = parse(args("--pair"));
        if cfg!(windows) {
            assert_eq!(p.unwrap().unwrap().pattern, TestPattern::Desktop);
        } else {
            assert!(p.unwrap_err().contains("needs Windows"));
        }
        let no_vdd = parse(args("--no-vdd")).unwrap().unwrap();
        assert_eq!(
            no_vdd.pattern,
            TestPattern::MovingBars,
            "nothing to capture"
        );
    }

    #[test]
    fn pair_without_bind_is_accepted() {
        // The URI gets LAN addresses chosen at run time (`discovery::pair_ips`).
        let cfg = parse(args("--no-vdd --pair")).unwrap().unwrap();
        assert!(cfg.pair && cfg.bind.ip().is_unspecified());
    }

    #[test]
    fn identity_lives_in_the_per_user_data_directory() {
        let base = if cfg!(windows) {
            r"C:\Users\u\AppData\Local"
        } else {
            "/home/u/.data"
        };
        let env = |k: &str| (k == "LOCALAPPDATA" || k == "XDG_DATA_HOME").then(|| base.into());
        let expected = if cfg!(windows) {
            Path::new(base).join("Vetro").join("identity.bin")
        } else {
            Path::new(base).join("vetro").join("identity.bin")
        };
        assert_eq!(identity_path(env).unwrap(), expected);
        assert_eq!(
            paired_path(env).unwrap(),
            expected.with_file_name("paired.json")
        );
    }

    #[test]
    fn identity_path_never_falls_back() {
        assert!(identity_path(|_| None).is_err());
        assert!(identity_path(|_| Some("relative".into())).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn identity_path_uses_home_without_xdg() {
        let env = |k: &str| (k == "HOME").then(|| "/home/u".into());
        assert_eq!(
            identity_path(env).unwrap(),
            Path::new("/home/u/.local/share/vetro/identity.bin")
        );
    }
}
