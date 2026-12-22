//! Live desktop capture (M1-9) through the real engine: the Virtual Display Driver's monitor,
//! Desktop Duplication, the hardware encoder and QUIC over 127.0.0.1, read by a test client.
//!
//! It changes the PC's screens like the engine does (the virtual monitor in the session's mode,
//! then back as it was) and moves the mouse inside the virtual monitor, so it is ignored by
//! default. Run it on an idle PC with the driver installed and FFmpeg (`FFMPEG_DIR`):
//! `cargo test --release -p vetro-engine --test capture -- --ignored --nocapture`.
//! `VETRO_CAPTURE_MODE` (default `2960x1848@120`) picks the mode; it must be one the driver
//! offers.
//!
//! A black window of the test covers the whole virtual monitor, so the owner's windows cannot
//! make pictures. Phases, each counted in frames that reached the client:
//! still (nothing moves), pointer (the mouse moves: cursor datagrams only), moving (a small
//! window slides across the monitor every few ms), still again. Then the stage times of the
//! moving phase from the engine's telemetry.
//!
//! The PC must be unlocked: the Win+L lock screen is on the normal desktop, so it is captured,
//! but it covers the test's window (and an idle PC that turned its display off shows the lock
//! screen after the wake-up nudge).
#![cfg(windows)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vetro_display::vdd::{DisplayLock, Vdd};
use vetro_display::{Error as DisplayError, Mode, Monitor, Snapshot, VirtualDisplay};
use vetro_engine::{Config, Engine, TestPattern};
use vetro_protocol::datagram::{Datagram, decode_datagram};
use vetro_protocol::messages::{
    Capabilities, CaptureState, CodecSupport, ControlMessage, Display, Profile,
};
use vetro_protocol::{PushOutcome, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, Identity};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, HWND_TOPMOST,
    IDC_ARROW, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SWP_NOACTIVATE,
    SWP_NOSIZE, SetCursorPos, SetWindowPos, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

/// The real driver, remembering the monitor the engine got.
struct Recorder {
    vdd: Vdd,
    monitor: Arc<Mutex<Option<Monitor>>>,
}

impl VirtualDisplay for Recorder {
    fn state(&self) -> Result<Snapshot, DisplayError> {
        self.vdd.state()
    }

    fn create(&mut self, mode: Mode) -> Result<Monitor, DisplayError> {
        let m = self.vdd.create(mode)?;
        *self.monitor.lock().unwrap() = Some(m.clone());
        Ok(m)
    }

    fn remove(&mut self, before: &Snapshot) -> Result<(), DisplayError> {
        self.vdd.remove(before)
    }
}

/// The monitor's rectangle in this (DPI-unaware) process's coordinates.
fn rect(name: &str) -> (i32, i32, i32, i32) {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        for a in (0..).map_while(|i| factory.EnumAdapters1(i).ok()) {
            for o in (0..).map_while(|i| a.EnumOutputs(i).ok()) {
                let d = o.GetDesc().unwrap();
                if String::from_utf16_lossy(&d.DeviceName).trim_end_matches('\0') == name {
                    let r = d.DesktopCoordinates;
                    return (r.left, r.top, r.right - r.left, r.bottom - r.top);
                }
            }
        }
    }
    panic!("no output {name}");
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: forwards what Windows passed in.
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// A black window over the whole monitor and a white square on it that slides while `moving`.
/// Stops the cover window and the mouse thread and puts the pointer back where it was, also
/// when an assertion fails halfway.
struct Restore {
    stop: Arc<AtomicBool>,
    home: POINT,
}

impl Drop for Restore {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The mouse thread's last move (it sleeps 8 ms between moves) lands before this one.
        std::thread::sleep(Duration::from_millis(30));
        // SAFETY: a plain call; the place is where the pointer was before the test.
        let _ = unsafe { SetCursorPos(self.home.x, self.home.y) };
    }
}

