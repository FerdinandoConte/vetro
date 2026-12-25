//! The tray contract against a real engine: status, settings, errors, pairing through the
//! tray, `paired.json` across a restart, unpair closing the running session (and only that
//! device's), and streaming
//! that goes on when the tray disconnects. On Windows the tray talks over the real named pipe
//! (`ipc::serve_pipe`, `pipe::connect`); elsewhere over an in-memory stream.

mod common;

use common::{scratch, unhex};
use serde_json::Value;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf,
};
use vetro_engine::{Config, Engine, ipc};
use vetro_ipc::{
    INVALID_REQUEST, MAX_MESSAGE, METHOD_NOT_FOUND, PARSE_ERROR, Request, RpcError, ServerMessage,
    Status,
};
use vetro_protocol::datagram::{Datagram, decode_datagram};
use vetro_protocol::messages::{
    Capabilities, CodecSupport, ControlMessage, Display, PairToken, Profile,
};
use vetro_protocol::{PushOutcome, Reassembler, ReassemblerConfig};
use vetro_transport::{Client, ClientSession, Error, Fingerprint, Identity};

const REFRESH_MHZ: u32 = 60_000;
const WAIT: Duration = Duration::from_secs(10);

struct Running {
    engine_addr: SocketAddr,
    engine_fp: Fingerprint,
    stop: tokio::sync::oneshot::Sender<()>,
    run: tokio::task::JoinHandle<Result<(), Error>>,
    tray: Box<dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = Tray>>>>,
    #[cfg(windows)]
    pipe_task: tokio::task::JoinHandle<()>,
}

fn start(tag: &str, paired_file: Option<&Path>) -> Running {
    start_with(
        tag,
        Config {
            paired_file: paired_file.map(Path::to_owned),
            ..Config::default()
        },
    )
}

