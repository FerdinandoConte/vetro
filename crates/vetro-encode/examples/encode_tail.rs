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
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetProcessInformation,
    };
    use windows::core::Interface;

    // `keep-gpu`: a second device copies a small texture every millisecond, so the GPU never idles
    // between frames. `keep-cpu`: one thread spins, so the CPU package never sleeps.
    const ALL: [&str; 10] = [
        "base", "keep-gpu", "keep-cpu", "timer1", "gpu-prio", "no-qos", "mmcss", "flush",
        "no-copy", "all",
    ];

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
    let mut enc = FfmpegEncoder::open(&dev, &settings).expect("encoder");
    let bars = Bars::new(&dev, settings.width, settings.height).expect("pattern");
    let dxgi: IDXGIDevice = dev.device.cast().expect("IDXGIDevice");
    let interval = Duration::from_secs_f64(1.0 / f64::from(hz));
    let mut au = Vec::new();
    let mut seq = 0u32;
    // Per variant: one list of encode times (ms) per turn.
    let mut times: Vec<Vec<Vec<f64>>> = vec![Vec::new(); variants.len()];
    // Per variant: start (ms) of every frame 6 ms or more over the 7 ms median of the HIL runs.
    let mut slow: Vec<Vec<f64>> = vec![Vec::new(); variants.len()];
    let epoch = Instant::now();
    for _ in 0..turns {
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
            let mmcss = on("mmcss").then(|| Mmcss::register(TASK).expect("mmcss"));
            let mut turn = Vec::new();
            let start = Instant::now();
            let mut next = start;
            while start.elapsed() < Duration::from_secs(u64::from(secs)) {
                if let Some(d) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(d);
                }
                next = (next + interval).max(Instant::now());
                let t = Instant::now();
                enc.encode(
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
                )
                .expect("encode");
                if start.elapsed() > Duration::from_millis(250) {
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    if ms > 13.0 {
                        slow[v].push((t - epoch).as_secs_f64() * 1e3);
                    }
                    turn.push(ms);
                }
                seq += 1;
            }
            drop(mmcss);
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
