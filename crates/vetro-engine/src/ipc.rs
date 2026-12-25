//! Serves the tray contract of `vetro-ipc` (ARCHITECTURE section 5.6) on one connection.
//!
//! Each connection runs on its own task and only calls [`Control`], which never waits on the
//! session loop, so a tray that stalls, misbehaves or disconnects cannot touch streaming. A
//! subscriber that reads slowly only delays its own notifications, and those coalesce (the
//! latest status wins). Nothing a tray sends or receives is logged: `pairing.start` replies
//! carry the one-time token.

use crate::{Control, PairingLease};
use std::io;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use tokio::time::Instant;
use vetro_ipc::{
    Devices, ENGINE_ERROR, Empty, INVALID_REQUEST, MAX_MESSAGE, Request, RpcError, Status,
    Unpaired, error_line, parse_request, result_line, status_event_line,
};
use vetro_transport::Fingerprint;

/// Tray connections served at once; more are dropped on connect.
pub const MAX_CLIENTS: usize = 4;

/// A connection that has not subscribed is closed after this long without a complete request,
/// so a client that connects and never sends cannot hold one of the [`MAX_CLIENTS`] slots.
pub const IDLE_LIMIT: Duration = Duration::from_secs(30);

/// Answers requests until the peer closes, idles past [`IDLE_LIMIT`] without a subscription,
/// sends an over-long line (answered with [`INVALID_REQUEST`], then closed) or an I/O error.
pub async fn serve<S: AsyncRead + AsyncWrite>(stream: S, control: Control) -> io::Result<()> {
    serve_for(stream, control, IDLE_LIMIT).await
}

async fn serve_for<S: AsyncRead + AsyncWrite>(
    stream: S,
    control: Control,
    idle_limit: Duration,
) -> io::Result<()> {
    let mut window = OwnedWindow::new(control.clone());
    let (rd, mut wr) = tokio::io::split(stream);
    let mut rd = BufReader::new(rd);
    let mut line = Vec::new();
    let mut events: Option<watch::Receiver<Status>> = None;
    let idle = tokio::time::sleep(idle_limit);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            n = read_more(&mut rd, &mut line) => {
                let n = n?;
                if line.len() > MAX_MESSAGE {
                    let e = RpcError::new(INVALID_REQUEST, "message too large");
                    wr.write_all(error_line(None, &e).as_bytes()).await?;
                    return Ok(());
                }
                if n == 0 {
                    return Ok(());
                }
                if line.ends_with(b"\n") {
                    let reply = handle(&control, &line, &mut events, &mut window).await;
                    line.clear();
                    wr.write_all(reply.as_bytes()).await?;
                    idle.as_mut().reset(Instant::now() + idle_limit);
                }
            }
            Ok(()) = changed(&mut events) => {
                let s = events.as_mut().map(|r| r.borrow_and_update().clone());
                if let Some(s) = s {
                    wr.write_all(status_event_line(&s).as_bytes()).await?;
                }
            }
            () = &mut idle, if events.is_none() => return Ok(()),
        }
    }
}

/// Appends to `line` up to a newline, never past `MAX_MESSAGE + 1` bytes in all. Cancel-safe:
/// `read_until` keeps what it read when cancelled, and the limit counts it.
async fn read_more<R: AsyncRead + Unpin>(
    rd: &mut BufReader<R>,
    line: &mut Vec<u8>,
) -> io::Result<usize> {
    let room = (MAX_MESSAGE + 1).saturating_sub(line.len()) as u64;
    rd.take(room).read_until(b'\n', line).await
}

async fn changed(rx: &mut Option<watch::Receiver<Status>>) -> Result<(), watch::error::RecvError> {
    match rx {
        Some(r) => r.changed().await,
        None => std::future::pending().await,
    }
}

/// The pairing window this connection opened last, closed when the connection ends however it
/// ends (EOF, error, idle, task dropped), so a tray that crashes with its QR up does not leave
/// the window open. Only that window: a later one opened by another tray or `--pair` stays.
struct OwnedWindow {
    control: Control,
    lease: Option<PairingLease>,
}