fn start_with(tag: &str, cfg: Config) -> Running {
    let cfg = Config {
        bind: "127.0.0.1:0".parse().unwrap(),
        ..cfg
    };
    let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
    let control = engine.control();
    let (engine_addr, engine_fp) = (engine.local_addr().unwrap(), engine.fingerprint());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let run = tokio::spawn(engine.run(async {
        let _ = stopped.await;
    }));

    #[cfg(windows)]
    {
        let name = format!(r"\\.\pipe\vetro-engine-test-{tag}-{}", std::process::id());
        let listener = vetro_ipc::pipe::Listener::bind(&name).unwrap();
        let pipe_task = tokio::spawn(ipc::serve_pipe(listener, control));
        let tray = Box::new(move || {
            let name = name.clone();
            Box::pin(async move { Tray::new(vetro_ipc::pipe::connect(&name).await.unwrap()) })
                as std::pin::Pin<Box<dyn Future<Output = Tray>>>
        });
        Running {
            engine_addr,
            engine_fp,
            stop,
            run,
            tray,
            pipe_task,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = tag;
        let tray = Box::new(move || {
            let control = control.clone();
            Box::pin(async move {
                let (a, b) = tokio::io::duplex(4096);
                tokio::spawn(ipc::serve(b, control));
                Tray::new(a)
            }) as std::pin::Pin<Box<dyn Future<Output = Tray>>>
        });
        Running {
            engine_addr,
            engine_fp,
            stop,
            run,
            tray,
        }
    }
}

impl Running {
    async fn tray(&self) -> Tray {
        (self.tray)().await
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        tokio::time::timeout(WAIT, self.run)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        #[cfg(windows)]
        self.pipe_task.abort();
    }
}

trait Stream: AsyncRead + AsyncWrite + Send {}
impl<T: AsyncRead + AsyncWrite + Send> Stream for T {}

/// A minimal tray client.
struct Tray {
    rd: BufReader<ReadHalf<Box<dyn Stream + Unpin>>>,
    wr: WriteHalf<Box<dyn Stream + Unpin>>,
    id: u64,
}

impl Tray {
    fn new(s: impl Stream + Unpin + 'static) -> Self {
        let (rd, wr) = tokio::io::split(Box::new(s) as Box<dyn Stream + Unpin>);
        Self {
            rd: BufReader::new(rd),
            wr,
            id: 0,
        }
    }

    async fn send_raw(&mut self, line: &[u8]) {
        self.wr.write_all(line).await.unwrap();
    }

    /// The next line from the engine; `None` once it closed the connection.
    async fn next(&mut self) -> Option<ServerMessage> {
        let mut line = Vec::new();
        let n = tokio::time::timeout(WAIT, self.rd.read_until(b'\n', &mut line))
            .await
            .expect("engine answers")
            .unwrap();
        (n > 0).then(|| vetro_ipc::parse_server_message(&line).unwrap())
    }

    /// Sends `req` and returns its reply, skipping status notifications.
    async fn call(&mut self, req: Request) -> Result<Value, RpcError> {
        self.id += 1;
        self.send_raw(req.to_line(self.id).as_bytes()).await;
        loop {
            match self.next().await.expect("reply") {
                ServerMessage::Result { id, result } if id == self.id => return Ok(result),
                ServerMessage::Error {
                    id: Some(id),
                    error,
                } if id == self.id => return Err(error),
                ServerMessage::Status(_) => {}
                m => panic!("unexpected {m:?}"),
            }
        }
    }

    /// `status`, or `None` when the engine closed this connection (no slot for it).
    #[cfg(windows)]
    async fn try_status(&mut self) -> Option<Status> {
        self.id += 1;
        let line = Request::Status.to_line(self.id);
        self.wr.write_all(line.as_bytes()).await.ok()?;
        let mut reply = Vec::new();
        let n = tokio::time::timeout(WAIT, self.rd.read_until(b'\n', &mut reply))
            .await
            .expect("engine answers or closes")
            .ok()?;
        match vetro_ipc::parse_server_message(&reply[..n]).ok()? {
            ServerMessage::Result { result, .. } => serde_json::from_value(result).ok(),
            _ => None,
        }
    }

    async fn status(&mut self) -> Status {
        serde_json::from_value(self.call(Request::Status).await.unwrap()).unwrap()
    }

    /// Waits for a notification that satisfies `f`.
    async fn event_until(&mut self, f: impl Fn(&Status) -> bool) -> Status {
        loop {
            if let Some(ServerMessage::Status(s)) = self.next().await
                && f(&s)
            {
                return s;
            }
        }
    }
}

fn uri_param<'a>(uri: &'a str, k: &str) -> &'a str {
    uri.strip_prefix("vetro://pair?")
        .unwrap()
        .split('&')
        .find_map(|kv| kv.strip_prefix(k)?.strip_prefix('='))
        .unwrap()
}

/// Starts the stream and returns once `n` complete frames arrived.
async fn stream_frames(c: &mut ClientSession, n: usize, start: bool) {
    if start {
        let caps = Capabilities {
            display: Some(Display {
                width: 1280,
                height: 800,
                refresh_mhz: REFRESH_MHZ,
                density_dpi: 160,
            }),
            codecs: vec![CodecSupport {
                profile: Profile::HevcMain,
                max_width: 1280,
                max_height: 800,
                max_refresh_mhz: REFRESH_MHZ,
            }],
        };
        c.control_tx
            .send(&ControlMessage::Capabilities(caps))
            .await
            .unwrap();
        let reply = c.control_rx.recv().await.unwrap();
        assert!(
            matches!(reply, Some(ControlMessage::Configure(_))),
            "{reply:?}"
        );
    }
    let mut r = Reassembler::new(ReassemblerConfig {
        frame_timeout_us: 10_000_000,
        ..ReassemblerConfig::for_refresh(REFRESH_MHZ)
    });
    let mut got = 0;
    while got < n {
        let d = tokio::time::timeout(WAIT, c.read_datagram())
            .await
            .expect("frames keep coming")
            .unwrap();
        let Ok(Datagram::Video { header, payload }) = decode_datagram(&d) else {
            panic!("video fragment");
        };
        if let PushOutcome::Complete(_) = r.push(0, &header, payload).unwrap() {
            got += 1;
        }
    }
}

async fn close_code(c: &ClientSession) -> u64 {
    match tokio::time::timeout(WAIT, c.closed())
        .await
        .expect("session ends")
    {
        Error::Connection(quinn::ConnectionError::ApplicationClosed(a)) => {
            a.error_code.into_inner()
        }
        // The transport reports close code 2 as this.
        Error::NotPaired => 2,
        e => panic!("unexpected end: {e}"),
    }
}

