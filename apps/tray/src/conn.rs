//! The pipe task: connects, subscribes, feeds the engine's lines into [`Core`], writes the
//! requests it answers with, and reconnects when the engine goes away. It is generic over the
//! byte stream, so the tests run it against an in-memory fake engine; `app` passes
//! `vetro_ipc::pipe::connect`, which is where the owner/label/session checks live.
//!
//! Replies come in request order (README), so a queue of what was asked says what each reply
//! answers. Status notifications can arrive between them.

use crate::core::{Core, UserAction, View};
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};
use vetro_ipc::{MAX_MESSAGE, Request, ServerMessage, parse_server_message};

/// What the window and the tray menu ask of the pipe task.
pub enum Cmd {
    User(UserAction),
    /// Hide the QR (so its token dies), then answer.
    Quit(oneshot::Sender<()>),
}

/// The engine is not running (or just stopped): try again soon.
pub const RETRY: Duration = Duration::from_secs(2);
/// Refused, or a version we cannot talk to: nothing changes by itself, so look rarely.
pub const RETRY_SLOW: Duration = Duration::from_secs(10);

/// How long to wait before reconnecting. `None` is a connection that ended (EOF).
pub fn retry_delay(failed: Option<io::ErrorKind>) -> Duration {
    match failed {
        None | Some(io::ErrorKind::NotFound) => RETRY,
        Some(_) => RETRY_SLOW,
    }
}

/// What to tell the owner about a failed connect; `None` is the plain "engine stopped".
pub fn describe(e: &io::Error) -> Option<String> {
    match e.kind() {
        io::ErrorKind::NotFound => None,
        io::ErrorKind::PermissionDenied => {
            Some("Vetro refused the engine pipe: it belongs to another user or session.".into())
        }
        _ => Some(format!("Cannot reach the engine: {e}")),
    }
}

enum End {
    Quit,
    Closed,
    UpdateNeeded,
}

/// Calls `publish` with the view, but only when it changed.
struct Publisher<F> {
    publish: F,
    last: Option<View>,
}

impl<F: Fn(&View)> Publisher<F> {
    fn show(&mut self, core: &Core) {
        let v = core.view();
        if self.last.as_ref() != Some(&v) {
            (self.publish)(&v);
            self.last = Some(v);
        }
    }
}

/// Runs until the window side drops `cmds` or answers a [`Cmd::Quit`].
pub async fn run<IO, C, Fut>(
    mut connect: C,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    publish: impl Fn(&View),
) where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C: FnMut() -> Fut,
    Fut: Future<Output = io::Result<IO>>,
{
    let mut core = Core::new();
    let mut view = Publisher {
        publish,
        last: None,
    };
    view.show(&core);
    loop {
        let delay = match connect().await {
            Ok(io) => match session(io, &mut core, &mut cmds, &mut view).await {
                End::Quit => return,
                End::UpdateNeeded => RETRY_SLOW,
                End::Closed => {
                    core.on_disconnect(None);
                    RETRY
                }
            },
            Err(e) => {
                core.on_disconnect(describe(&e));
                retry_delay(Some(e.kind()))
            }
        };
        view.show(&core);
        // Wait, but keep answering the window.
        let until = Instant::now() + delay;
        loop {
            tokio::select! {
                () = sleep_until(until) => break,
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::User(a)) => {
                        core.user(a);
                        view.show(&core);
                    }
                    Some(Cmd::Quit(ack)) => {
                        let _ = ack.send(());
                        return;
                    }
                    None => return,
                },
            }
        }
    }
}

async fn session<IO, F: Fn(&View)>(
    io: IO,
    core: &mut Core,
    cmds: &mut mpsc::UnboundedReceiver<Cmd>,
    view: &mut Publisher<F>,
) -> End
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (rd, mut wr) = tokio::io::split(io);
    let (tx, mut lines) = mpsc::channel(8);
    // The reader is its own task so waiting for a line never loses half of one.
    let reader = tokio::spawn(read_lines(rd, tx));
    let _stop = AbortOnDrop(reader);
    let mut sent = Sent::default();

    let first = core.on_connect();
    if sent.send(&mut wr, first).await.is_err() {
        return End::Closed;
    }
    view.show(core);
    loop {
        let deadline = core.deadline();
        let next: Vec<Request> = tokio::select! {
            line = lines.recv() => match line {
                Some(l) => match on_line(core, &mut sent, &l) {
                    Some(r) => r,
                    None => return End::Closed,
                },
                None => return End::Closed,
            },
            cmd = cmds.recv() => match cmd {
                Some(Cmd::User(a)) => core.user(a),
                Some(Cmd::Quit(ack)) => {
                    let stop = core.user(UserAction::PairStop);
                    let _ = sent.send(&mut wr, stop).await;
                    let _ = ack.send(());
                    return End::Quit;
                }
                None => return End::Quit,
            },
            () = async {
                match deadline {
                    Some(d) => sleep_until(d).await,
                    None => std::future::pending().await,
                }
            } => core.tick(Instant::now()),
        };
        if sent.send(&mut wr, next).await.is_err() {
            return End::Closed;
        }
        view.show(core);
        if core.update_needed() {
            return End::UpdateNeeded;
        }
    }
}

