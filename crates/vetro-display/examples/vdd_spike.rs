//! R5 spike (ARCHITECTURE section 17): create, remove and mode-switch time of the virtual
//! monitor, and the rate DWM composes it at.
//!
//! One step per run, each started by the owner in their own terminal, after the one before it
//! went well (`cargo run --release -p vetro-display --example vdd_spike -- <step>`):
//! - no step: prints the current state. Changes nothing.
//! - `--validate`: asks Windows whether it would accept the restore and the other changes.
//!   Changes nothing.
//! - `--once`: CHANGES THE DISPLAYS: one create, one remove, one restore.
//! - `--run`: the full series of measurements, two to three minutes of screens that flicker.
//! - `--primary`: the DWM rate with the virtual monitor as the primary display (R10: the taskbar
//!   moves there for a few seconds).
//!
//! The changes happen in a child process, and either process restores the starting layout if the
//! other goes: the parent when the child ends for any reason (done, failed, crashed, hung,
//! Ctrl+C), the child when the parent does. A lock keeps a second run and the engine out. Nothing
//! is saved in Windows' display database by Vetro; the tool reports if Windows itself saved
//! something, and fails if the other monitors' modes, active or saved, differ at the end.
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
    use std::io::{Read, Write};
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, TryLockError};
    use std::time::{Duration, Instant};
    use vetro_display::vdd::{DisplayLock, Layout, Preset, Vdd, put_back};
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
    const CHILD_LIMIT: Duration = Duration::from_secs(240);
    const USAGE: &str = "usage: vdd_spike [--validate | --once | --run | --primary]";

    const fn mode(refresh_hz: u32) -> Mode {
        Mode {
            width: 2960,
            height: 1848,
            refresh_hz,
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let result = match args[..] {
            [] => status(),
            ["--validate"] => validate(),
            [step @ ("--once" | "--run" | "--primary")] => run(step),
            ["--child", step] => child(step),
            _ => Err(USAGE.into()),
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
        // To compare with `left` in the engine's marker after a restart.
        println!("layout text: {}", Vdd::detect()?.state()?.layout);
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

    /// The lock, unless another run or an engine may change the displays. The pipe check finds an
    /// engine of a version that does not take the lock.
    fn lock() -> Res<DisplayLock> {
        let lock = DisplayLock::take()?
            .ok_or("another vdd_spike or a Vetro engine is using the displays: close it first")?;
        if has_pipe("vetro-engine")? {
            return Err("a Vetro engine is running: close it first".into());
        }
        Ok(lock)
    }

    /// Lists the names, opens no pipe.
    fn has_pipe(prefix: &str) -> std::io::Result<bool> {
        for pipe in std::fs::read_dir(r"\\.\pipe\")? {
            if pipe?.file_name().to_string_lossy().starts_with(prefix) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn validate() -> Res<()> {
        let _lock = lock()?;
        status()?;
        print_validate(&Layout::active()?);
        for (what, r) in Vdd::detect()?.validate(mode(120))? {
            println!(
                "  {what}: {}",
                r.map_or_else(|e| e.to_string(), |()| "yes".into())
            );
        }
        Ok(())
    }

    /// The child's input ends when this process does.
    fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
        cmd.stdin(Stdio::piped()).spawn()
    }

    /// Calls `then` on another thread once `parent` ends, that is, once the parent process is gone.
    fn when_gone(mut parent: impl Read + Send + 'static, then: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut parent, &mut std::io::sink());
            then();
        });
    }

    fn run(step: &str) -> Res<()> {
        // Before the layout is read: it must be the owner's, not another run's.
        let _lock = lock()?;
        status()?;
        let before = Layout::active()?;
        let saved = Layout::saved()?;
        // SAFETY: the handler is a plain function that lives as long as the process.
        unsafe { SetConsoleCtrlHandler(Some(on_ctrl), true) }?;
        let mut cmd = Command::new(std::env::current_exe()?);
        let mut child = spawn(cmd.args(["--child", step]))?;
        let deadline = Instant::now() + CHILD_LIMIT;
        // From here on nothing returns before the restore below.
        let outcome = loop {
            match child.try_wait() {
                Ok(Some(s)) if s.success() => break Ok(()),
                Ok(Some(s)) => break Err(format!("the step ended early ({s})")),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                other => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("the step was stopped ({other:?})"));
                }
            }
        };
        // Each of these is reported, whatever the others say.
        let restored = restore(&before).map_err(|e| e.to_string());
        let kept = unsaved(&saved, &before).map_err(|e| e.to_string());
        let problems: Vec<String> = [outcome, kept, restored]
            .into_iter()
            .filter_map(Result::err)
            .collect();
        if problems.is_empty() {
            return Ok(());
        }
        Err(problems.join("\nERROR: ").into())
    }

    /// Windows has the same layout saved as before the run.
    fn unsaved(saved: &Layout, before: &Layout) -> Res<()> {
        let now = Layout::saved()?;
        if now.same(saved) {
            println!("the layout saved by Windows is unchanged");
            return Ok(());
        }
        print("saved by Windows before", saved);
        print("saved by Windows now", &now);
        Err(format!("WINDOWS SAVED ANOTHER LAYOUT: {}", by_hand(before)).into())
    }

    /// Not Win+P: its choices are for all the monitors, and can turn an external one off.
    fn by_hand(before: &Layout) -> String {
        let choose = match before.preset() {
            Preset::PanelOnly => "Disconnect this display",
            Preset::Duplicate => "Duplicate desktop",
            Preset::Extend => "Extend desktop to this display",
        };
        format!(
            "in Windows Settings, System, Display, select the virtual monitor and choose \
             '{choose}'; then check the size and place of the others"
        )
    }

    fn restore(before: &Layout) -> Res<()> {
        let why = match put_back(before) {
            Ok(true) => {
                println!("starting layout restored");
                return Ok(());
            }
            Ok(false) => "Windows refused the exact layout".to_string(),
            Err(e) => e.to_string(),
        };
        if let Ok(now) = Layout::active() {
            print("layout now", &now);
        }
        Err(format!(
            "STARTING LAYOUT NOT RESTORED EXACTLY ({why}): {}",
            by_hand(before)
        )
        .into())
    }

    /// Held during every display change, so that the restore after a lost parent does not run in
    /// the middle of one, and the step makes no further change after it.
    static CHANGE: Mutex<()> = Mutex::new(());

    /// On drop, waits for a change that is running and lets no other start. The end of `main` ends
    /// the process with all its threads, so without this it could cut the restore short.
    struct NoMoreChanges;

    impl Drop for NoMoreChanges {
        fn drop(&mut self) {
            std::mem::forget(CHANGE.lock());
        }
    }

    /// Runs `step`. If `parent` ends, `restore` runs and ends this process. This returns only when
    /// no restore is running and none can start, however the step ended.
    fn guarded<T>(
        parent: impl Read + Send + 'static,
        restore: impl FnOnce() + Send + 'static,
        step: impl FnOnce() -> Res<T>,
    ) -> Res<T> {
        let _end = NoMoreChanges;
        when_gone(parent, move || {
            let since = Instant::now();
            let _change = loop {
                match CHANGE.try_lock() {
                    Ok(g) => break Some(g),
                    Err(TryLockError::Poisoned(g)) => break Some(g.into_inner()),
                    // A change that hangs: restore anyway.
                    Err(_) if since.elapsed() > Duration::from_secs(15) => break None,
                    Err(_) => std::thread::sleep(Duration::from_millis(50)),
                }
            };
            restore();
            std::process::exit(3);
        });
        step()
    }

    fn child(step: &str) -> Res<()> {
        // Keeps other programs out until this process is done too, also without its parent.
        let _lock = DisplayLock::share()?;
        let start = Layout::active()?;
        let before = start.clone();
        let restore = move || {
            let exact = matches!(put_back(&before), Ok(true));
            // Not `println!`: the output may be gone with the parent.
            let _ = writeln!(
                std::io::stdout(),
                "the main process is gone; starting layout restored exactly: {exact}. If not, {}",
                by_hand(&before)
            );
        };
        guarded(std::io::stdin(), restore, || {
            // SAFETY: called before this process creates any window.
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }?;
            let result = match step {
                "--once" => once(&start),
                "--run" => measure(&start),
                "--primary" => primary(&start),
                _ => Err(USAGE.into()),
            };
            // A step that works ends in the starting layout. After one that fails, go back here
            // too: the parent may be gone already.
            result.inspect_err(|_| {
                if let Err(e) = back_to(&start) {
                    println!("ERROR: {e}");
                }
            })
        })
    }

    /// Microsoft does not say whether a change that is not saved alters what Windows would go
    /// back to after a restart: report it after each kind of change.
    fn report_saved(after: &str, saved: &Layout) -> Res<()> {
        let now = Layout::saved()?;
        if now.same(saved) {
            println!("saved by Windows after {after}: unchanged");
        } else {
            print(&format!("saved by Windows after {after}: changed"), &now);
        }
        Ok(())
    }

    /// What the engine's recovery after a kill relies on: the layout it notes right after a create
    /// is the one the next start reads. That Windows notes the extended layout while the monitor
    /// is on is expected (ADR-0021); that it notes the starting one again at the end is checked by
    /// the main process.
    fn engine_checks(noted: &str, later: &str) -> Result<(), &'static str> {
        if noted == later {
            return Ok(());
        }
        Err(
            "DO NOT RUN THE ENGINE WITH THE VIRTUAL MONITOR YET (use --no-vdd): after a kill it \
             could not put the screens back. Reason: the layout text changed after the create, \
             see above",
        )
    }

    fn print_validate(layout: &Layout) {
        println!("would Windows accept (nothing is changed):");
        for (what, r) in layout.validate() {
            println!(
                "  {what}: {}",
                r.map_or_else(|e| e.to_string(), |()| "yes".into())
            );
        }
    }

    fn once(start: &Layout) -> Res<()> {
        let saved = Layout::saved()?;
        // Read at once, as the engine does.
        let noted = timed("create @120 and read the layout", || {
            let mut vdd = Vdd::detect()?;
            vdd.create(mode(120))?;
            vdd.state()
        })?;
        std::thread::sleep(Duration::from_secs(4)); // `timed` waited 1 s
        let later = Vdd::detect()?.state()?;
        println!("layout text right after the create: {}", noted.layout);
        println!("layout text 5 s later:              {}", later.layout);
        let on = Layout::active()?;
        print("with the virtual monitor", &on);
        let kept = others_kept("with the virtual one", start, &on);
        // What the removal below will ask for, while there is something to remove.
        print_validate(&on);
        report_saved("create", &saved)?;
        // Said now, in case a later step fails; returned only after the restore.
        let checks = engine_checks(&noted.layout, &later.layout);
        println!("{}", checks.err().unwrap_or("engine checks passed"));
        let removed = take_off(start);
        print("without it", &Layout::active()?);
        report_saved("remove", &saved)?;
        back_to(start)?;
        report_saved("restore", &saved)?;
        kept?;
        removed?;
        Ok(checks?)
    }

    fn back_to(start: &Layout) -> Res<()> {
        match timed("restore", || put_back(start))? {
            true => Ok(()),
            false => Err("Windows refused the exact starting layout".into()),
        }
    }

    /// Runs `f`, prints how long it took, and lets the desktop settle before the next change.
    fn timed<T, E: std::error::Error + 'static>(
        what: &str,
        f: impl FnOnce() -> Result<T, E>,
    ) -> Res<T> {
        let guard = CHANGE.lock()?;
        let t = Instant::now();
        let v = f()?;
        drop(guard);
        println!("{what}: {} ms", t.elapsed().as_millis());
        std::thread::sleep(Duration::from_secs(1));
        Ok(v)
    }

    /// Compares with `start` before a restore can hide a change.
    fn others_kept(when: &str, start: &Layout, now: &Layout) -> Res<()> {
        match start.others_kept(now) {
            Some(true) => println!("the other monitors, {when}: as before"),
            None => println!("the other monitors, {when}: not compared, one was copied"),
            Some(false) => {
                let (was, is) = (start.describe_others(), now.describe_others());
                let e = format!("THE OTHER MONITORS CHANGED, {when}: {was:?} -> {is:?}");
                println!("{e}");
                return Err(e.into());
            }
        }
        Ok(())
    }

    /// Off, as after a session that found the monitor off and the others as in `start`.
    fn take_off(start: &Layout) -> Res<()> {
        let mut off = start.clone().snapshot();
        off.preset = Preset::PanelOnly;
        timed("remove", || Vdd::detect()?.remove(&off))?;
        others_kept("after the removal", start, &Layout::active()?)
    }

    /// The other monitors' modes next to the virtual monitor and alone, reached from `start`.
    fn modes_from(start: &Layout) -> Res<[Vec<String>; 2]> {
        back_to(start)?;
        timed("create @120 from the starting layout", || {
            Vdd::detect()?.create(mode(120))
        })?;
        let extended = Layout::active()?.describe_others();
        take_off(start)?;
        Ok([extended, Layout::active()?.describe_others()])
    }

    fn measure(start: &Layout) -> Res<()> {
        let first = modes_from(start)?;
        println!(
            "other monitors, extended: {:?}; alone: {:?}",
            first[0], first[1]
        );
        for _ in 0..RUNS {
            timed("create @120", || Vdd::detect()?.create(mode(120)))?;
            take_off(start)?;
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
        // Only an exact layout, no preset: does Windows note that too (ADR-0021)?
        print(
            "saved by Windows after the switch to 60 Hz (was 120 Hz)",
            &Layout::saved()?,
        );
        frame_rate("@60, the laptop panel is primary", &m)?;
        let last = modes_from(start)?;
        if last != first {
            return Err(format!("THE OTHER MONITORS' MODES CHANGED: {first:?} -> {last:?}").into());
        }
        // A session on a monitor that was already on must leave it as it was.
        back_to(start)?;
        let mut vdd = Vdd::detect()?;
        let before = vdd.state()?;
        timed("create @120 from the starting layout", || {
            vdd.create(mode(120))
        })?;
        timed("put back", || vdd.remove(&before))?;
        let now = Layout::active()?;
        if !now.same(start) {
            print("after putting back", &now);
            return Err("the starting layout was not put back by `remove`".into());
        }
        println!("the other monitors' modes are unchanged; `remove` put the start back");
        Ok(())
    }

    fn primary(start: &Layout) -> Res<()> {
        let m = timed("create @120", || Vdd::detect()?.create(mode(120)))?;
        let layout = Layout::active()?
            .with_vdd_primary()
            .ok_or("the virtual monitor is not extended")?;
        timed("make it primary", || layout.apply())?;
        print("layout while measuring", &Layout::active()?);
        frame_rate("@120, the virtual monitor is primary", &m)?;
        back_to(start)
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

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::Path;

        #[test]
        fn a_layout_text_that_changes_stops_the_engine() {
            assert_eq!(engine_checks("a", "a"), Ok(()));
            let e = engine_checks("a", "b").unwrap_err();
            assert!(e.starts_with("DO NOT RUN THE ENGINE"));
        }

        const NAME: &str = "spike::tests::a_killed_parent_leaves_a_child_that_cleans_up";

        #[test]
        fn pipes_are_found_by_name() {
            assert!(has_pipe("").unwrap(), "Windows always has some");
            assert!(!has_pipe("vetro-no-such-pipe").unwrap());
        }

        /// This same test in another process, as `role`.
        fn role(role: &str, dir: &Path) -> Command {
            let mut c = Command::new(std::env::current_exe().unwrap());
            c.args(["--exact", NAME, "--nocapture"])
                .env("VDD_SPIKE_ROLE", role)
                .env("VDD_SPIKE_DIR", dir);
            c
        }

        fn wait_for(file: &Path) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !file.exists() {
                assert!(Instant::now() < deadline, "{} appears", file.display());
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        /// Real processes, no display: the clean-up writes a file.
        #[test]
        fn a_killed_parent_leaves_a_child_that_cleans_up() {
            let dir = std::env::var_os("VDD_SPIKE_DIR").map(std::path::PathBuf::from);
            match (std::env::var("VDD_SPIKE_ROLE").as_deref(), dir) {
                (Ok(parent), Some(dir)) if parent.starts_with("parent of ") => {
                    let child = &parent["parent of ".len()..];
                    let mut child = spawn(&mut role(child, &dir)).unwrap();
                    // `wait` would close it.
                    let _input = child.stdin.take();
                    child.wait().unwrap();
                }
                (Ok(child @ ("busy" | "ends" | "fails")), Some(dir)) => {
                    let (started, done) = (dir.join("restoring"), dir.join("restored"));
                    let restore = move || {
                        std::fs::write(started, "").unwrap();
                        std::thread::sleep(Duration::from_secs(1));
                        std::fs::write(done, "").unwrap();
                    };
                    let _ = guarded(std::io::stdin(), restore, || {
                        std::fs::write(dir.join("ready"), "").unwrap();
                        if child == "busy" {
                            std::thread::sleep(Duration::from_secs(60));
                        }
                        // The step ends while the restore runs, also because of it: a capture
                        // fails when the mode changes.
                        wait_for(&dir.join("restoring"));
                        if child == "ends" {
                            Ok(())
                        } else {
                            Err("the capture was lost".into())
                        }
                    });
                }
                _ => {
                    for child in ["busy", "ends", "fails"] {
                        let dir = std::env::temp_dir()
                            .join(format!("vdd-spike-{child}-{}", std::process::id()));
                        std::fs::create_dir_all(&dir).unwrap();
                        let mut parent = role(&format!("parent of {child}"), &dir).spawn().unwrap();
                        wait_for(&dir.join("ready"));
                        std::thread::sleep(Duration::from_millis(300));
                        assert!(
                            !dir.join("restoring").exists(),
                            "not while the parent lives"
                        );
                        parent.kill().unwrap();
                        parent.wait().unwrap();
                        wait_for(&dir.join("restored"));
                        std::fs::remove_dir_all(&dir).unwrap();
                    }
                }
            }
        }
    }
}
