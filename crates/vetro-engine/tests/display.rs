//! The virtual monitor through real sessions, with a fake display: created in the client's
//! mode, kept for the grace period, switched on a new mode, removed at start and stop, and a
//! host error (code 5 or 4) when it cannot be created. Nothing here touches the PC's screens.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vetro_display::{Error as DisplayError, Mode, Monitor, Preset, Snapshot, VirtualDisplay};
use vetro_engine::{Config, Control, Engine};
use vetro_protocol::messages::{
    Capabilities, CodecSupport, Configure, ControlMessage, Display, PairToken, Profile,
};
use vetro_transport::{Client, ClientSession, Error, Fingerprint, Identity};

const WAIT: Duration = Duration::from_secs(10);
/// Long enough for a reconnect on a busy runner, short enough for a test.
const GRACE: Duration = Duration::from_secs(2);

/// A virtual monitor that only remembers what was asked of it.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    /// The monitor's mode while it is on the desktop.
    on: Option<Mode>,
    /// What `create` fails with, if anything.
    fail: Option<DisplayError>,
    calls: Vec<String>,
}

impl VirtualDisplay for Fake {
    fn state(&self) -> Result<Snapshot, DisplayError> {
        Ok(match self.on() {
            Some(mode) => Snapshot::new(Preset::Extend, mode.to_string()),
            None => Snapshot::new(Preset::PanelOnly, "off"),
        })
    }

    fn create(&mut self, mode: Mode) -> Result<Monitor, DisplayError> {
        let mut s = self.0.lock().unwrap();
        if let Some(e) = s.fail.clone() {
            return Err(e);
        }
        s.calls.push(format!("create {mode}"));
        s.on = Some(mode);
        Ok(Monitor {
            name: "fake".into(),
            adapter_luid: 1,
        })
    }

    fn remove(&mut self, before: &Snapshot) -> Result<(), DisplayError> {
        let mut s = self.0.lock().unwrap();
        assert_eq!(before.preset, Preset::PanelOnly);
        s.calls.push("remove".into());
        s.on = None;
        Ok(())
    }
}

impl Fake {
    /// On the desktop before the engine starts.
    fn already_on() -> Self {
        let f = Self::default();
        f.0.lock().unwrap().on = Some(Mode::from_mhz(1920, 1200, 60_000));
        f
    }

    fn on(&self) -> Option<Mode> {
        self.0.lock().unwrap().on
    }

    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }

    async fn wait_off(&self) {
        let deadline = Instant::now() + WAIT;
        while self.on().is_some() {
            assert!(Instant::now() < deadline, "the monitor is removed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

struct Running {
    addr: std::net::SocketAddr,
    fp: Fingerprint,
    token: PairToken,
    control: Control,
    stop: tokio::sync::oneshot::Sender<()>,
    run: tokio::task::JoinHandle<Result<(), Error>>,
}

fn start(fake: &Fake) -> Running {
    start_with(fake, None)
}

fn start_with(fake: &Fake, vdd_marker: Option<PathBuf>) -> Running {
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        vdd_grace: GRACE,
        vdd_marker,
        ..Config::default()
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap())
        .unwrap()
        .with_display(Box::new(fake.clone()));
    let (addr, fp) = (engine.local_addr().unwrap(), engine.fingerprint());
    let token = engine.start_pairing().unwrap();
    let control = engine.control();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));
    Running {
        addr,
        fp,
        token,
        control,
        stop,
        run,
    }
}

impl Running {
    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(WAIT, self.run)
            .await
            .expect("engine stops promptly")
            .unwrap()
            .unwrap();
    }
}

fn tablet() -> Client {
    let local = "127.0.0.1:0".parse().unwrap();
    Client::bind(local, &Identity::generate().unwrap()).unwrap()
}

/// Sends `Capabilities` at `refresh_mhz` and returns the `Configure`, if any.
async fn stream(c: &mut ClientSession, refresh_mhz: u32, profile: Profile) -> Option<Configure> {
    let caps = Capabilities {
        display: Some(Display {
            width: 2960,
            height: 1848,
            refresh_mhz,
            density_dpi: 274,
        }),
        codecs: vec![CodecSupport {
            profile,
            max_width: 2960,
            max_height: 1848,
            max_refresh_mhz: 120_000,
        }],
    };
    let caps = ControlMessage::Capabilities(caps);
    c.control_tx.send(&caps).await.unwrap();
    match tokio::time::timeout(WAIT, c.control_rx.recv()).await {
        Ok(Ok(Some(ControlMessage::Configure(cfg)))) => Some(cfg),
        Ok(_) => None,
        Err(_) => panic!("no answer to Capabilities"),
    }
}