fn stored(path: &Path) -> Vec<Fingerprint> {
    vetro_engine::paired::load(path).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clean_stop_is_announced_to_the_tray() {
    let e = start("stopping", None);
    let mut t = e.tray().await;
    let s = t.call(Request::Subscribe).await.unwrap();
    assert_eq!(s["stopping"], false);
    e.stop().await;
    t.event_until(|s| s.stopping).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn contract_status_settings_and_errors() {
    let e = start("contract", None);
    let mut t = e.tray().await;

    let s = t.status().await;
    assert_eq!(s.ipc_version, vetro_ipc::IPC_VERSION);
    assert_eq!(s.host_fingerprint, e.engine_fp.to_string());
    assert_eq!(s.listen, e.engine_addr.to_string());
    assert!(!s.pairing && s.session.is_none() && s.devices.is_empty());

    let settings = t.call(Request::SettingsGet).await.unwrap();
    assert_eq!(settings["bitrate_kbps"], 50_000);
    let set = t
        .call(Request::SettingsSet {
            bitrate_kbps: 20_000,
        })
        .await
        .unwrap();
    assert_eq!(set["bitrate_kbps"], 20_000);
    assert_eq!(set["bind"], e.engine_addr.to_string());

    // Errors are answered and the connection stays usable.
    t.send_raw(b"{\"jsonrpc\":\"2.0\",\"id\":40,\"method\":\"engine.reboot\"}\n")
        .await;
    let Some(ServerMessage::Error {
        id: Some(40),
        error,
    }) = t.next().await
    else {
        panic!("unknown method");
    };
    assert_eq!(error.code, METHOD_NOT_FOUND);
    t.send_raw(b"{oops\n").await;
    let Some(ServerMessage::Error { id: None, error }) = t.next().await else {
        panic!("parse error");
    };
    assert_eq!(error.code, PARSE_ERROR);

    // Pairing from the tray: the QR content names this engine; stop closes the window.
    let p = t.call(Request::PairingStart).await.unwrap();
    let uri = p["uri"].as_str().unwrap();
    assert_eq!(uri_param(uri, "fp"), e.engine_fp.to_string());
    assert_eq!(uri_param(uri, "t").len(), 32);
    assert_eq!(p["expires_in_s"], 300);
    assert!(t.status().await.pairing);
    t.call(Request::PairingStop).await.unwrap();
    assert!(!t.status().await.pairing);
    let token = PairToken(unhex(uri_param(uri, "t")));
    let tablet = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    assert!(
        tablet
            .connect(e.engine_addr, e.engine_fp, Some(token))
            .await
            .is_err(),
        "stopped token is dead"
    );

    // A line over the limit is refused and the connection closed.
    let mut big = vec![b' '; MAX_MESSAGE + 10];
    big.push(b'\n');
    t.send_raw(&big).await;
    let Some(ServerMessage::Error { id: None, error }) = t.next().await else {
        panic!("too large");
    };
    assert_eq!(error.code, INVALID_REQUEST);
    assert_eq!(t.next().await, None);
    e.stop().await;
}

/// #216. Each engine here is a new one on the same file, as after a crash or a reboot.
#[tokio::test(flavor = "multi_thread")]
async fn a_cap_set_by_the_user_survives_a_restart_and_a_later_default() {
    let dir = scratch("cap");
    let file = dir.join("settings.json");
    let started = std::cell::Cell::new(0);
    let engine = |default| {
        started.set(started.get() + 1);
        start_with(
            &format!("cap{}", started.get()), // a pipe name each: the last one may still be closing
            Config {
                settings_file: Some(file.clone()),
                bitrate_kbps: default,
                ..Config::default()
            },
        )
    };
    let get = async |e: &Running| {
        let mut t = e.tray().await;
        t.call(Request::SettingsGet).await.unwrap()["bitrate_kbps"].clone()
    };
    let set = async |e: &Running, bitrate_kbps| {
        let mut t = e.tray().await;
        t.call(Request::SettingsSet { bitrate_kbps }).await
    };

    // Never set: the default, also after it changed, and it is not saved.
    for default in [50_000, 15_000] {
        let e = engine(default);
        assert_eq!(get(&e).await, default);
        e.stop().await;
        assert!(!file.exists());
    }
    // Set, even to the value that is the default today: kept over another default.
    let e = engine(50_000);
    assert_eq!(set(&e, 50_000).await.unwrap()["bitrate_kbps"], 50_000);
    e.stop().await;
    let e = engine(15_000);
    assert_eq!(get(&e).await, 50_000);

    // A cap that cannot be saved is refused, and the old one stays in force.
    let tmp = dir.join("settings.json.tmp");
    std::fs::create_dir(&tmp).unwrap();
    let refused = set(&e, 20_000).await.unwrap_err().message;
    let why = refused.strip_prefix("the bitrate was not saved, the old one stays: ");
    assert!(why.is_some_and(|w| !w.is_empty()), "{refused}");
    assert_eq!(get(&e).await, 50_000);
    std::fs::remove_dir(&tmp).unwrap();
    e.stop().await;

    // Damaged or out of range: the default, and the next choice replaces the file.
    for bad in ["", "{", r#"{"v":1,"bitrate_kbps":999}"#] {
        std::fs::write(&file, bad).unwrap();
        let e = engine(15_000);
        assert_eq!(get(&e).await, 15_000, "{bad}");
        set(&e, 20_000).await.unwrap();
        e.stop().await;
        let e = engine(15_000);
        assert_eq!(get(&e).await, 20_000);
        e.stop().await;
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `--ignore-settings`: a HIL run measures its build's default, and leaves the user's cap alone.
#[tokio::test(flavor = "multi_thread")]
async fn ignored_settings_are_neither_read_nor_written() {
    let dir = scratch("ignore");
    let file = dir.join("settings.json");
    let saved = r#"{"v":1,"bitrate_kbps":20000}"#;
    std::fs::write(&file, saved).unwrap();
    for (tag, ignore_settings, cap) in [("ignore1", true, 50_000), ("ignore2", false, 20_000)] {
        let e = start_with(
            tag,
            Config {
                settings_file: Some(file.clone()),
                ignore_settings,
                bitrate_kbps: 50_000,
                ..Config::default()
            },
        );
        let mut t = e.tray().await;
        let got = t.call(Request::SettingsGet).await.unwrap();
        assert_eq!(got["bitrate_kbps"], cap);
        if ignore_settings {
            let bitrate_kbps = 30_000;
            let set = t.call(Request::SettingsSet { bitrate_kbps }).await.unwrap();
            assert_eq!(set["bitrate_kbps"], bitrate_kbps, "in force, in memory");
        }
        drop(t);
        e.stop().await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn tray_pairs_persists_unpairs_and_never_stops_the_stream() {
    let dir = scratch("flow");
    let file = dir.join("paired.json");
    let tablet = Client::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();

    // Pair through the tray.
    let e = start("flow1", Some(&file));
    let mut t = e.tray().await;
    let sub: Status = serde_json::from_value(t.call(Request::Subscribe).await.unwrap()).unwrap();
    assert!(sub.devices.is_empty());
    let p = t.call(Request::PairingStart).await.unwrap();
    let uri = p["uri"].as_str().unwrap().to_owned();
    t.event_until(|s| s.pairing).await;
    let token = PairToken(unhex(uri_param(&uri, "t")));
    let mut c = tablet
        .connect(e.engine_addr, e.engine_fp, Some(token))
        .await
        .unwrap();
    stream_frames(&mut c, 10, true).await;
    let s = t.event_until(|s| s.session.is_some()).await;
    assert!(!s.pairing, "the used token closes the window");
    let peer = s.session.unwrap();
    assert_eq!(s.devices.len(), 1);
    assert_eq!(s.devices[0].fingerprint, peer);
    assert_eq!(
        stored(&file)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        [peer.as_str()]
    );

    // The tray quits like the real one: stops a window it shows (none is open by now), then goes
    // away; the stream does not notice.
    t.call(Request::PairingStop).await.unwrap();
    drop(t);
    stream_frames(&mut c, 30, false).await;
    e.stop().await;
    assert_eq!(close_code(&c).await, 0);

    // After a restart the stored pairing still holds: no token needed.
    let e = start("flow2", Some(&file));
    let mut c = tablet
        .connect(e.engine_addr, e.engine_fp, None)
        .await
        .unwrap();
    stream_frames(&mut c, 10, true).await;

    // Unpair from a new tray closes the running session at once and is saved.
    let mut t = e.tray().await;
    let list = t.call(Request::DevicesList).await.unwrap();
    assert_eq!(list["devices"][0]["fingerprint"], peer.as_str());
    let fingerprint = unhex(&peer);
    let r = t
        .call(Request::DevicesUnpair { fingerprint })
        .await
        .unwrap();
    assert_eq!(r["removed"], true);
    assert_eq!(
        close_code(&c).await,
        2,
        "unpaired session closes with not-paired"
    );
    assert!(stored(&file).is_empty());
    assert!(
        tablet
            .connect(e.engine_addr, e.engine_fp, None)
            .await
            .is_err()
    );
    let s = t.status().await;
    assert!(s.devices.is_empty());
    let r = t
        .call(Request::DevicesUnpair { fingerprint })
        .await
        .unwrap();
    assert_eq!(r["removed"], false);
    e.stop().await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The session loop's unpair wake-up: unpairing another device leaves the live stream running,
/// unpairing the streaming device closes its session with code 2 at once. The transport only
/// revokes trust, so without the wake-up that session would never end.
#[tokio::test(flavor = "multi_thread")]
async fn unpair_while_streaming_closes_only_that_devices_session_promptly() {
    let e = start("kick", None);
    let mut t = e.tray().await;

    // Two tablets paired through the tray; the second session replaces the first.
    let mut tablets = Vec::new();
    for _ in 0..2 {
        let id = Identity::generate().unwrap();
        let tablet = Client::bind("127.0.0.1:0".parse().unwrap(), &id).unwrap();
        let p = t.call(Request::PairingStart).await.unwrap();
        let token = PairToken(unhex(uri_param(p["uri"].as_str().unwrap(), "t")));
        let mut c = tablet
            .connect(e.engine_addr, e.engine_fp, Some(token))
            .await
            .unwrap();
        stream_frames(&mut c, 5, true).await;
        tablets.push((unhex::<32>(&id.fingerprint().to_string()), tablet, c));
    }
    let [(first, _, a), (second, _, b)] = &mut tablets[..] else {
        unreachable!()
    };
    assert_eq!(close_code(a).await, 0, "replaced by the second tablet");

    // A wake-up for another device: the live session checks its peer and keeps streaming.
    let r = t
        .call(Request::DevicesUnpair {
            fingerprint: *first,
        })
        .await
        .unwrap();
    assert_eq!(r["removed"], true);
    stream_frames(b, 30, false).await;

    // Its own device: closed while frames are flowing, well within the bound.
    let asked = std::time::Instant::now();
    let r = t
        .call(Request::DevicesUnpair {
            fingerprint: *second,
        })
        .await
        .unwrap();
    assert_eq!(r["removed"], true);
    assert_eq!(close_code(b).await, 2, "closed with not-paired");
    let took = asked.elapsed();
    assert!(
        took < Duration::from_secs(2),
        "session ended after {took:?}"
    );
    e.stop().await;
}

/// `ipc::MAX_CLIENTS` trays at once: one more is closed on connect, and a freed slot is
/// reused.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn a_fifth_tray_is_refused_until_a_slot_frees() {
    let e = start("limit", None);
    let mut held = Vec::new();
    for _ in 0..ipc::MAX_CLIENTS {
        let mut t = e.tray().await;
        assert!(t.try_status().await.is_some(), "within the limit");
        held.push(t);
    }
    let mut extra = e.tray().await;
    assert_eq!(extra.try_status().await, None, "over the limit: closed");

    drop(held.pop());
    // The slot comes back once the engine has seen that tray's EOF.
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        if e.tray().await.try_status().await.is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "a freed slot is reused"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for t in &mut held {
        assert!(t.try_status().await.is_some(), "held trays are unaffected");
    }
    e.stop().await;
}
