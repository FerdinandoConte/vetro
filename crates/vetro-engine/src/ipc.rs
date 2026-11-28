//! Serves the tray contract of `vetro-ipc` (ARCHITECTURE section 5.6) on one connection.
//!
//! Each connection runs on its own task and only calls [`Control`], which never waits on the
//! session loop, so a tray that stalls, misbehaves or disconnects cannot touch streaming. A
//! subscriber that reads slowly only delays its own notifications, and those coalesce (the
//! latest status wins). Nothing a tray sends or receives is logged: `pairing.start` replies
//! carry the one-time token.

use crate::Control;
use std::io;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use vetro_ipc::{
    Devices, ENGINE_ERROR, Empty, INVALID_REQUEST, MAX_MESSAGE, Request, RpcError, Status,
    Unpaired, error_line, parse_request, result_line, status_event_line,
};
use vetro_transport::Fingerprint;

/// Tray connections served at once; more are dropped on connect.
pub const MAX_CLIENTS: usize = 4;

/// Answers requests until the peer closes, sends an over-long line (answered with
/// [`INVALID_REQUEST`], then closed) or an I/O error.
pub async fn serve<S: AsyncRead + AsyncWrite>(stream: S, control: Control) -> io::Result<()> {
    let (rd, mut wr) = tokio::io::split(stream);
    let mut rd = BufReader::new(rd);
    let mut line = Vec::new();
    let mut events: Option<watch::Receiver<Status>> = None;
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
                    let reply = handle(&control, &line, &mut events);
                    line.clear();
                    wr.write_all(reply.as_bytes()).await?;
                }
            }
            Ok(()) = changed(&mut events) => {
                let s = events.as_mut().map(|r| r.borrow_and_update().clone());
                if let Some(s) = s {
                    wr.write_all(status_event_line(&s).as_bytes()).await?;
                }
            }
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

fn handle(control: &Control, line: &[u8], events: &mut Option<watch::Receiver<Status>>) -> String {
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
            Ok(p) => result_line(id, &p),
            Err(e) => failed(e),
        },
        Request::PairingStop => {
            control.stop_pairing();
            result_line(id, &Empty {})
        }
        Request::DevicesList => result_line(
            id,
            &Devices {
                devices: control.status().devices,
            },
        ),
        Request::DevicesUnpair { fingerprint } => match control.unpair(&Fingerprint(fingerprint)) {
            Ok(removed) => result_line(id, &Unpaired { removed }),
            Err(e) => failed(e),
        },
        Request::SettingsGet => result_line(id, &control.settings()),
        Request::SettingsSet { bitrate_kbps } => {
            control.set_bitrate(bitrate_kbps);
            result_line(id, &control.settings())
        }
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
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}
