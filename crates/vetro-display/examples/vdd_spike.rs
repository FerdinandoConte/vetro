//! R5 spike (ARCHITECTURE section 17): create, remove and mode-switch time of the virtual
//! monitor, and the rate DWM composes it at.
//!
//! `cargo run --release -p vetro-display --example vdd_spike` only prints the current state.
//! `-- --run` CHANGES THE DISPLAYS for about a minute (screens flicker, windows may move), so run
//! it only with the owner at the PC; `-- --run --primary` also measures with the virtual
//! monitor as the primary display (R10: the taskbar moves there for a few seconds).
//!
//! The changes happen in a child process. This process keeps the starting layout and restores
//! it when the child ends for any reason: done, failed, crashed, hung or Ctrl+C. Nothing is saved
//! in Windows' display database, and the run fails if the other monitors' modes, active or
//! saved, differ at the end: the owner's panel must come back in its own mode.
#![allow(clippy::print_stdout)] // the result is the printout

#[cfg(not(windows))]
fn main() {
    println!("Windows only");
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    spike::main()
}

#[cfg(windows)]
mod spike {
    use std::process::{Command, ExitCode};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use vetro_display::vdd::{Layout, Vdd};
    use vetro_display::{Mode, Monitor, VirtualDisplay};
    use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
        ID3D11DeviceContext, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_PRESENT,
        DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
        IDXGIAdapter1, IDXGIFactory2, IDXGIOutput1,
    };
    use windows::Win32::System::Console::{CTRL_CLOSE_EVENT, SetConsoleCtrlHandler};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{BOOL, Interface, w};

    type Res<T> = Result<T, Box<dyn std::error::Error>>;

    /// Runs per measurement.
    const RUNS: usize = 3;
    /// A child that takes longer is killed and the layout restored.
    const CHILD_LIMIT: Duration = Duration::from_secs(180);
    const fn mode(refresh_hz: u32) -> Mode {
        Mode {
            width: 2960,
            height: 1848,
            refresh_hz,
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let has = |a: &str| args.iter().any(|x| x == a);
        let result = match args.first().map(String::as_str) {
            None => status(),
            Some("--run") => run(has("--primary")),
            Some("--child") => measure(has("--primary")),
            Some(_) => Err("usage: vdd_spike [--run [--primary]]".into()),
        };
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                println!("ERROR: {e}");
                ExitCode::FAILURE
            }
        }
    }

    fn print(title: &str, layout: &Layout) {
        println!("{title}:");
        for l in layout.describe() {
            println!("  {l}");
        }
    }

    fn status() -> Res<()> {
        print("active monitors", &Layout::active()?);
        print("saved by Windows", &Layout::saved()?);
        let modes = Vdd::detect()?.modes()?;
        let modes: Vec<String> = modes.iter().map(Mode::to_string).collect();
        println!("driver found, offers: {}", modes.join(" "));
        Ok(())
    }

    /// Ctrl+C reaches the child too, and ends it; this process stays to restore the layout.
    /// Closing the console gives a process about 5 s: hold the handler while `run` restores.
    unsafe extern "system" fn on_ctrl(event: u32) -> BOOL {
        if event == CTRL_CLOSE_EVENT {
            std::thread::sleep(Duration::from_secs(10));
        }
        true.into()
    }

    fn run(primary: bool) -> Res<()> {
        status()?;
        let before = Layout::active()?;
        let saved = Layout::saved()?.describe();
        // SAFETY: the handler is a plain function that lives as long as the process.
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) }?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("--child").args(primary.then_some("--primary"));
        let mut child = cmd.spawn()?;
        let deadline = Instant::now() + CHILD_LIMIT;
        // From here on nothing returns before the restore below.
        let outcome = loop {
            match child.try_wait() {
                Ok(Some(s)) if s.success() => break Ok(()),
                Ok(Some(s)) => break Err(format!("the measurement ended early ({s})")),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("the measurement was stopped ({other:?})"));
                }
            }
        };
        restore(&before)?;
        let now = Layout::saved()?;
        if now.describe() != saved {
            println!("saved by Windows before: {saved:?}");
            print("saved by Windows now", &now);
            return Err("WINDOWS SAVED ANOTHER LAYOUT: check the panel's mode in Settings".into());
        }
        println!("the layout saved by Windows is unchanged");
        outcome.map_err(Into::into)
    }

    fn restore(before: &Layout) -> Res<()> {
        let mut last = String::new();
        for _ in 0..3 {
            match before.apply() {
                Ok(()) => {
                    std::thread::sleep(Duration::from_secs(1));
                    let now = Layout::active()?;
                    if now.describe() == before.describe() {
                        println!("starting layout restored");
                        return Ok(());
                    }
                    print("after restoring", &now);
                    last = "the layout differs from the starting one".into();
                }
                Err(e) => last = e.to_string(),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        Err(format!(
            "STARTING LAYOUT NOT RESTORED: {last}. Press Win+P and choose the mode used before"
        )
        .into())
    }

    /// Runs `f`, prints how long it took, and lets the desktop settle before the next change.
    fn timed<T, E: std::error::Error + 'static>(
        what: &str,
        f: impl FnOnce() -> Result<T, E>,
    ) -> Res<T> {
        let t = Instant::now();
        let v = f()?;
        println!("{what}: {} ms", t.elapsed().as_millis());
        std::thread::sleep(Duration::from_secs(1));
        Ok(v)
    }

    /// The other monitors' modes.
    fn others() -> Res<Vec<String>> {
        let mut lines = Layout::active()?.describe();
        lines.retain(|l| !l.contains("(virtual)"));
        Ok(lines)
    }

    /// Off, as after a crash: a fresh `Vdd` does not know who turned the monitor on.
    fn take_off() -> Res<()> {
        timed("remove", || Vdd::detect()?.remove())
    }

    /// The other monitors' modes next to the virtual monitor and alone, reached from `start`.
    fn modes_from(start: &Layout) -> Res<[Vec<String>; 2]> {
        start.apply()?;
        timed("create @120 from the starting layout", || {
            Vdd::detect()?.create(mode(120))
        })?;
        let extended = others()?;
        take_off()?;
        Ok([extended, others()?])
    }

    fn measure(primary: bool) -> Res<()> {
        // SAFETY: called before this process creates any window.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }?;
        let start = Layout::active()?;
        let first = modes_from(&start)?;
        println!(
            "other monitors, extended: {:?}; alone: {:?}",
            first[0], first[1]
        );
        for _ in 0..RUNS {
            timed("create @120", || Vdd::detect()?.create(mode(120)))?;
            take_off()?;
        }
        let mut vdd = Vdd::detect()?;
        let m = timed("create @120", || vdd.create(mode(120)))?;
        println!("monitor {} on adapter LUID {:#x}", m.name, m.adapter_luid);
        timed("create @120 again (no change)", || vdd.create(mode(120)))?;
        for _ in 0..RUNS {
            timed("switch 120 -> 60", || vdd.create(mode(60)))?;
            timed("switch 60 -> 120", || vdd.create(mode(120)))?;
        }
        print("layout while measuring", &Layout::active()?);
        frame_rate("@120, the laptop panel is primary", &m)?;
        let m = timed("switch 120 -> 60", || vdd.create(mode(60)))?;
        frame_rate("@60, the laptop panel is primary", &m)?;
        if primary {
            let m = timed("switch 60 -> 120", || vdd.create(mode(120)))?;
            let layout = Layout::active()?
                .with_vdd_primary()
                .ok_or("the virtual monitor is not extended")?;
            timed("make it primary", || layout.apply())?;
            print("layout while measuring", &Layout::active()?);
            frame_rate("@120, the virtual monitor is primary", &m)?;
        }
        let last = modes_from(&start)?;
        if last != first {
            return Err(format!("THE OTHER MONITORS' MODES CHANGED: {first:?} -> {last:?}").into());
        }
        // A session on a monitor that was already on must leave it as it was.
        start.apply()?;
        let mut vdd = Vdd::detect()?;
        timed("create @120 from the starting layout", || {
            vdd.create(mode(120))
        })?;
        timed("put back", || vdd.remove())?;
        let now = Layout::active()?;
        if now.describe() != start.describe() {
            print("after putting back", &now);
            return Err("the starting layout was not put back by `remove`".into());
        }
        println!("the other monitors' modes are unchanged; `remove` put the start back");
        Ok(())
    }

    fn output(name: &str) -> Res<(IDXGIAdapter1, IDXGIOutput1)> {
        // SAFETY: plain DXGI enumeration; the loops end with DXGI_ERROR_NOT_FOUND.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
            for a in 0.. {
                let adapter = match factory.EnumAdapters1(a) {
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    r => r?,
                };
                for o in 0.. {
                    let Ok(out) = adapter.EnumOutputs(o) else {
                        break;
                    };
                    let n = out.GetDesc()?.DeviceName;
                    if String::from_utf16_lossy(&n).trim_end_matches('\0') == name {
                        return Ok((adapter, out.cast()?));
                    }
                }
            }
        }
        Err(format!("no DXGI output {name}").into())
    }

    fn device(adapter: &IDXGIAdapter1) -> Res<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut d, mut c) = (None, None);
        // SAFETY: out-pointers to locals; an explicit adapter needs DRIVER_TYPE_UNKNOWN.
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d),
                None,
                Some(&mut c),
            )
        }?;
        Ok((d.ok_or("no device")?, c.ok_or("no context")?))
    }

    /// Frames DWM composed on `name` until `stop`, counted as capture (M1-9) will see them.
    fn composed(name: &str, stop: &AtomicBool) -> Res<f64> {
        let (adapter, out) = output(name)?;
        let (device, _context) = device(&adapter)?;
        // SAFETY: live interfaces on the output's own adapter; every acquired frame is released
        // before the next one.
        unsafe {
            let dup = out.DuplicateOutput(&device)?;
            let (mut frames, start) = (0u32, Instant::now());
            while !stop.load(Ordering::Relaxed) {
                let (mut info, mut res) = (Default::default(), None);
                match dup.AcquireNextFrame(100, &mut info, &mut res) {
                    Ok(()) => {
                        // 0: only the pointer moved.
                        if info.LastPresentTime != 0 {
                            frames += info.AccumulatedFrames;
                        }
                        drop(res);
                        dup.ReleaseFrame()?;
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(f64::from(frames) / start.elapsed().as_secs_f64())
        }
    }

    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: forwards the arguments Windows passed in.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    /// A small window on the monitor changes at every vsync for 5 s: how often it could
    /// present, and how often DWM composed the monitor.
    fn frame_rate(what: &str, m: &Monitor) -> Res<()> {
        let (adapter, out) = output(&m.name)?;
        let (device, context) = device(&adapter)?;
        // SAFETY: a window owned, pumped and destroyed by this thread; live D3D11 objects of one
        // device, used from this thread only.
        unsafe {
            let at = out.GetDesc()?.DesktopCoordinates;
            let class = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("vdd_spike"),
                ..Default::default()
            };
            // Fails harmlessly from the second call on: the class is there already.
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("vdd_spike"),
                w!("vdd_spike"),
                WS_POPUP | WS_VISIBLE,
                at.left + 100,
                at.top + 100,
                320,
                200,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let chain = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)?;
            let back: ID3D11Texture2D = chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&back, None, Some(&mut view))?;
            let view = view.ok_or("no view")?;

            let stop = AtomicBool::new(false);
            let (presented, composed) = std::thread::scope(|s| {
                let counter = s.spawn(|| composed(&m.name, &stop).map_err(|e| e.to_string()));
                let (mut n, start) = (0u32, Instant::now());
                let shown = loop {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    let elapsed = start.elapsed();
                    if elapsed >= Duration::from_secs(5) {
                        break Ok(f64::from(n) / elapsed.as_secs_f64());
                    }
                    let grey = 0.4 + (n % 32) as f32 / 160.0;
                    context.OMSetRenderTargets(Some(&[Some(view.clone())]), None);
                    context.ClearRenderTargetView(&view, &[grey, grey, grey, 1.0]);
                    if let Err(e) = chain.Present(1, DXGI_PRESENT(0)).ok() {
                        break Err(e.to_string());
                    }
                    n += 1;
                };
                stop.store(true, Ordering::Relaxed);
                (shown, counter.join().expect("counter thread"))
            });
            DestroyWindow(hwnd)?;
            println!(
                "{what}: window presented {:.1}/s, DWM composed {:.1}/s",
                presented?, composed?
            );
        }
        Ok(())
    }
}