fn cover(
    (x, y, w, h): (i32, i32, i32, i32),
    moving: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        // SAFETY: windows created, pumped and destroyed on this thread.
        unsafe {
            let make = |class: PCWSTR, brush, (x, y, w, h): (i32, i32, i32, i32)| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: GetModuleHandleW(None).unwrap().into(),
                    lpszClassName: class,
                    hbrBackground: HBRUSH(GetStockObject(brush).0),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap(),
                    ..Default::default()
                };
                RegisterClassW(&wc);
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    class,
                    class,
                    WS_POPUP | WS_VISIBLE,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    Some(wc.hInstance),
                    None,
                )
                .unwrap()
            };
            let back = make(w!("vetro_capture_cover"), BLACK_BRUSH, (x, y, w, h));
            let side = h / 8;
            let square = make(w!("vetro_capture_square"), WHITE_BRUSH, (x, y, side, side));
            let mut pos = 0;
            while !stop.load(Ordering::Relaxed) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                if moving.load(Ordering::Relaxed) {
                    pos = (pos + 7) % (w - side);
                    let flags = SWP_NOSIZE | SWP_NOACTIVATE;
                    let _ =
                        SetWindowPos(square, Some(HWND_TOPMOST), x + pos, y + h / 2, 0, 0, flags);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            let _ = DestroyWindow(square);
            let _ = DestroyWindow(back);
        }
    })
}

/// What the client saw in one phase.
#[derive(Debug, Default)]
struct Seen {
    frames: u32,
    keyframes: u32,
    cursors: u32,
    /// Cursor positions that said "not visible" (#127).
    hidden: u32,
    shapes: u32,
    states: Vec<CaptureState>,
    /// The newest cursor position (`seq`, x, y, visible).
    last: Option<(u32, i32, i32, bool)>,
}

fn percentile(v: &mut [u64], p: f64) -> f64 {
    v.sort_unstable();
    let i = ((v.len() - 1) as f64 * p).round() as usize;
    v[i] as f64 / 1000.0
}

