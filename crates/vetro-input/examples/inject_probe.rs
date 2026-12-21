//! Live check of the Windows injector (M1-10): puts the virtual monitor on the desktop, covers it
//! with a window of its own, injects touch and pen through `vetro_input` at points inside that
//! window only, and prints what the window received and the inject → `WM_POINTER*` delay.
//! Restores the displays at the end (also on an error).
//!
//! ```text
//! cargo run --release -p vetro-input --example inject_probe
//! ```
//!
//! Needs the Virtual Display Driver (tools/vdd-admin.ps1) and the display lock (it waits up to
//! 10 minutes while another program, such as the engine or vdd_spike, holds it).

#[cfg(not(windows))]
fn main() {
    eprintln!("inject_probe runs on Windows only");
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    probe::main()
}

#[cfg(windows)]
mod probe {
    use std::error::Error;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use vetro_display::vdd::{DisplayLock, Vdd};
    use vetro_display::{Snapshot, VirtualDisplay};
    use vetro_input::win::{Synthetic, monitor_rect};
    use vetro_input::{HOLD_REFRESH, Injector, Pen, PenPhase, Phase, Rect, Touch, Tracker};
    use vetro_protocol::messages::{PointerAction, PointerEvent, PointerTool};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    use windows::Win32::UI::Input::Pointer::{
        GetPointerInfo, GetPointerPenInfo, POINTER_FLAG_CANCELED, POINTER_FLAG_INCONTACT,
        POINTER_FLAG_INRANGE, POINTER_INFO, POINTER_PEN_INFO,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
        PA_NOACTIVATE, PEN_FLAG_BARREL, PEN_FLAG_ERASER, PEN_FLAG_INVERTED, PT_PEN, PostMessageW,
        PostQuitMessage, RegisterClassW, WM_APP, WM_DESTROY, WM_POINTERACTIVATE,
        WM_POINTERCAPTURECHANGED, WM_POINTERDOWN, WM_POINTERENTER, WM_POINTERLEAVE, WM_POINTERUP,
        WM_POINTERUPDATE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        WS_VISIBLE,
    };
    use windows::core::w;

    type Res<T> = Result<T, Box<dyn Error>>;

    const DONE: u32 = WM_APP + 1;

    /// One `WM_POINTER*` message as the window saw it.
    #[derive(Debug, Clone, Copy)]
    struct Got {
        msg: &'static str,
        id: u32,
        pen: bool,
        x: i32,
        y: i32,
        in_range: bool,
        in_contact: bool,
        canceled: bool,
        pressure: u32,
        tilt: (i32, i32),
        pen_flags: u32,
        at: Instant,
    }

    static GOT: OnceLock<Mutex<Sender<Got>>> = OnceLock::new();

    extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let name = match msg {
            WM_POINTERACTIVATE => return LRESULT(PA_NOACTIVATE as isize),
            WM_POINTERDOWN => "down",
            WM_POINTERUPDATE => "update",
            WM_POINTERUP => "up",
            WM_POINTERENTER => "enter",
            WM_POINTERLEAVE => "leave",
            WM_POINTERCAPTURECHANGED => "capture-changed",
            WM_DESTROY => {
                // SAFETY: a plain call on the window's thread.
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            // SAFETY: the arguments Windows passed in.
            _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        };
        let at = Instant::now();
        let id = (wp.0 & 0xFFFF) as u32;
        let mut info = POINTER_INFO::default();
        let mut pen = POINTER_PEN_INFO::default();
        // SAFETY: the id comes with the message being handled, so its data is still there.
        let ok = unsafe { GetPointerInfo(id, &mut info) }.is_ok();
        let is_pen = ok && info.pointerType == PT_PEN;
        // SAFETY: as above.
        if is_pen && unsafe { GetPointerPenInfo(id, &mut pen) }.is_err() {
            pen = POINTER_PEN_INFO::default();
        }
        let f = info.pointerFlags;
        let got = Got {
            msg: name,
            id,
            pen: is_pen,
            x: info.ptPixelLocation.x,
            y: info.ptPixelLocation.y,
            in_range: f.contains(POINTER_FLAG_INRANGE),
            in_contact: f.contains(POINTER_FLAG_INCONTACT),
            canceled: f.contains(POINTER_FLAG_CANCELED),
            pressure: pen.pressure,
            tilt: (pen.tiltX, pen.tiltY),
            pen_flags: pen.penFlags,
            at,
        };
        if let Some(tx) = GOT.get() {
            let _ = tx.lock().map(|tx| tx.send(got));
        }
        // Handled: no promotion to mouse messages or gestures.
        LRESULT(0)
    }