/// `None`: the engine broke the protocol; drop the connection.
fn on_line(core: &mut Core, sent: &mut Sent, line: &[u8]) -> Option<Vec<Request>> {
    match parse_server_message(line).ok()? {
        ServerMessage::Status(s) => Some(core.on_status(s)),
        ServerMessage::Result { id, result } => {
            let req = sent.answered(id)?;
            Some(core.on_reply(&req, Ok(result), Instant::now()))
        }
        ServerMessage::Error {
            id: Some(id),
            error,
        } => {
            let req = sent.answered(id)?;
            if !matches!(error.code, vetro_ipc::ENGINE_ERROR) {
                // The code only, never the request (README).
                eprintln!("vetro-tray: engine error code {}", error.code);
            }
            Some(core.on_reply(&req, Err(error), Instant::now()))
        }
        ServerMessage::Error { id: None, .. } => None,
    }
}

/// Request ids and what each one asked.
#[derive(Default)]
struct Sent {
    last_id: u64,
    pending: VecDeque<(u64, Request)>,
}

impl Sent {
    async fn send<W: AsyncWrite + Unpin>(
        &mut self,
        wr: &mut W,
        reqs: Vec<Request>,
    ) -> io::Result<()> {
        if reqs.is_empty() {
            return Ok(());
        }
        for r in reqs {
            self.last_id += 1;
            wr.write_all(r.to_line(self.last_id).as_bytes()).await?;
            self.pending.push_back((self.last_id, r));
        }
        wr.flush().await
    }

    /// The request a reply with this id answers; `None` if replies came out of order.
    fn answered(&mut self, id: u64) -> Option<Request> {
        match self.pending.front() {
            Some((first, _)) if *first == id => self.pending.pop_front().map(|(_, r)| r),
            _ => None,
        }
    }
}