fn field(line: &str, name: &str) -> u64 {
    let key = format!("\"{name}\":");
    let start = line.find(&key).unwrap() + key.len();
    let digits: String = line[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "changes the PC's screens and moves the mouse; run on an idle PC (module docs)"]
async fn live_desktop_capture_is_damage_driven() {
    if std::env::var_os("FFMPEG_DIR").is_none() {
        eprintln!("skipped: FFMPEG_DIR is not set");
        return;
    }
    let mode = std::env::var("VETRO_CAPTURE_MODE").unwrap_or("2960x1848@120".into());
    let (size, hz) = mode.split_once('@').unwrap();
    let (w, h) = size.split_once('x').unwrap();
    let (w, h, hz): (u32, u32, u32) = (w.parse().unwrap(), h.parse().unwrap(), hz.parse().unwrap());
    let vdd = Vdd::detect().unwrap();
    let offered = vdd.modes().unwrap();
    assert!(
        offered.contains(&Mode::from_mhz(w, h, hz * 1000)),
        "{mode} is not offered: {offered:?}"
    );
    // One program at a time changes the displays: wait for another one to finish.
    let deadline = Instant::now() + Duration::from_secs(600);
    let _lock = loop {
        if let Some(l) = DisplayLock::take().unwrap() {
            break l;
        }
        assert!(Instant::now() < deadline, "the display lock stayed busy");
        eprintln!("display lock busy, waiting");
        tokio::time::sleep(Duration::from_secs(10)).await;
    };

    let dir = std::env::temp_dir().join(format!("vetro-capture-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tele = dir.join("capture.jsonl");
    let marker = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Vetro").join("virtual-monitor-on"));
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        telemetry_out: Some(tele.clone()),
        pattern: TestPattern::Desktop,
        vdd_marker: marker,
        ..Config::default()
    };
    let monitor = Arc::new(Mutex::new(None));
    let display = Recorder {
        vdd,
        monitor: monitor.clone(),
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap())
        .unwrap()
        .with_display(Box::new(display));
    let (addr, fp, token) = (
        engine.local_addr().unwrap(),
        engine.fingerprint(),
        engine.start_pairing().unwrap(),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));
    let client = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let mut session = client.connect(addr, fp, Some(token)).await.unwrap();
    let caps = Capabilities {
        display: Some(Display {
            width: w,
            height: h,
            refresh_mhz: hz * 1000,
            density_dpi: 274,
        }),
        codecs: vec![CodecSupport {
            profile: Profile::HevcMain,
            max_width: w,
            max_height: h,
            max_refresh_mhz: hz * 1000,
        }],
    };
    session
        .control_tx
        .send(&ControlMessage::Capabilities(caps))
        .await
        .unwrap();
    let configure = loop {
        match tokio::time::timeout(Duration::from_secs(20), session.control_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            Some(ControlMessage::Configure(c)) => break c,
            Some(_) => {}
            None => panic!("no Configure"),
        }
    };
    let name = monitor.lock().unwrap().clone().unwrap().name;
    let area = rect(&name);
    eprintln!("capturing {name} at {area:?} (this process's coordinates), {configure:?}");
    let (moving, stop_cover) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let cover_thread = cover(area, moving.clone(), stop_cover.clone());

    // The mouse, put back at the end.
    let mut home = POINT::default();
    // SAFETY: an out-pointer to a local.
    unsafe { GetCursorPos(&mut home) }.unwrap();
    let restore = Restore {
        stop: stop_cover.clone(),
        home,
    };
    let (mouse_on, angle) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicI32::new(0)),
    );
    let mouse = {
        let (on, angle, stop) = (mouse_on.clone(), angle.clone(), stop_cover.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if on.load(Ordering::Relaxed) {
                    let a = f64::from(angle.fetch_add(3, Ordering::Relaxed)).to_radians();
                    let (cx, cy, r) = (
                        area.0 + area.2 / 2,
                        area.1 + area.3 / 4,
                        f64::from(area.3 / 8),
                    );
                    // A pointer Windows hid after touch input shows again only on mouse input:
                    // a one-pixel move, then the exact place.
                    let nudge = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: 1,
                                dwFlags: MOUSEEVENTF_MOVE,
                                ..Default::default()
                            },
                        },
                    };
                    // SAFETY: moves the pointer inside the virtual monitor only.
                    unsafe {
                        SendInput(&[nudge], size_of::<INPUT>() as i32);
                        let _ = SetCursorPos(cx + (r * a.cos()) as i32, cy + (r * a.sin()) as i32);
                    }
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        })
    };

    let link = session.link();
    let mut reassembler = Reassembler::new(ReassemblerConfig {
        frame_timeout_us: 10_000_000,
        ..ReassemblerConfig::for_refresh(configure.refresh_mhz)
    });
    let mut phase = async |name: &str, secs: u64| -> Seen {
        let mut seen = Seen::default();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(secs);
        loop {
            tokio::select! {
                () = tokio::time::sleep_until(deadline.into()) => break,
                m = session.control_rx.recv() => match m.unwrap() {
                    Some(ControlMessage::CursorShape(_)) => seen.shapes += 1,
                    Some(ControlMessage::CaptureState(s)) => seen.states.push(s),
                    _ => {}
                },
                d = link.read_datagram() => match decode_datagram(&d.unwrap()) {
                    Ok(Datagram::Video { header, payload }) => {
                        if let Ok(PushOutcome::Complete(f)) = reassembler.push(0, &header, payload) {
                            seen.frames += 1;
                            seen.keyframes += u32::from(f.info.flags.contains(vetro_protocol::datagram::FrameFlags::KEYFRAME));
                        }
                    }
                    Ok(Datagram::Cursor(p)) => {
                        seen.cursors += 1;
                        seen.hidden += u32::from(!p.visible);
                        if seen.last.is_none_or(|l| p.seq.wrapping_sub(l.0) as i32 > 0) {
                            seen.last = Some((p.seq, p.x, p.y, p.visible));
                        }
                    }
                    Err(e) => panic!("bad datagram: {e:?}"),
                },
            }
        }
        let secs = start.elapsed().as_secs_f64();
        eprintln!(
            "{name:>8}: {:4} frames ({:6.1}/s), {} keyframes, {:4} cursor positions ({:6.1}/s, {} hidden), {} shapes, states {:?}",
            seen.frames,
            f64::from(seen.frames) / secs,
            seen.keyframes,
            seen.cursors,
            f64::from(seen.cursors) / secs,
            seen.hidden,
            seen.shapes,
            seen.states
        );
        seen
    };

    // Mouse input wakes a display Windows turned off when idle: it composes nothing until then.
    mouse_on.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(500)).await;
    mouse_on.store(false, Ordering::Relaxed);
    let settle = phase("settle", 2).await;
    assert!(settle.frames >= 1, "the first picture arrives");
    let still = phase("still", 5).await;
    mouse_on.store(true, Ordering::Relaxed);
    let pointer = phase("pointer", 4).await;
    mouse_on.store(false, Ordering::Relaxed);
    let rest = phase("rest", 1).await;
    let mut at = POINT::default();
    // SAFETY: an out-pointer to a local.
    unsafe { GetCursorPos(&mut at) }.unwrap();
    let t_moving = Instant::now();
    moving.store(true, Ordering::Relaxed);
    let motion = phase("moving", 5).await;
    moving.store(false, Ordering::Relaxed);
    let moving_for = t_moving.elapsed();
    // The last picture of the motion is still on its way for a moment.
    let _tail = phase("tail", 1).await;
    let still2 = phase("still", 3).await;

    drop(restore);
    cover_thread.join().unwrap();
    mouse.join().unwrap();
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // Stage times of the moving phase's frames (the last `moving_for` before the final still).
    let text = std::fs::read_to_string(&tele).unwrap();
    let frames: Vec<_> = text
        .lines()
        .filter(|l| l.contains("\"host_frame\""))
        .collect();
    let last = frames.last().map_or(0, |l| field(l, "capture_us"));
    let from = last.saturating_sub(u64::try_from(moving_for.as_micros()).unwrap() + 3_500_000);
    let (mut cap, mut enc): (Vec<u64>, Vec<u64>) = frames
        .iter()
        .filter(|l| field(l, "capture_us") >= from)
        .map(|l| {
            let (c, s, e) = (
                field(l, "capture_us"),
                field(l, "encode_start_us"),
                field(l, "encode_end_us"),
            );
            (s - c, e - s)
        })
        .unzip();
    if !cap.is_empty() {
        eprintln!(
            "stages over {} moving frames: capture p50 {:.2} ms p99 {:.2} ms; encode p50 {:.2} ms p99 {:.2} ms",
            cap.len(),
            percentile(&mut cap, 0.5),
            percentile(&mut cap, 0.99),
            percentile(&mut enc, 0.5),
            percentile(&mut enc, 0.99)
        );
    }
    eprintln!("telemetry: {}", tele.display());

    assert_eq!(still.frames, 0, "a still desktop is not encoded");
    assert!(
        pointer.cursors > 50,
        "the pointer travels as cursor datagrams"
    );
    assert!(
        pointer.frames <= 1,
        "pointer movement alone makes no frames ({})",
        pointer.frames
    );
    assert!(
        settle.shapes + still.shapes + pointer.shapes >= 1,
        "a cursor shape arrives"
    );
    // The hotspot where the mouse was put, in the monitor's pixels.
    let scale = f64::from(configure.width) / f64::from(area.2);
    let want = (
        (f64::from(at.x - area.0) * scale).round() as i32,
        (f64::from(at.y - area.1) * scale).round() as i32,
    );
    let (_, x, y, visible) = rest.last.or(pointer.last).unwrap();
    eprintln!("pointer at {want:?}, last cursor position ({x}, {y}), visible {visible}");
    assert!(visible && (x - want.0).abs() <= 2 && (y - want.1).abs() <= 2);
    assert!(motion.frames > 50, "moving content is streamed");
    assert_eq!(still2.frames, 0, "frames stop when motion stops");
}