async fn closed_with(c: &ClientSession) -> Error {
    tokio::time::timeout(WAIT, c.closed())
        .await
        .expect("session ends")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_monitor_follows_the_sessions() {
    let fake = Fake::already_on();
    let marker = std::env::temp_dir().join(format!("vetro-e2e-{}", std::process::id()));
    let left = r#"{"v":1,"before":"off","left":"1920x1200@60"}"#;
    std::fs::write(&marker, left).unwrap();
    let e = start_with(&fake, Some(marker.clone()));
    fake.wait_off().await; // left by a killed engine: removed before any session

    let t = tablet();
    let mut a = t
        .connect(e.addr, e.fp, Some(e.token.clone()))
        .await
        .unwrap();
    assert_eq!(
        fake.on(),
        None,
        "no monitor before the client's mode is known"
    );
    let cfg = stream(&mut a, 119_998, Profile::HevcMain).await.unwrap();
    assert_eq!(cfg.refresh_mhz, 119_998);
    assert_eq!(fake.on(), Some(Mode::from_mhz(2960, 1848, 120_000)));
    assert!(marker.exists(), "a crash from here on is recovered");
    // A second mode on the same connection is ignored: one stream per connection.
    let again = Capabilities {
        display: Some(Display {
            width: 1920,
            height: 1200,
            refresh_mhz: 60_000,
            density_dpi: 274,
        }),
        codecs: Vec::new(),
    };
    let again = ControlMessage::Capabilities(again);
    a.control_tx.send(&again).await.unwrap();

    // A short drop, then the tablet is back with another mode: switched, never removed.
    drop(a);
    let mut b = t.connect(e.addr, e.fp, None).await.unwrap();
    stream(&mut b, 60_000, Profile::HevcMain).await.unwrap();
    tokio::time::sleep(GRACE + Duration::from_millis(500)).await;
    assert_eq!(
        fake.calls(),
        ["remove", "create 2960x1848@120", "create 2960x1848@60"]
    );

    // Gone for good: the monitor stays for the grace period, then goes.
    drop(b);
    let gone = Instant::now();
    fake.wait_off().await;
    assert!(gone.elapsed() >= GRACE, "kept for the grace period");

    // A clean stop does not wait for the grace period.
    let mut c = t.connect(e.addr, e.fp, None).await.unwrap();
    stream(&mut c, 60_000, Profile::HevcMain).await.unwrap();
    assert!(fake.on().is_some());
    e.stop().await;
    assert_eq!(fake.on(), None);
    assert!(!marker.exists());
}

/// The session `create` fails in, with `fail`: how the host closed it, and the tray's reason.
async fn refused(fail: DisplayError) -> Error {
    let fake = Fake::default();
    fake.0.lock().unwrap().fail = Some(fail.clone());
    let e = start(&fake);
    let t = tablet();
    let mut a = t
        .connect(e.addr, e.fp, Some(e.token.clone()))
        .await
        .unwrap();
    assert_eq!(stream(&mut a, 60_000, Profile::HevcMain).await, None);
    let closed = closed_with(&a).await;
    let reason = || e.control.status().problem;
    assert_eq!(reason(), Some(fail.to_string()));

    // Back again (the PC was fixed): the next connection works.
    fake.0.lock().unwrap().fail = None;
    let mut b = t.connect(e.addr, e.fp, None).await.unwrap();
    assert!(stream(&mut b, 60_000, Profile::HevcMain).await.is_some());
    assert_eq!(reason(), None, "gone once a stream starts");
    e.stop().await;
    closed
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_driver_is_a_host_setup_error() {
    // Code 5: the tablet does not retry what only the owner can fix (#88).
    let closed = refused(DisplayError::DriverMissing).await;
    assert!(matches!(closed, Error::HostSetup), "{closed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_the_driver_does_not_offer_is_a_host_setup_error() {
    let fail = DisplayError::ModeNotOffered {
        wanted: Mode::from_mhz(2960, 1848, 60_000),
        offered: vec![Mode::from_mhz(1920, 1080, 60_000)],
    };
    let closed = refused(fail).await;
    assert!(matches!(closed, Error::HostSetup), "{closed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn any_other_display_failure_stays_a_host_error() {
    // Windows refusing a display change can pass: code 4, which the tablet retries.
    let closed = refused(DisplayError::Os("SetDisplayConfig failed".into())).await;
    assert!(matches!(closed, Error::HostError), "{closed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_usable_codec_a_monitor_the_owner_turned_on_is_left_alone() {
    let fake = Fake::already_on();
    let e = start(&fake);
    let t = tablet();
    let mut a = t
        .connect(e.addr, e.fp, Some(e.token.clone()))
        .await
        .unwrap();
    // Main 10 is not offered (ARCHITECTURE section 5.3).
    assert_eq!(stream(&mut a, 60_000, Profile::HevcMain10).await, None);
    closed_with(&a).await;
    e.stop().await;
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}
