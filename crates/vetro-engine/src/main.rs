//! `vetro-engine`: the headless host process (ARCHITECTURE section 5.5). Ctrl-C stops it
//! cleanly: the session is closed, the source thread joined and the telemetry file flushed.

use std::io::Write;
use std::process::ExitCode;
use vetro_engine::Engine;
use vetro_engine::config::{self, USAGE};
use vetro_ipc::ERROR_PREFIX;
use vetro_transport::Identity;

fn main() -> ExitCode {
    let cfg = match config::parse(std::env::args_os().skip(1)) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("vetro-engine: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let errors_on_stdout = cfg.errors_on_stdout;
    let result = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())
        .and_then(|rt| rt.block_on(run(cfg)));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{ERROR_PREFIX}{e}");
            if errors_on_stdout {
                // Not `println!`, which panics when the tray that would read it is gone.
                let _ = writeln!(std::io::stdout(), "{ERROR_PREFIX}{e}");
            }
            ExitCode::FAILURE
        }
    }
}

async fn run(mut cfg: config::Config) -> Result<(), String> {
    let path = config::identity_path(|k| std::env::var_os(k))?;
    cfg.paired_file = Some(config::paired_path(|k| std::env::var_os(k))?);
    let dir = path.parent().ok_or("identity path has no directory")?;
    cfg.vdd_marker = Some(dir.join("virtual-monitor-on"));
    cfg.settings_file = Some(dir.join("settings.json"));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    // The pipe first: its first-instance flag is the single-instance check, and two engines must
    // not create the identity at the same time.
    #[cfg(windows)]
    let pipe = vetro_ipc::pipe::Listener::bind(&cfg.pipe)
        .map_err(|e| format!("{}: {e} (is another vetro-engine running?)", cfg.pipe))?;
    let identity =
        Identity::load_or_generate(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let engine = Engine::bind(&cfg, &identity).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let mut _display_lock = None; // held until the engine has stopped
    #[cfg(windows)]
    let engine = if cfg.vdd {
        _display_lock = Some(
            vetro_display::vdd::DisplayLock::take()
                .map_err(|e| e.to_string())?
                .ok_or("another program is using the virtual monitor (vdd_spike?)")?,
        );
        let vdd = vetro_display::vdd::Vdd::detect().map_err(|e| e.to_string())?;
        engine.with_display(Box::new(vdd))
    } else {
        engine
    };
    // Touch and pen go into the virtual monitor only; with --no-vdd there is none to map to.
    #[cfg(windows)]
    let engine = engine.with_input(std::sync::Arc::new(|| {
        vetro_input::win::Synthetic::new().map(|s| Box::new(s) as Box<dyn vetro_input::Injector>)
    }));
    #[cfg(windows)]
    tokio::spawn(vetro_engine::ipc::serve_pipe(pipe, engine.control()));
    let addr = engine.local_addr().map_err(|e| e.to_string())?;
    eprintln!(
        "vetro-engine: listening on {addr}, host fingerprint {}",
        engine.fingerprint()
    );
    if cfg.pair {
        // The QR's content, on stdout only (never in a log): single use, valid 5 minutes.
        let token = engine.start_pairing().map_err(|e| e.to_string())?;
        let uri = engine.pair_uri(&token).map_err(|e| e.to_string())?;
        let mut out = std::io::stdout().lock();
        writeln!(out, "{uri}")
            .and_then(|()| out.flush())
            .map_err(|e| e.to_string())?;
    }
    engine.run(stop_signal()).await.map_err(|e| e.to_string())
}

/// Ctrl+C, or the console window closed. Without a console: run until killed.
/// shortcut: the tray has no stop method yet; it ends the process (tray half of M1-12). Windows
/// ends a process that uses windows or displays at logoff without telling it here, so the logoff
/// and shutdown events are only a chance; the marker file covers every other end.
async fn stop_signal() {
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_close, ctrl_logoff, ctrl_shutdown};
        if let (Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) =
            (ctrl_close(), ctrl_logoff(), ctrl_shutdown())
        {
            tokio::select! {
                Ok(()) = tokio::signal::ctrl_c() => {}
                _ = close.recv() => {}
                _ = logoff.recv() => {}
                _ = shutdown.recv() => {}
            }
            return;
        }
    }
    if tokio::signal::ctrl_c().await.is_err() {
        std::future::pending::<()>().await;
    }
}
