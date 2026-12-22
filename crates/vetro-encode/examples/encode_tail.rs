//! Where the encode tail comes from (issue #131, attempt 4): the encoder alone, with one process,
//! thread or GPU setting changed at a time, in turns inside one run.
//!
//! ```text
//! cargo run --release -p vetro-encode --example encode_tail -- [hz] [seconds per turn] [turns] [variants]
//! ```
//! `variants` is a comma-separated list (default: all). Every variant gets one turn, then every
//! variant its second turn, and so on, so a change in the machine's load hits all of them. The
//! first quarter second of a turn is not counted.

#[cfg(not(windows))]
fn main() {
    eprintln!("encode_tail needs Windows");
}

#[cfg(windows)]
fn main() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use vetro_encode::d3d11::{Bars, Device};
    use vetro_encode::ffmpeg::FfmpegEncoder;
    use vetro_encode::mmcss::{Mmcss, TASK};
    use vetro_encode::{Encoder, Profile, Settings};
    use windows::Wdk::Graphics::Direct3D::{
        D3DKMT_NODE_PERFDATA, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO,
        D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo, KMTQAITYPE_NODEPERFDATA,
    };
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    use windows::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_RAW_COUNTER,
        PdhAddEnglishCounterW, PdhCollectQueryData, PdhGetFormattedCounterValue,
        PdhGetRawCounterValue, PdhOpenQueryW,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetSystemTimes,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation, SetThreadAffinityMask, SetThreadInformation,
        THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        THREAD_POWER_THROTTLING_STATE, ThreadPowerThrottling,
    };
    use windows::core::{Interface, PCWSTR, w};

    // `keep-gpu`: a second device copies a small texture every millisecond, so the GPU never idles
    // between frames. `keep-cpu`: one thread spins, so the CPU package never sleeps; `wake-cpu`: it wakes
    // every 0.5 ms or so, the light form.
    // `no-clock`: the base without reading the GPU clock, to show what reading it costs. Names with
    // `=` open the encoder with that option instead of ours (`VETRO_QSV_OPT`).
    const ALL: [&str; 10] = [
        "base",
        "no-clock",
        "no-qos",
        "gpu-prio",
        "wake-cpu",
        "keep-cpu",
        "keep-gpu",
        "mmcss",
        "low_power=0",
        "async_depth=2",
    ];

    /// The clock (MHz) of the GPU's nodes that report one: no administrator rights needed.
    struct Clock(u32);

    impl Clock {
        fn open(dev: &Device) -> Self {
            let dxgi: IDXGIDevice = dev.device.cast().expect("IDXGIDevice");
            // SAFETY: a live device; the struct is a local of the type the call fills.
            unsafe {
                let desc = dxgi
                    .GetAdapter()
                    .and_then(|a| a.GetDesc())
                    .expect("adapter");
                let mut o = D3DKMT_OPENADAPTERFROMLUID {
                    AdapterLuid: desc.AdapterLuid,
                    ..Default::default()
                };
                D3DKMTOpenAdapterFromLuid(&mut o)
                    .ok()
                    .expect("open adapter");
                Self(o.hAdapter)
            }
        }

        fn mhz(&self, node: u32) -> f64 {
            let mut d = D3DKMT_NODE_PERFDATA {
                NodeOrdinal: node,
                ..Default::default()
            };
            let mut q = D3DKMT_QUERYADAPTERINFO {
                hAdapter: self.0,
                Type: KMTQAITYPE_NODEPERFDATA,
                pPrivateDriverData: (&raw mut d).cast(),
                PrivateDriverDataSize: size_of_val(&d) as u32,
            };
            // SAFETY: an open adapter, and a live struct of the size given.
            let r = unsafe { D3DKMTQueryAdapterInfo(&mut q) };
            if r.is_ok() {
                d.Frequency as f64 / 1e6
            } else {
                f64::NAN
            }
        }
    }

    /// The first of the two nodes the Intel driver reports a clock for (2 and 7, always equal).
    const CLOCK_NODE: u32 = 2;

    /// Windows performance counters readable without administrator rights: processor package energy
    /// (RAPL, through the energy meter), then the averages of all processors in [`Meter::AVERAGES`].
    struct Meter(PDH_HQUERY, PDH_HCOUNTER, Vec<PDH_HCOUNTER>);

    impl Meter {
        /// Time in each idle state (%), entries to the deepest one per second, clock against the
        /// nominal one (%).
        /// Then the time in the deepest state (%) of every logical processor.
        const AVERAGES: [PCWSTR; 5] = [
            w!(r"\Processor Information(_Total)\% C1 Time"),
            w!(r"\Processor Information(_Total)\% C2 Time"),
            w!(r"\Processor Information(_Total)\% C3 Time"),
            w!(r"\Processor Information(_Total)\C3 Transitions/sec"),
            w!(r"\Processor Information(_Total)\% Processor Performance"),
        ];

        fn open() -> Self {
            let mut q = PDH_HQUERY::default();
            // SAFETY: a live out-parameter.
            unsafe { PdhOpenQueryW(None, 0, &mut q) };
            let add = |path: PCWSTR| {
                let mut c = PDH_HCOUNTER::default();
                // SAFETY: an open query, a static string and a live out-parameter.
                let r = unsafe { PdhAddEnglishCounterW(q, path, 0, &mut c) };
                assert_eq!(r, 0, "performance counter");
                c
            };
            Self(
                q,
                add(w!(r"\Energy Meter(RAPL_Package0_PKG)\Energy")),
                Self::AVERAGES
                    .into_iter()
                    .map(add)
                    .chain((0..16).map(|i| {
                        let path = format!(r"\Processor Information(0,{i})\% C3 Time");
                        add(PCWSTR(windows::core::HSTRING::from(path).as_ptr()))
                    }))
                    .collect(),
            )
        }

        /// Joules so far (the counter is in picowatt-hours). Starts a new averaging interval.
        fn joules(&self) -> f64 {
            let mut v = PDH_RAW_COUNTER::default();
            // SAFETY: an open query and its counter, and a live out-parameter.
            unsafe {
                PdhCollectQueryData(self.0);
                PdhGetRawCounterValue(self.1, None, &mut v);
            }
            v.FirstValue as f64 * 3.6e-9
        }

        /// The averages between the last two calls of [`Self::joules`].
        fn averages(&self) -> Vec<f64> {
            let value = |c: &PDH_HCOUNTER| {
                let mut v = PDH_FMT_COUNTERVALUE::default();
                // SAFETY: a counter of an open query and a live out-parameter; the format asked
                // for fills the union's `doubleValue`.
                unsafe {
                    PdhGetFormattedCounterValue(*c, PDH_FMT_DOUBLE, None, &mut v);
                    v.Anonymous.doubleValue
                }
            };
            self.2.iter().map(value).collect()
        }
    }

    /// Idle and total CPU time of the whole PC so far, all processors, in 100 ns.
    fn cpu_times() -> (u64, u64) {
        let (mut i, mut k, mut u) = <(FILETIME, FILETIME, FILETIME)>::default();
        // SAFETY: three live out-parameters.
        unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.expect("times");
        let v = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
        (v(i), v(k) + v(u)) // kernel time includes idle time
    }

    fn small_texture(dev: &Device) -> ID3D11Texture2D {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 256,
            Height: 256,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        // SAFETY: a valid description and an out-pointer to a local.
        unsafe { dev.device.CreateTexture2D(&desc, None, Some(&mut t)) }.expect("texture");
        t.expect("texture")
    }

    /// Runs `work` over and over on a thread of its own until dropped.
    struct Background(Arc<AtomicBool>, Option<JoinHandle<()>>);

    impl Background {
        fn start(mut work: impl FnMut() + Send + 'static) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let flag = stop.clone();
            let thread = std::thread::spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    work();
                }
            });
            Self(stop, Some(thread))
        }
    }

    impl Drop for Background {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
            if let Some(t) = self.1.take() {
                let _ = t.join();
            }
        }
    }

    /// Asks Windows to run the calling thread for efficiency (EcoQoS): an E core, a low clock.
    fn eco_thread() {
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        };
        // SAFETY: a live struct of the size given, for the current thread.
        unsafe {
            SetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                (&raw const state).cast(),
                size_of_val(&state) as u32,
            )
        }
        .expect("EcoQoS");
    }

    /// `tpause` into C0.2 for about 40 µs: the core idles but does not count as asleep.
    fn light_sleep() {
        use std::arch::x86_64::{__cpuid_count, _rdtsc};
        use std::sync::LazyLock;
        static HAS: LazyLock<bool> = LazyLock::new(|| __cpuid_count(7, 0).ecx & (1 << 5) != 0);
        assert!(*HAS, "no WAITPKG");
        // SAFETY: the processor has the instruction; it only waits and changes flags.
        unsafe {
            let until = _rdtsc() + 100_000;
            std::arch::asm!("tpause ecx", in("ecx") 0u32, in("eax") until as u32,
                in("edx") (until >> 32) as u32, options(nomem, nostack));
        }
    }

    /// Power throttling off (`true`) or back to Windows' own choice, for this process only.
    fn throttling_off(off: bool) {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: if off {
                PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                    | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
            } else {
                0
            },
            StateMask: 0,
        };
        // SAFETY: a live struct of the size given, for the current process.
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of_val(&state) as u32,
            )
        }
        .expect("power throttling");
    }

    let a: Vec<String> = std::env::args().skip(1).collect();
    let num = |i: usize, d: u32| a.get(i).map_or(d, |s| s.parse().expect("number"));
    let (hz, secs, turns) = (num(0, 120), num(1, 4), num(2, 5));
    let variants: Vec<&str> = a.get(3).map_or(ALL.to_vec(), |s| s.split(',').collect());

    let dev = Device::open(None).expect("device");
    let settings = Settings {
        profile: Profile::HevcMain,
        width: 2960,
        height: 1848,
        refresh_mhz: hz * 1000,
        bitrate_kbps: 50_000,
    };
    // SAFETY: the only thread of this example so far.
    unsafe { std::env::set_var("VETRO_NO_AWAKE", "1") };
    let clock = Clock::open(&dev);
    let meter = Meter::open();
    let mut enc = FfmpegEncoder::open(&dev, &settings).expect("encoder");
    let bars = Bars::new(&dev, settings.width, settings.height).expect("pattern");
    let dxgi: IDXGIDevice = dev.device.cast().expect("IDXGIDevice");
    let interval = Duration::from_secs_f64(1.0 / f64::from(hz));
    let mut au = Vec::new();
    let mut seq;
    // Per variant: one list of encode times (ms) per turn.
    let mut times: Vec<Vec<Vec<f64>>> = vec![Vec::new(); variants.len()];
    // Per variant: start (ms) of every frame 6 ms or more over the 7 ms median of the HIL runs.
    let mut slow: Vec<Vec<f64>> = vec![Vec::new(); variants.len()];
    println!(
        "turn variant            fps    p50    p99  >12ms  MHz before/after  slow before/after  CPU  package"
    );
    let epoch = Instant::now();
    for n in 0..turns {
        for (v, name) in variants.iter().enumerate() {
            let on = |what: &str| {
                *name == what || *name == "all" && !["no-copy", "keep-cpu"].contains(&what)
            };
            if on("timer1") {
                // SAFETY: plain call, undone below.
                unsafe { timeBeginPeriod(1) };
            }
            if on("gpu-prio") {
                // SAFETY: a live device; -7..=7 is allowed without administrator rights.
                unsafe { dxgi.SetGPUThreadPriority(7) }.expect("GPU priority");
            }
            if on("no-qos") {
                throttling_off(true);
            }
            let _gpu = on("keep-gpu").then(|| {
                let dev = Device::open(None).expect("second device");
                let (from, to) = (small_texture(&dev), small_texture(&dev));
                Background::start(move || {
                    // SAFETY: two textures of the same shape on this device, used here only.
                    unsafe {
                        dev.context.CopyResource(&to, &from);
                        dev.context.Flush();
                    }
                    std::thread::sleep(Duration::from_millis(1));
                })
            });
            let _cpu = on("keep-cpu").then(|| Background::start(std::hint::spin_loop));
            // The cheaper ways to keep the CPU awake: on an efficiency core at low clock (`eco`), with
            // the processor's light sleep (`tpause`), or only while a frame is in the encoder
            // (`-enc`).
            let busy = Arc::new(AtomicBool::new(false));
            // `-onp`, `-one`: pinned to the performance or the efficiency cores (i7-1260P: logical
            // processors 0-7 and 8-15).
            let mut pin = [("-onp", 0xff), ("-one", 0xff00)]
                .into_iter()
                .find_map(|(s, mask)| name.contains(s).then_some(mask));
            // `-late-enc`: only from 4 ms into the call, when the bitstream is due.
            let late_start = name.contains("-late").then(|| Duration::from_millis(4));
            let awake = ["spin", "tpause"]
                .contains(&name.split('-').next().unwrap())
                .then(|| {
                    let (eco, tpause) = (name.contains("eco"), name.contains("tpause"));
                    let gated = name.ends_with("-enc").then(|| busy.clone());
                    let mut first = true;
                    Background::start(move || {
                        if std::mem::take(&mut first) {
                            if eco {
                                eco_thread();
                            }
                            if let Some(mask) = pin.take() {
                                // SAFETY: the calling thread, and processors this PC has.
                                unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) };
                            }
                        }
                        if let Some(b) = &gated
                            && !b.load(Ordering::Acquire)
                        {
                            std::thread::park_timeout(Duration::from_millis(20));
                            // Woken for a new frame.
                            if let Some(d) = late_start.filter(|_| b.load(Ordering::Acquire)) {
                                std::thread::sleep(d);
                            }
                            return;
                        }
                        if tpause {
                            light_sleep()
                        } else {
                            std::hint::spin_loop()
                        }
                    })
                });
            let helper = awake.as_ref().filter(|_| name.ends_with("-enc"));
            let helper = helper
                .and_then(|b| b.1.as_ref())
                .map(|t| t.thread().clone());
            let _wake = on("wake-cpu")
                .then(|| Background::start(|| std::thread::sleep(Duration::from_micros(500))));
            let mmcss = on("mmcss").then(|| Mmcss::register(TASK).expect("mmcss"));
            // `awake`: the encoder with its own keep-awake thread (`vetro_encode::awake`).
            let reopen = name.contains('=') || *name == "awake";
            if reopen {
                // SAFETY: no other thread of this example runs now.
                unsafe {
                    if *name == "awake" {
                        std::env::remove_var("VETRO_NO_AWAKE");
                    } else {
                        std::env::set_var("VETRO_QSV_OPT", name);
                    }
                }
                enc = match FfmpegEncoder::open(&dev, &settings) {
                    Ok(e) => e,
                    Err(e) => {
                        println!("{n:>4} {name:<15} does not open: {e}");
                        continue;
                    }
                };
            }
            seq = 0;
            let mut turn = Vec::new();
            // Of every frame: encode ms, GPU MHz just before and just after the encoder call.
            let mut frames: Vec<[f64; 3]> = Vec::new();
            let mut failed = 0;
            let (cpu, joules) = (cpu_times(), meter.joules());
            let start = Instant::now();
            let mut next = start;
            while start.elapsed() < Duration::from_secs(u64::from(secs)) {
                if let Some(d) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(d);
                }
                next = (next + interval).max(Instant::now());
                let mhz = || {
                    if *name == "no-clock" {
                        f64::NAN
                    } else {
                        clock.mhz(CLOCK_NODE)
                    }
                };
                let before = mhz();
                let t = Instant::now();
                if let Some(h) = &helper {
                    busy.store(true, Ordering::Release);
                    h.unpark();
                }
                let done = enc.encode(
                    &mut |s| {
                        if !on("no-copy") {
                            bars.draw(&dev, &s.texture, s.index, seq);
                        }
                        if on("flush") {
                            // SAFETY: a live context, protected for use from several threads.
                            unsafe { dev.context.Flush() };
                        }
                    },
                    seq == 0,
                    &mut au,
                );
                busy.store(false, Ordering::Release);
                if done.is_err() {
                    failed += 1;
                }
                if start.elapsed() > Duration::from_millis(250) {
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    if ms > 13.0 {
                        slow[v].push((t - epoch).as_secs_f64() * 1e3);
                    }
                    turn.push(ms);
                    frames.push([ms, before, mhz()]);
                }
                seq += 1;
            }
            let secs = start.elapsed().as_secs_f64() - 0.25;
            let now = cpu_times();
            let watts = (meter.joules() - joules) / (secs + 0.25);
            let a = meter.averages();
            let idle = format!(
                "C1 {:>4.1} C2 {:>4.1} C3 {:>4.1} % {:>5.0}/s clock {:>3.0} %  C3 per CPU {}",
                a[0],
                a[1],
                a[2],
                a[3],
                a[4],
                a[5..]
                    .iter()
                    .map(|x| format!("{x:.0}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            let load = 100.0 - 100.0 * (now.0 - cpu.0) as f64 / (now.1 - cpu.1) as f64;
            let share = |f: &[[f64; 3]]| f.len() as f64;
            let mean = |f: &[[f64; 3]], i: usize| f.iter().map(|x| x[i]).sum::<f64>() / share(f);
            let late: Vec<[f64; 3]> = frames.iter().copied().filter(|f| f[0] > 12.0).collect();
            let mut sorted = turn.clone();
            sorted.sort_by(f64::total_cmp);
            let at = |q: f64| sorted[((sorted.len() - 1) as f64 * q).round() as usize];
            println!(
                "{n:>4} {name:<15} {:>6.1} {:>6.2} {:>6.2} {:>5.1}%  {:>6.0} / {:<6.0}  {:>6.0} / {:<6.0}  {load:>3.0}%  {watts:>4.1} W  {idle}{}",
                share(&frames) / secs,
                at(0.5),
                at(0.99),
                100.0 * share(&late) / share(&frames),
                mean(&frames, 1),
                mean(&frames, 2),
                mean(&late, 1),
                mean(&late, 2),
                if failed > 0 {
                    format!("  {failed} calls failed")
                } else {
                    String::new()
                }
            );
            if let Ok(dir) = std::env::var("TAIL_CSV") {
                let rows: String = frames
                    .iter()
                    .map(|f| format!("{},{},{}\n", f[0], f[1], f[2]))
                    .collect();
                std::fs::write(format!("{dir}/{n}-{v}-{name}.csv"), rows).expect("csv");
            }
            drop(mmcss);
            drop(awake);
            if reopen {
                // SAFETY: as above.
                unsafe {
                    std::env::remove_var("VETRO_QSV_OPT");
                    std::env::set_var("VETRO_NO_AWAKE", "1");
                }
                enc = FfmpegEncoder::open(&dev, &settings).expect("encoder");
            }
            if on("no-qos") {
                throttling_off(false);
            }
            if on("gpu-prio") {
                // SAFETY: as above.
                unsafe { dxgi.SetGPUThreadPriority(0) }.expect("GPU priority");
            }
            if on("timer1") {
                // SAFETY: matches the call above.
                unsafe { timeEndPeriod(1) };
            }
            times[v].push(turn);
        }
    }

    let pct = |v: &mut [f64], q: f64| {
        v.sort_by(f64::total_cmp);
        v[((v.len() - 1) as f64 * q).round() as usize]
    };
    println!(
        "2960x1848 @{hz} on {}, {turns} turns of {secs} s; ms, median of the turns (lowest-highest)",
        dev.adapter
    );
    for ((name, turns), slow) in variants.iter().zip(&mut times).zip(&slow) {
        let mut line = format!("{name:<9}");
        for q in [0.5, 0.95, 0.99] {
            let mut p: Vec<f64> = turns.iter_mut().map(|t| pct(t, q)).collect();
            let m = pct(&mut p, 0.5);
            line += &format!(
                "  p{:<2} {m:>5.2} ({:.2}-{:.2})",
                q * 100.0,
                p[0],
                p[p.len() - 1]
            );
        }
        // The shape of the tail: frames per 2 ms bucket.
        let mut buckets = [0u32; 20];
        for t in turns.iter().flatten() {
            buckets[((t / 2.0) as usize).min(19)] += 1;
        }
        println!("{line}\n          per 2 ms: {buckets:?}");
        // How strongly the slow frames follow a 15 ms cycle: 0 no, 1 fully (chance: 1/sqrt(n)).
        let angle = |t: &f64| std::f64::consts::TAU * t / 15.0;
        let (c, s) = slow.iter().fold((0.0, 0.0), |(c, s), t| {
            (c + angle(t).cos(), s + angle(t).sin())
        });
        println!(
            "          {} over 13 ms, {:.2} in step with 15 ms",
            slow.len(),
            f64::hypot(c, s) / slow.len().max(1) as f64
        );
    }
}