    /// Puts the displays back as they were, also when the probe fails half way.
    struct Restore<'a> {
        vdd: &'a mut Vdd,
        before: Snapshot,
    }

    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            match self.vdd.remove(&self.before) {
                Ok(()) => println!("displays restored"),
                Err(e) => eprintln!("restoring the displays failed: {e} (Win+P fixes it)"),
            }
        }
    }

    pub fn main() -> Res<()> {
        // SAFETY: a plain call before any window exists.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }?;
        let deadline = Instant::now() + Duration::from_secs(600);
        let _lock = loop {
            if let Some(l) = DisplayLock::take()? {
                break l;
            }
            if Instant::now() > deadline {
                return Err("the display lock stayed busy for 10 minutes".into());
            }
            println!("display lock busy (another program changes the displays), waiting");
            std::thread::sleep(Duration::from_secs(10));
        };
        let mut vdd = Vdd::detect()?;
        // The largest, fastest mode: the one the tablet uses, so a monitor already on the
        // desktop is normally left exactly as it is.
        let mode = vdd
            .modes()?
            .into_iter()
            .max_by_key(|m| (u64::from(m.width) * u64::from(m.height), m.refresh_hz))
            .ok_or("the driver offers no mode")?;
        let before = vdd.state()?;
        let mon = vdd.create(mode)?;
        // Restore only what this probe changed.
        let restore = (vdd.state()?.layout != before.layout).then(|| Restore {
            vdd: &mut vdd,
            before,
        });
        std::thread::sleep(Duration::from_millis(500));
        let rect = monitor_rect(&mon.name).ok_or("virtual monitor not on the desktop")?;
        println!(
            "virtual monitor {} at {mode}: {rect:?} ({})",
            mon.name,
            if restore.is_some() {
                "turned on by the probe"
            } else {
                "already on, left as it was"
            }
        );
        let result = run(rect);
        drop(restore);
        result
    }

    fn run(rect: Rect) -> Res<()> {
        let (tx, rx) = channel();
        let _ = GOT.set(Mutex::new(tx));
        // SAFETY: plain calls; the class and the window live until the end of this function.
        let hwnd = unsafe {
            let inst = GetModuleHandleW(None)?;
            let class = w!("vetro-inject-probe");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!("vetro inject probe"),
                WS_POPUP | WS_VISIBLE,
                rect.left,
                rect.top,
                rect.width as i32,
                rect.height as i32,
                None,
                None,
                Some(inst.into()),
                None,
            )?
        };
        let raw = hwnd.0 as isize;
        let injector = std::thread::spawn(move || {
            let r = scenarios(rect, &rx).map_err(|e| e.to_string());
            // SAFETY: the window outlives this thread (the main thread waits for DONE).
            let _ = unsafe { PostMessageW(Some(HWND(raw as _)), DONE, WPARAM(0), LPARAM(0)) };
            r
        });
        let mut msg = MSG::default();
        // SAFETY: the usual message loop on the window's own thread.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == DONE {
                    let _ = DestroyWindow(hwnd);
                    continue;
                }
                DispatchMessageW(&msg);
            }
        }
        injector.join().map_err(|_| "injector thread panicked")??;
        Ok(())
    }

    /// The injector under test. Frames Windows delivers at once (moves, ups, pen) are timed
    /// from the call to their first message; frames it holds (a new touch contact, until the
    /// next frame) are only logged.
    struct Timed<'a> {
        inner: Synthetic,
        rx: &'a Receiver<Got>,
        delays_us: Vec<u64>,
        log: Vec<Got>,
    }

    impl Timed<'_> {
        fn collect(&mut self, t0: Instant, timed: bool) {
            let first = Duration::from_millis(if timed { 200 } else { 30 });
            if let Ok(g) = self.rx.recv_timeout(first) {
                if timed {
                    self.delays_us
                        .push(g.at.saturating_duration_since(t0).as_micros() as u64);
                }
                self.log.push(g);
                while let Ok(g) = self.rx.recv_timeout(Duration::from_millis(20)) {
                    self.log.push(g);
                }
            }
        }
    }

    impl Injector for Timed<'_> {
        fn monitor_rect(&mut self, name: &str) -> Option<Rect> {
            self.inner.monitor_rect(name)
        }
        fn touch(&mut self, frame: &[Touch]) -> Result<(), vetro_input::Error> {
            let t0 = Instant::now();
            let r = self.inner.touch(frame);
            if let Err(e) = &r {
                println!("  touch frame {frame:?} refused: {e}");
            }
            let timed = frame
                .iter()
                .all(|t| matches!(t.phase, Phase::Move | Phase::Up));
            self.collect(t0, r.is_ok() && timed);
            r
        }
        fn pen(&mut self, p: &Pen) -> Result<(), vetro_input::Error> {
            let t0 = Instant::now();
            let r = self.inner.pen(p);
            if let Err(e) = &r {
                println!("  pen {p:?} refused: {e}");
            }
            self.collect(t0, r.is_ok() && p.phase != PenPhase::Cancel);
            r
        }
    }

    fn ev(
        ts: u64,
        id: u32,
        tool: PointerTool,
        action: PointerAction,
        x: f64,
        y: f64,
    ) -> PointerEvent {
        PointerEvent {
            client_ts_us: ts,
            pointer_id: id,
            tool,
            action,
            x: (x * 65_535.0).round() as u16,
            y: (y * 65_535.0).round() as u16,
            pressure: 32_768,
            tilt_x: 30,
            tilt_y: -20,
            rotation_deg: 0,
            buttons: 0,
        }
    }

    fn check(name: &str, ok: bool, detail: String) -> bool {
        println!("{} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
        ok
    }

    /// What the engine's input thread does after a held frame (`Counts::held`).
    fn settle(t: &mut Tracker, inj: &mut Timed<'_>) {
        std::thread::sleep(HOLD_REFRESH);
        t.refresh(inj);
    }

    fn scenarios(rect: Rect, rx: &Receiver<Got>) -> Res<()> {
        let mut inj = Timed {
            inner: Synthetic::new()?,
            rx,
            delays_us: Vec::new(),
            log: Vec::new(),
        };
        let mut t = Tracker::new();
        t.set_rect(Some(rect));
        let mut ts = 1_000u64;
        let mut next = || {
            ts += 4_000;
            ts
        };
        let mut all_ok = true;
        use PointerAction::*;
        use PointerTool::*;
        let msgs = |log: &[Got]| -> Vec<(&'static str, u32, bool)> {
            log.iter().map(|g| (g.msg, g.id, g.canceled)).collect()
        };

        // 1. Ten fingers: down together, 30 moves, up together.
        let at = |i: u32, step: u32| {
            let x = 0.1 + 0.08 * f64::from(i) + 0.001 * f64::from(step);
            let y = if i.is_multiple_of(2) { 0.3 } else { 0.6 } + 0.002 * f64::from(step);
            (x, y)
        };
        let frame = |ts, action, step| -> Vec<PointerEvent> {
            (0..10)
                .map(|i| {
                    let (x, y) = at(i, step);
                    ev(ts, 20 + i, Finger, action, x, y)
                })
                .collect()
        };
        inj.log.clear();
        let c = t.apply(&frame(next(), Down, 0), &mut inj);
        let before_refresh = inj.log.len();
        settle(&mut t, &mut inj);
        let downs: Vec<_> = inj
            .log
            .iter()
            .filter(|g| g.msg == "down")
            .copied()
            .collect();
        let mut worst = 0;
        for g in &downs {
            // Match each delivered down with the nearest expected point.
            let d = (0..10)
                .map(|i| {
                    let (x, y) = at(i, 0);
                    let w = rect.map((x * 65_535.0).round() as u16, (y * 65_535.0).round() as u16);
                    (g.x - w.0).abs().max((g.y - w.1).abs())
                })
                .min()
                .unwrap_or(i32::MAX);
            worst = worst.max(d);
        }
        all_ok &= check(
            "ten contacts down",
            downs.len() == 10 && c.errors == 0 && c.held == 1 && worst <= 1,
            format!(
                "{} WM_POINTERDOWN ({before_refresh} messages before the {} ms refresh), worst position error {worst} px, {c:?}",
                downs.len(),
                HOLD_REFRESH.as_millis()
            ),
        );
        for step in 1..=30 {
            t.apply(&frame(next(), Move, step), &mut inj);
        }
        inj.log.clear();
        let c = t.apply(&frame(next(), Up, 30), &mut inj);
        let ups = inj
            .log
            .iter()
            .filter(|g| g.msg == "up" && !g.canceled)
            .count();
        all_ok &= check(
            "ten contacts up",
            ups == 10 && c.errors == 0,
            format!("{ups} WM_POINTERUP, {c:?}"),
        );

        // 2. A client cancel (palm rejection) of one of two fingers: both are cancelled (a new
        //    device), the other one goes down again.
        t.apply(
            &[
                ev(next(), 40, Finger, Down, 0.5, 0.5),
                ev(next(), 41, Finger, Down, 0.6, 0.5),
            ],
            &mut inj,
        );
        settle(&mut t, &mut inj);
        inj.log.clear();
        let c = t.apply(&[ev(next(), 40, Finger, Cancel, 0.5, 0.5)], &mut inj);
        settle(&mut t, &mut inj);
        let got = msgs(&inj.log);
        all_ok &= check(
            "client cancel",
            c.errors == 0
                && c.held == 1
                && got.iter().filter(|&&(m, _, c)| m == "up" && c).count() == 2
                && got.iter().filter(|&&(m, _, _)| m == "down").count() == 1,
            format!("{got:?}"),
        );
        inj.log.clear();
        let c = t.apply(&[ev(next(), 41, Finger, Up, 0.6, 0.5)], &mut inj);
        let got = msgs(&inj.log);
        all_ok &= check(
            "the other finger lifts normally",
            c.errors == 0 && got.iter().any(|&(m, _, c)| m == "up" && !c),
            format!("{got:?}"),
        );

        // 3. Pen: hover, touch with pressure and tilt, barrel, lift, leave.
        inj.log.clear();
        for i in 0..5 {
            t.apply(
                &[ev(
                    next(),
                    1,
                    Pen,
                    HoverMove,
                    0.3 + 0.01 * f64::from(i),
                    0.5,
                )],
                &mut inj,
            );
        }
        let hover = inj
            .log
            .iter()
            .filter(|g| g.pen && g.in_range && !g.in_contact)
            .count();
        all_ok &= check(
            "pen hover",
            hover >= 5,
            format!("{hover} in-range messages without contact"),
        );
        inj.log.clear();
        let c = t.apply(&[ev(next(), 1, Pen, Down, 0.35, 0.5)], &mut inj);
        let d = inj.log.iter().find(|g| g.msg == "down").copied();
        all_ok &= check(
            "pen down at once: pressure 512/1024, tilt (30, -20)",
            c.errors == 0 && d.is_some_and(|g| g.pen && g.pressure == 512 && g.tilt == (30, -20)),
            format!("{d:?}"),
        );
        let mut barrel = ev(next(), 1, Pen, Move, 0.36, 0.5);
        barrel.buttons = PointerEvent::BUTTON_BARREL;
        inj.log.clear();
        t.apply(&[barrel], &mut inj);
        let b = inj.log.first().copied();
        all_ok &= check(
            "barrel button",
            b.is_some_and(|g| g.pen_flags & PEN_FLAG_BARREL != 0),
            format!("{b:?}"),
        );
        inj.log.clear();
        let c = t.apply(
            &[
                ev(next(), 1, Pen, Up, 0.36, 0.5),
                ev(next(), 1, Pen, HoverMove, 0.37, 0.5),
                ev(next(), 1, Pen, HoverExit, 0.37, 0.5),
            ],
            &mut inj,
        );
        let got: Vec<_> = inj
            .log
            .iter()
            .map(|g| (g.msg, g.in_range, g.in_contact))
            .collect();
        all_ok &= check(
            "pen up, hover, leave",
            c.errors == 0
                // A lift also leaves range; the hover that follows enters it again.
                && got.first() == Some(&("up", false, false))
                && got.iter().any(|g| g.1 && !g.2)
                && got.last().is_some_and(|g| g.0 == "leave"),
            format!("{got:?}"),
        );

        // 4. Eraser end, straight from out of range.
        inj.log.clear();
        let c = t.apply(
            &[
                ev(next(), 2, Eraser, Down, 0.6, 0.6),
                ev(next(), 2, Eraser, Move, 0.61, 0.6),
                ev(next(), 2, Eraser, Up, 0.61, 0.6),
            ],
            &mut inj,
        );
        let e = inj.log.iter().find(|g| g.msg == "down").copied();
        all_ok &= check(
            "eraser",
            c.errors == 0
                && e.is_some_and(|g| {
                    g.pen_flags & (PEN_FLAG_ERASER | PEN_FLAG_INVERTED)
                        == PEN_FLAG_ERASER | PEN_FLAG_INVERTED
                }),
            format!("{e:?}"),
        );
        t.cancel_all(&mut inj);

        // 5. A finger held still for 3 s: Windows keeps it down without updates.
        t.apply(&[ev(next(), 50, Finger, Down, 0.5, 0.4)], &mut inj);
        settle(&mut t, &mut inj);
        inj.log.clear();
        std::thread::sleep(Duration::from_secs(3));
        while let Ok(g) = rx.try_recv() {
            inj.log.push(g);
        }
        let spontaneous = msgs(&inj.log);
        inj.log.clear();
        let c = t.apply(
            &[
                ev(next(), 50, Finger, Move, 0.51, 0.4),
                ev(next(), 50, Finger, Up, 0.51, 0.4),
            ],
            &mut inj,
        );
        let got = msgs(&inj.log);
        all_ok &= check(
            "held 3 s without updates",
            spontaneous.is_empty() && c.errors == 0 && got.iter().any(|&(m, _, c)| m == "up" && !c),
            format!("during the hold {spontaneous:?}, then {got:?}"),
        );

        // 6. Session end with a finger and the pen down: everything cancelled.
        t.apply(
            &[
                ev(next(), 60, Finger, Down, 0.2, 0.8),
                ev(next(), 3, Pen, Down, 0.8, 0.8),
            ],
            &mut inj,
        );
        settle(&mut t, &mut inj);
        inj.log.clear();
        let c = t.cancel_all(&mut inj);
        while let Ok(g) = rx.recv_timeout(Duration::from_millis(100)) {
            inj.log.push(g);
        }
        let got: Vec<_> = inj.log.iter().map(|g| (g.msg, g.pen, g.canceled)).collect();
        all_ok &= check(
            "cancel all at session end",
            c.errors == 0
                && t.idle()
                && got.iter().any(|&(m, pen, c)| m == "up" && pen && c)
                && got.iter().any(|&(m, pen, c)| m == "up" && !pen && c)
                && !got.iter().any(|&(m, _, c)| m == "up" && !c),
            format!("{got:?}, {c:?}"),
        );

        let mut d = inj.delays_us.clone();
        d.sort_unstable();
        let pct = |p: usize| {
            d.get((d.len() * p / 100).min(d.len().saturating_sub(1)))
                .copied()
                .unwrap_or(0)
        };
        println!(
            "LATENCY inject call -> first WM_POINTER* (moves, ups, pen): n={} p50={} us p95={} us p99={} us max={} us",
            d.len(),
            pct(50),
            pct(95),
            pct(99),
            d.last().copied().unwrap_or(0)
        );
        if all_ok {
            Ok(())
        } else {
            Err("some checks failed".into())
        }
    }
}