/// Sends each complete line. Ends at EOF, on a read error or a line with no newline within
/// `MAX_MESSAGE + 1` bytes; the receiver then sees the channel close. A complete line of
/// exactly `MAX_MESSAGE + 1` bytes is forwarded and rejected by `parse_server_message`.
async fn read_lines<R: AsyncRead + Unpin>(rd: R, tx: mpsc::Sender<Vec<u8>>) {
    let mut rd = BufReader::new(rd);
    loop {
        let mut line = Vec::new();
        let n = (&mut rd)
            .take(MAX_MESSAGE as u64 + 1)
            .read_until(b'\n', &mut line)
            .await;
        if !matches!(n, Ok(n) if n > 0) || !line.ends_with(b"\n") {
            return;
        }
        if tx.send(line).await.is_err() {
            return;
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Mode;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};
    use vetro_ipc::{Device, IPC_VERSION, Status};

    const FP: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    fn status(pairing: bool, session: Option<&str>) -> Value {
        serde_json::to_value(Status {
            ipc_version: IPC_VERSION,
            engine_version: "0.0.0".into(),
            host_fingerprint: "9f".into(),
            listen: "0.0.0.0:47800".into(),
            pairing,
            session: session.map(str::to_owned),
            problem: None,
            devices: vec![Device {
                fingerprint: FP.into(),
            }],
        })
        .unwrap()
    }

    /// The engine's end of one connection.
    struct Engine {
        rd: BufReader<ReadHalf<DuplexStream>>,
        wr: WriteHalf<DuplexStream>,
    }

    impl Engine {
        /// The next request as (id, method, params); `None` once the tray closed the pipe.
        async fn next(&mut self) -> Option<(u64, String, Value)> {
            let mut line = String::new();
            if self.rd.read_line(&mut line).await.unwrap() == 0 {
                return None;
            }
            let v: Value = serde_json::from_str(&line).unwrap();
            Some((
                v["id"].as_u64().unwrap(),
                v["method"].as_str().unwrap().into(),
                v["params"].clone(),
            ))
        }

        async fn method(&mut self, want: &str) -> u64 {
            let (id, m, _) = self.next().await.expect("tray closed the pipe");
            assert_eq!(m, want);
            id
        }

        async fn send(&mut self, v: Value) {
            self.wr
                .write_all(format!("{v}\n").as_bytes())
                .await
                .unwrap();
        }

        async fn reply(&mut self, id: u64, result: Value) {
            self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}))
                .await;
        }

        async fn notify(&mut self, status: Value) {
            self.send(json!({"jsonrpc": "2.0", "method": "status", "params": status}))
                .await;
        }

        /// Accepts the tray's subscribe and settings.get.
        async fn handshake(&mut self, status: Value) {
            let id = self.method("subscribe").await;
            self.reply(id, status).await;
            let id = self.method("settings.get").await;
            self.reply(id, json!({"bind": "0.0.0.0:47800", "bitrate_kbps": 50_000}))
                .await;
        }
    }

    struct Rig {
        conns: mpsc::UnboundedSender<io::Result<DuplexStream>>,
        cmds: mpsc::UnboundedSender<Cmd>,
        views: mpsc::UnboundedReceiver<View>,
    }

    fn rig() -> Rig {
        let (conns, rx) = mpsc::unbounded_channel();
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let (cmds, cmd_rx) = mpsc::unbounded_channel();
        let (vtx, views) = mpsc::unbounded_channel();
        tokio::spawn(run(
            move || {
                let rx = rx.clone();
                async move {
                    rx.lock()
                        .await
                        .recv()
                        .await
                        .unwrap_or_else(|| Err(io::ErrorKind::NotFound.into()))
                }
            },
            cmd_rx,
            move |v: &View| {
                let _ = vtx.send(v.clone());
            },
        ));
        Rig { conns, cmds, views }
    }

    impl Rig {
        /// A new connection; the engine's end.
        fn connect(&self) -> Engine {
            let (tray, engine) = tokio::io::duplex(64 * 1024);
            self.conns.send(Ok(tray)).unwrap();
            let (rd, wr) = tokio::io::split(engine);
            Engine {
                rd: BufReader::new(rd),
                wr,
            }
        }

        /// The next view that satisfies `f` (virtual time: a missing one fails after 10 minutes).
        async fn view(&mut self, f: impl Fn(&View) -> bool) -> View {
            let wait = async {
                loop {
                    let v = self.views.recv().await.expect("tray task ended");
                    if f(&v) {
                        return v;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(600), wait)
                .await
                .expect("no such view")
        }

        fn user(&self, a: UserAction) {
            self.cmds.send(Cmd::User(a)).unwrap();
        }
    }

    #[test]
    fn retry_delays_and_messages() {
        assert_eq!(retry_delay(None), RETRY);
        assert_eq!(retry_delay(Some(io::ErrorKind::NotFound)), RETRY);
        assert_eq!(
            retry_delay(Some(io::ErrorKind::PermissionDenied)),
            RETRY_SLOW
        );
        assert_eq!(describe(&io::ErrorKind::NotFound.into()), None);
        assert!(
            describe(&io::ErrorKind::PermissionDenied.into())
                .unwrap()
                .contains("another user")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn subscribes_first_then_follows_status_notifications() {
        let mut rig = rig();
        rig.view(|v| v.mode == Mode::Stopped).await;
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        let v = rig.view(|v| v.bitrate_kbps.is_some()).await;
        assert_eq!(
            (v.mode, v.bind.as_deref()),
            (Mode::Idle, Some("0.0.0.0:47800"))
        );

        e.notify(status(false, Some(FP))).await;
        let v = rig.view(|v| v.mode == Mode::Streaming).await;
        assert!(v.devices[0].connected && v.headline.starts_with("Streaming to Tablet 00112233"));
    }

    #[tokio::test(start_paused = true)]
    async fn pairing_shows_the_qr_and_hides_it_when_the_token_is_used() {
        let mut rig = rig();
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.view(|v| v.can_pair).await;

        rig.user(UserAction::PairStart);
        let id = e.method("pairing.start").await;
        e.reply(id, json!({"uri": "vetro://pair?t=11", "expires_in_s": 300}))
            .await;
        rig.view(|v| v.qr_svg.is_some()).await;
        e.notify(status(true, None)).await;
        e.notify(status(false, Some(FP))).await;
        rig.view(|v| v.qr_svg.is_none() && v.mode == Mode::Streaming)
            .await;
        e.method("pairing.stop").await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_qr_expires_after_its_lifetime_and_the_pairing_is_stopped() {
        let mut rig = rig();
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.user(UserAction::PairStart);
        let id = e.method("pairing.start").await;
        e.reply(id, json!({"uri": "vetro://pair?t=11", "expires_in_s": 300}))
            .await;
        rig.view(|v| v.qr_svg.is_some()).await;
        let shown = Instant::now();
        e.method("pairing.stop").await;
        assert!(shown.elapsed() >= Duration::from_secs(300));
        rig.view(|v| v.qr_svg.is_none()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn closing_the_window_hides_the_qr_and_stops_the_pairing() {
        let mut rig = rig();
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.user(UserAction::PairStart);
        let id = e.method("pairing.start").await;
        e.reply(id, json!({"uri": "vetro://pair?t=11", "expires_in_s": 300}))
            .await;
        rig.view(|v| v.qr_svg.is_some()).await;
        rig.user(UserAction::PairStop);
        e.method("pairing.stop").await;
        rig.view(|v| v.qr_svg.is_none()).await;
    }

    #[tokio::test(start_paused = true)]
    async fn reconnects_every_two_seconds_after_the_engine_goes_away() {
        let mut rig = rig();
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.view(|v| v.mode == Mode::Idle && v.bitrate_kbps.is_some())
            .await;
        drop(e);
        rig.view(|v| v.mode == Mode::Stopped).await;
        let t = Instant::now();
        // No engine yet: the first retry finds nothing.
        rig.conns.send(Err(io::ErrorKind::NotFound.into())).unwrap();
        let mut e = rig.connect();
        e.handshake(status(false, Some(FP))).await;
        rig.view(|v| v.mode == Mode::Streaming).await;
        assert!(t.elapsed() >= RETRY * 2, "{:?}", t.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_pipe_is_explained_and_retried_slowly() {
        let mut rig = rig();
        rig.conns
            .send(Err(io::ErrorKind::PermissionDenied.into()))
            .unwrap();
        let v = rig
            .view(|v| {
                v.note
                    .as_deref()
                    .is_some_and(|n| n.contains("another user"))
            })
            .await;
        assert!(v.note.unwrap().contains("another user"));
        let t = Instant::now();
        let mut e = rig.connect();
        e.method("subscribe").await;
        assert!(t.elapsed() >= RETRY_SLOW);
    }

    #[tokio::test(start_paused = true)]
    async fn another_ipc_version_says_update_and_sends_nothing_else() {
        let mut rig = rig();
        let mut e = rig.connect();
        let id = e.method("subscribe").await;
        let mut s = status(false, None);
        s["ipc_version"] = json!(IPC_VERSION + 1);
        e.reply(id, s).await;
        rig.view(|v| v.mode == Mode::UpdateNeeded).await;
        assert!(
            e.next().await.is_none(),
            "the tray closes the pipe without another request"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn quitting_stops_a_visible_pairing_first() {
        let mut rig = rig();
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.user(UserAction::PairStart);
        let id = e.method("pairing.start").await;
        e.reply(id, json!({"uri": "vetro://pair?t=11", "expires_in_s": 300}))
            .await;
        rig.view(|v| v.qr_svg.is_some()).await;
        let (ack, acked) = oneshot::channel();
        rig.cmds.send(Cmd::Quit(ack)).unwrap();
        e.method("pairing.stop").await;
        acked.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_broken_engine_line_drops_the_connection_and_reconnects() {
        let mut rig = rig();
        let mut e = rig.connect();
        e.method("subscribe").await;
        e.wr.write_all(b"not json\n").await.unwrap();
        rig.view(|v| v.mode == Mode::Stopped).await;
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.view(|v| v.mode == Mode::Idle && v.bitrate_kbps.is_some())
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_line_over_the_size_limit_drops_the_connection() {
        let mut rig = rig();
        // No newline, ever: the reader must give up after MAX_MESSAGE + 1 bytes, not buffer on.
        let mut e = rig.connect();
        e.method("subscribe").await;
        e.wr.write_all(&vec![b'a'; MAX_MESSAGE * 2]).await.unwrap();
        rig.view(|v| v.mode == Mode::Stopped).await;
        // A complete, valid line that is one byte too long (newline included): `read_lines`
        // forwards it and `parse_server_message` rejects it. `vetro-ipc` tests that the same
        // line one byte shorter parses.
        let mut e = rig.connect();
        e.method("subscribe").await;
        let event = json!({"jsonrpc": "2.0", "method": "status", "params": status(false, None)});
        let mut line = event.to_string().into_bytes();
        line.resize(MAX_MESSAGE, b' ');
        line.push(b'\n');
        assert_eq!(line.len(), MAX_MESSAGE + 1);
        e.wr.write_all(&line).await.unwrap();
        rig.view(|v| v.mode == Mode::Stopped).await;
        // And the tray still works afterwards.
        let mut e = rig.connect();
        e.handshake(status(false, None)).await;
        rig.view(|v| v.mode == Mode::Idle && v.bitrate_kbps.is_some())
            .await;
    }
}
