//! The host's stage times of each frame, sent to the client for its latency HUD (#168).
//!
//! The session loop only queues a record; a task of its own writes the client's telemetry
//! stream. A client that stops reading that stream stops the task, never the loop.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::time::Duration;
use tokio::time::MissedTickBehavior;
use vetro_protocol::messages::{HostFrameTimes, TelemetryMessage};
use vetro_transport::MsgSender;

/// Records waiting for the task: over 100 ms of frames at 500 fps.
pub const QUEUE: usize = 64;
/// How often the task empties the queue. It polls instead of parking in `recv` (as
/// `telemetry::write_all` does), so queueing takes no lock and wakes nobody; the records of
/// several frames also share a packet.
pub const POLL: Duration = Duration::from_millis(50);

pub struct HostTimes {
    tx: SyncSender<HostFrameTimes>,
    /// Not the JSONL's drop counter (ADR-0018): that file misses nothing when the HUD does.
    dropped: AtomicU64,
}

impl HostTimes {
    /// Starts the task, which ends with the connection or once this is dropped.
    pub fn start(stream: MsgSender<TelemetryMessage>) -> Self {
        let (tx, rx) = sync_channel(QUEUE);
        tokio::spawn(write(rx, stream));
        Self {
            tx,
            dropped: AtomicU64::new(0),
        }
    }

    /// Never waits, never allocates, takes no lock.
    pub fn record(&self, t: HostFrameTimes) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(t) {
            self.dropped.fetch_add(1, Relaxed);
        }
    }

    /// Records that did not fit the queue.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Relaxed)
    }
}

async fn write(rx: Receiver<HostFrameTimes>, mut stream: MsgSender<TelemetryMessage>) {
    let mut tick = tokio::time::interval(POLL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        loop {
            let next = rx.try_recv();
            match next {
                Ok(t) => {
                    if stream.send(&TelemetryMessage::HostFrame(t)).await.is_err() {
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
    }
}