impl OwnedWindow {
    fn new(control: Control) -> Self {
        Self {
            control,
            lease: None,
        }
    }
}

impl Drop for OwnedWindow {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.control.release_pairing(lease);
        }
    }
}

async fn handle(
    control: &Control,
    line: &[u8],
    events: &mut Option<watch::Receiver<Status>>,
    window: &mut OwnedWindow,
) -> String {
    let (id, req) = match parse_request(line) {
        Ok(r) => r,
        Err((id, e)) => return error_line(id, &e),
    };
    let failed = |e: vetro_transport::Error| {
        error_line(Some(id), &RpcError::new(ENGINE_ERROR, e.to_string()))
    };
    match req {
        Request::Status => result_line(id, &control.status()),
        Request::Subscribe => {
            let mut rx = control.subscribe();
            let now = rx.borrow_and_update().clone();
            *events = Some(rx);
            result_line(id, &now)
        }
        Request::PairingStart => match control.start_pairing() {
            Ok((p, lease)) => {
                window.lease = Some(lease);
                result_line(id, &p)
            }
            Err(e) => failed(e),
        },
        // Only the window this connection opened: another tray's or `--pair`'s stays.
        Request::PairingStop => {
            if let Some(lease) = window.lease.take() {
                control.release_pairing(lease);
            }
            result_line(id, &Empty {})
        }
        Request::DevicesList => result_line(
            id,
            &Devices {
                devices: control.status().devices,
            },
        ),
        Request::DevicesUnpair { fingerprint } => {
            match control.unpair(&Fingerprint(fingerprint)).await {
                Ok(removed) => result_line(id, &Unpaired { removed }),
                Err(e) => failed(e),
            }
        }
        Request::SettingsGet => result_line(id, &control.settings()),
        Request::SettingsSet { bitrate_kbps } => match control.set_bitrate(bitrate_kbps).await {
            Ok(()) => result_line(id, &control.settings()),
            Err(e) => {
                let why = format!("the bitrate was not saved, the old one stays: {e}");
                error_line(Some(id), &RpcError::new(ENGINE_ERROR, why))
            }
        },
    }
}

