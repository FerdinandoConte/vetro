//! Input through real sessions (ARCHITECTURE section 5.4): batches from the client reach the
//! injector mapped to the virtual monitor's rectangle, every contact still down is cancelled when the session ends, and each batch is in
//! the telemetry file. A fake display and a fake injector: nothing touches the PC.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vetro_display::{Error as DisplayError, Mode, Monitor, Preset, Snapshot, VirtualDisplay};
use vetro_engine::{Config, Engine};
use vetro_input::{Injector, Pen, Phase, Rect, Touch};
use vetro_protocol::messages::{
    Capabilities, CodecSupport, ControlMessage, Display, InputMessage, PointerAction, PointerEvent,
    PointerTool, Profile,
};
use vetro_transport::{Client, ClientSession, Identity};

const WAIT: Duration = Duration::from_secs(10);
const RECT: Rect = Rect {
    left: 100,
    top: -50,
    width: 2960,
    height: 1848,
};

struct FakeDisplay;

impl VirtualDisplay for FakeDisplay {
    fn state(&self) -> Result<Snapshot, DisplayError> {
        Ok(Snapshot::new(Preset::PanelOnly, "off"))
    }
    fn create(&mut self, _: Mode) -> Result<Monitor, DisplayError> {
        Ok(Monitor {
            name: r"\\.\DISPLAY9".into(),
            adapter_luid: 1,
        })
    }
    fn remove(&mut self, _: &Snapshot) -> Result<(), DisplayError> {
        Ok(())
    }
}

/// Every touch frame injected, per session (one injector each).
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Vec<Touch>>>>);

struct FakeInjector(Log);

impl Injector for FakeInjector {
    fn monitor_rect(&mut self, name: &str) -> Option<Rect> {
        (name == r"\\.\DISPLAY9").then_some(RECT)
    }
    fn touch(&mut self, frame: &[Touch]) -> Result<(), vetro_input::Error> {
        self.0.0.lock().unwrap().push(frame.to_vec());
        Ok(())
    }
    fn pen(&mut self, _: &Pen) -> Result<(), vetro_input::Error> {
        Ok(())
    }
}

impl Log {
    fn frames(&self) -> Vec<Vec<Touch>> {
        self.0.lock().unwrap().clone()
    }

    async fn wait_for(&self, n: usize) -> Vec<Vec<Touch>> {
        let deadline = Instant::now() + WAIT;
        loop {
            let f = self.frames();
            if f.len() >= n {
                return f;
            }
            assert!(Instant::now() < deadline, "{n} frames injected, got {f:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn finger(ts: u64, id: u32, action: PointerAction, x: u16, y: u16) -> PointerEvent {
    PointerEvent {
        client_ts_us: ts,
        pointer_id: id,
        tool: PointerTool::Finger,
        action,
        x,
        y,
        pressure: 0,
        tilt_x: 0,
        tilt_y: 0,
        rotation_deg: 0,
        buttons: 0,
    }
}

async fn send(c: &mut ClientSession, events: Vec<PointerEvent>) {
    c.input_tx.send(&InputMessage::Batch(events)).await.unwrap();
}

async fn configure(c: &mut ClientSession) {
    let caps = ControlMessage::Capabilities(Capabilities {
        display: Some(Display {
            width: 2960,
            height: 1848,
            refresh_mhz: 60_000,
            density_dpi: 274,
        }),
        codecs: vec![CodecSupport {
            profile: Profile::HevcMain,
            max_width: 2960,
            max_height: 1848,
            max_refresh_mhz: 60_000,
        }],
    });
    c.control_tx.send(&caps).await.unwrap();
    let reply = tokio::time::timeout(WAIT, c.control_rx.recv()).await;
    assert!(matches!(reply, Ok(Ok(Some(ControlMessage::Configure(_))))));
}

#[tokio::test(flavor = "multi_thread")]
async fn touches_reach_the_monitor_and_end_with_the_session() {
    let dir = std::env::temp_dir().join(format!("vetro-input-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let jsonl = dir.join("t.jsonl");
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        telemetry_out: Some(jsonl.clone()),
        ..Config::default()
    };
    let log = Log::default();
    let l = log.clone();
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap())
        .unwrap()
        .with_display(Box::new(FakeDisplay))
        .with_input(Arc::new(move || {
            Ok(Box::new(FakeInjector(l.clone())) as Box<dyn Injector>)
        }));
    let (addr, fp) = (engine.local_addr().unwrap(), engine.fingerprint());
    let token = engine.start_pairing().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));

    let t = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let mut c = t.connect(addr, fp, Some(token)).await.unwrap();
    configure(&mut c).await;
    send(
        &mut c,
        vec![
            finger(10, 7, PointerAction::Down, 0, 0),
            finger(10, 8, PointerAction::Down, 65_535, 65_535),
        ],
    )
    .await;
    send(&mut c, vec![finger(20, 7, PointerAction::Move, 32_768, 0)]).await;
    let frames = log.wait_for(2).await;
    let down = &frames[0];
    assert_eq!(down.len(), 2);
    assert_eq!(
        (down[0].x, down[0].y, down[0].phase),
        (100, -50, Phase::Down)
    );
    assert_eq!((down[1].x, down[1].y), (100 + 2959, -50 + 1847));
    // The held down frame may be repeated (10 ms refresh) before the move.
    let moved = frames.iter().skip(1).find(|f| f[0].x != 100).cloned();
    let moved = match moved {
        Some(m) => m,
        None => log.wait_for(frames.len() + 1).await.pop().unwrap(),
    };
    assert_eq!((moved[0].x, moved[0].phase), (100 + 1480, Phase::Move));

    // The tablet goes away with both fingers down: the host cancels them.
    drop(c);
    let deadline = Instant::now() + WAIT;
    loop {
        let f = log.frames();
        if let Some(last) = f.last()
            && last.len() == 2
            && last.iter().all(|t| t.phase == Phase::Cancel)
        {
            break;
        }
        assert!(Instant::now() < deadline, "contacts cancelled: {f:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    stop.send(()).unwrap();
    tokio::time::timeout(WAIT, run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = std::fs::read_to_string(&jsonl).unwrap();
    let inputs: Vec<_> = text
        .lines()
        .filter(|l| l.contains(r#""type":"input""#))
        .collect();
    assert_eq!(inputs.len(), 2, "{text}");
    assert!(inputs[0].contains(r#""client_us":10,"#), "{}", inputs[0]);
    assert!(inputs[0].contains(r#""events":2,"frames":1,"rejected":0,"errors":0"#));
    std::fs::remove_dir_all(&dir).unwrap();
}