/// Accepts tray connections on the pipe for as long as the engine runs.
#[cfg(windows)]
pub async fn serve_pipe(mut listener: vetro_ipc::pipe::Listener, control: Control) {
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CLIENTS));
    loop {
        match listener.accept().await {
            Ok(conn) => {
                // Over the limit the connection is dropped (the tray sees it close).
                if let Ok(slot) = slots.clone().try_acquire_owned() {
                    let c = control.clone();
                    tokio::spawn(async move {
                        let _ = serve(conn, c).await;
                        drop(slot);
                    });
                }
            }
            Err(e) => {
                crate::log(format_args!("tray pipe: {e}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Engine};
    use vetro_transport::Identity;

    #[tokio::test]
    async fn an_idle_client_is_dropped_and_a_subscriber_is_kept() {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let limit = Duration::from_millis(100);
        let wait = Duration::from_secs(5);

        // Connects, never sends: closed after the limit.
        let (mut idle, server) = tokio::io::duplex(4096);
        tokio::spawn(serve_for(server, engine.control(), limit));
        let mut buf = Vec::new();
        let n = tokio::time::timeout(wait, idle.read_to_end(&mut buf)).await;
        assert_eq!(n.unwrap().unwrap(), 0, "closed without a word");

        // Subscribes, then stays quiet well past the limit: still served.
        let (sub, server) = tokio::io::duplex(4096);
        tokio::spawn(serve_for(server, engine.control(), limit));
        let mut rd = BufReader::new(sub);
        let sub_line = Request::Subscribe.to_line(1);
        rd.get_mut().write_all(sub_line.as_bytes()).await.unwrap();
        let mut line = String::new();
        rd.read_line(&mut line).await.unwrap();
        assert!(line.contains("\"result\""), "{line}");
        tokio::time::sleep(limit * 3).await;
        let status = Request::Status.to_line(2);
        rd.get_mut().write_all(status.as_bytes()).await.unwrap();
        line.clear();
        let r = tokio::time::timeout(wait, rd.read_line(&mut line)).await;
        r.unwrap().unwrap();
        assert!(line.contains("\"id\":2"), "{line}");
    }

    type Tray = tokio::io::DuplexStream;
    type Serving = tokio::task::JoinHandle<io::Result<()>>;

    /// One request, one reply line.
    async fn call(tray: &mut Tray, req: Request) -> String {
        tray.write_all(req.to_line(1).as_bytes()).await.unwrap();
        let mut reply = String::new();
        BufReader::new(tray).read_line(&mut reply).await.unwrap();
        reply
    }

    fn tray(control: &Control) -> (Tray, Serving) {
        let (client, server) = tokio::io::duplex(4096);
        (
            client,
            tokio::spawn(serve_for(server, control.clone(), IDLE_LIMIT)),
        )
    }

    /// A new connection that has opened a window.
    async fn tray_with_window(control: &Control) -> (Tray, Serving) {
        let (mut client, task) = tray(control);
        let reply = call(&mut client, Request::PairingStart).await;
        assert!(reply.contains("\"uri\""), "{reply}");
        (client, task)
    }

    /// The status and the transport agree: a live token iff the window shows as open.
    fn window_is(control: &Control, open: bool, why: &str) {
        assert_eq!(control.status().pairing, open, "status: {why}");
        assert_eq!(control.0.host.pairing_open(), open, "token: {why}");
    }

    #[tokio::test]
    async fn a_connection_that_ends_closes_only_the_window_it_opened() {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let control = engine.control();

        // Its own window closes when the tray drops.
        let (tray, task) = tray_with_window(&control).await;
        window_is(&control, true, "opened");
        drop(tray);
        task.await.unwrap().unwrap();
        window_is(&control, false, "the crashed tray's window closes");

        // A window opened since by another tray survives; that tray's own end closes it.
        let (first, first_task) = tray_with_window(&control).await;
        let (second, second_task) = tray_with_window(&control).await;
        drop(first);
        first_task.await.unwrap().unwrap();
        window_is(&control, true, "the second tray's window survives");
        drop(second);
        second_task.await.unwrap().unwrap();
        window_is(&control, false, "the second tray's end closes it");

        // A `--pair` window (no connection) survives the end of a tray opened before it.
        let (tray, task) = tray_with_window(&control).await;
        engine.start_pairing().unwrap();
        drop(tray);
        task.await.unwrap().unwrap();
        window_is(&control, true, "the --pair window survives");

        // A window the tray already stopped is not stopped again over a newer one.
        let (mut tray, task) = tray_with_window(&control).await;
        call(&mut tray, Request::PairingStop).await;
        window_is(&control, false, "stopped by its tray");
        engine.start_pairing().unwrap();
        drop(tray);
        task.await.unwrap().unwrap();
        window_is(&control, true, "the newer window survives");
    }

    #[tokio::test]
    async fn pairing_stop_closes_only_the_window_of_its_own_connection() {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let control = engine.control();

        // A tray that opened no window cannot stop another's.
        let (mut first, _first_task) = tray_with_window(&control).await;
        let (mut nothing, _nothing_task) = tray(&control);
        call(&mut nothing, Request::PairingStop).await;
        window_is(&control, true, "a stop from a tray without a window");

        // Nor can a tray whose window another tray replaced.
        let (mut second, _second_task) = tray_with_window(&control).await;
        call(&mut first, Request::PairingStop).await;
        window_is(
            &control,
            true,
            "a stop from a tray whose window was replaced",
        );

        // A tray stops its own.
        call(&mut second, Request::PairingStop).await;
        window_is(&control, false, "a stop from the tray that opened it");
    }

    fn token_of(reply: &str) -> vetro_protocol::messages::PairToken {
        let t = reply.split("t=").nth(1).unwrap();
        let hex = &t[..32];
        let mut b = [0u8; 16];
        for i in 0..16 {
            b[i] = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap();
        }
        vetro_protocol::messages::PairToken(b)
    }

    async fn until(mut f: impl FnMut() -> bool) {
        let t0 = std::time::Instant::now();
        while !f() {
            assert!(t0.elapsed() < Duration::from_secs(10), "timed out");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The PC still lists the tablet, the tablet forgot the PC and scans a new code: the code on
    /// screen goes away as for a new tablet (#199).
    #[tokio::test(flavor = "multi_thread")]
    async fn a_code_scanned_by_a_paired_tablet_goes_away() {
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let control = engine.control();
        let (addr, fp) = (engine.local_addr().unwrap(), engine.fingerprint());
        let (_stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(engine.run(async {
            let _ = stopped.await;
        }));
        let tablet = vetro_transport::Client::bind(
            "127.0.0.1:0".parse().unwrap(),
            &Identity::generate().unwrap(),
        )
        .unwrap();
        let (mut tray, _task) = tray(&control);
        for scan in ["new tablet", "paired tablet"] {
            let token = token_of(&call(&mut tray, Request::PairingStart).await);
            window_is(&control, true, scan);
            let _session = tablet.connect(addr, fp, Some(token)).await.unwrap();
            until(|| !control.status().pairing).await;
            window_is(&control, false, scan);
            assert_eq!(control.status().devices.len(), 1, "{scan}");
        }
    }

    /// A window opened while the setup task of a redeemed token is still saving `paired.json`
    /// must not be marked closed by that task: its owner could then no longer close it and its
    /// token would stay live behind a UI that shows no window.
    // The held `save` lock is the point: it stands for a slow disk while the test goes on.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_window_opened_while_a_used_token_is_saved_stays_closable() {
        let dir = std::env::temp_dir().join(format!("vetro-save-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config {
            bind: "127.0.0.1:0".parse().unwrap(),
            paired_file: Some(dir.join("paired.json")),
            ..Config::default()
        };
        let engine = Engine::bind(&cfg, &Identity::generate().unwrap()).unwrap();
        let control = engine.control();
        let (addr, fp) = (engine.local_addr().unwrap(), engine.fingerprint());
        let (_stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(engine.run(async {
            let _ = stopped.await;
        }));

        // Tray A shows a QR; tablet 1 scans it.
        let (mut a, _ta) = tray(&control);
        let reply_a = call(&mut a, Request::PairingStart).await;
        let token_a = token_of(&reply_a);
        // A slow paired.json write (disk, antivirus): hold the writers' lock.
        let save = control.0.save.lock().unwrap();
        let tablet1 = vetro_transport::Client::bind(
            "127.0.0.1:0".parse().unwrap(),
            &Identity::generate().unwrap(),
        )
        .unwrap();
        let _tablet1_session =
            tokio::spawn(async move { tablet1.connect(addr, fp, Some(token_a)).await });
        until(|| !control.0.host.pairing_open()).await; // token A redeemed, setup now in persist()
        assert!(control.status().pairing, "status not yet updated");

        // Tray B (or tray A after Hide + Show) opens a new window now.
        let (mut b, tb) = tray(&control);
        let reply_b = call(&mut b, Request::PairingStart).await;
        let token_b = token_of(&reply_b);
        window_is(&control, true, "B's window open");

        // The disk write finishes; the setup task runs `token_used()`, then hands the session
        // over, and the status shows it: only then has the setup task surely run to its end.
        drop(save);
        until(|| control.status().session.is_some()).await;
        // The used token's setup must not have closed B's window.
        window_is(&control, true, "B's window survives the setup of A's token");
        // Tray B hides its QR, sends pairing.stop, then even quits.
        call(&mut b, Request::PairingStop).await;
        drop(b);
        tb.await.unwrap().unwrap();
        drop(a);

        // B's stopped token no longer pairs a device.
        let tablet2 = vetro_transport::Client::bind(
            "127.0.0.1:0".parse().unwrap(),
            &Identity::generate().unwrap(),
        )
        .unwrap();
        assert!(tablet2.connect(addr, fp, Some(token_b)).await.is_err());
        window_is(&control, false, "B's window is closed after its stop");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
