//! The hand-off of decoded buffers from the codec's callback thread to the thread that releases
//! them for display (#91). Platform-neutral, so x86 tests cover it.
//!
//! In the NDK the callback thread is also the thread that serves every synchronous codec call,
//! so a callback that makes one waits for itself, forever. Callbacks therefore only [`push`]
//! here, which never waits, and [`run`] makes the calls on a thread of its own.
//!
//! [`push`]: ReleaseQueue::push

use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

/// One output buffer the codec handed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Output {
    pub index: usize,
    /// Show it, or only give it back.
    pub render: bool,
}

/// The callback side. Allocates only in [`ReleaseQueue::new`].
pub(crate) struct ReleaseQueue(SyncSender<Option<Output>>);

impl ReleaseQueue {
    pub fn new(slots: usize) -> (Self, Receiver<Option<Output>>) {
        let (tx, rx) = sync_channel(slots);
        (Self(tx), rx)
    }

    /// Queues `out` without ever waiting. `false`: the queue is full and the buffer was not
    /// taken; the codec would starve without it, so the caller must fail the stream.
    #[must_use]
    pub fn push(&self, out: Output) -> bool {
        // Disconnected means the codec is being torn down: it takes its buffers back itself.
        !matches!(self.0.try_send(Some(out)), Err(TrySendError::Full(_)))
    }

    /// Makes [`run`] return once it has released everything queued before. May wait for a free
    /// slot: never call it from a codec callback.
    pub fn close(&self) {
        let _ = self.0.send(None);
    }
}

/// Releases each buffer as soon as it is queued, in order, until [`ReleaseQueue::close`].
pub(crate) fn run(queue: Receiver<Option<Output>>, mut release: impl FnMut(Output)) {
    while let Ok(Some(out)) = queue.recv() {
        release(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Sender, channel};
    use std::thread;
    use std::time::Duration;

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn out(index: usize) -> Output {
        Output {
            index,
            render: true,
        }
    }

    /// What the NDK's one looper thread serves: output callbacks and synchronous calls.
    enum Msg {
        OutputAvailable(usize),
        Release(Output, Sender<()>),
        Stop(Sender<()>),
    }

    /// A synchronous codec call: posts to the looper and waits for its reply.
    fn call(looper: &Sender<Msg>, msg: impl FnOnce(Sender<()>) -> Msg) {
        let (reply, done) = channel();
        looper.send(msg(reply)).unwrap();
        done.recv_timeout(TIMEOUT)
            .expect("a synchronous call waits for its own thread");
    }

    /// Runs `callback` on the looper thread, like `AMediaCodec`; returns the buffers released
    /// before the codec stopped.
    fn looper(
        rx: Receiver<Msg>,
        callback: impl Fn(usize) + Send + 'static,
    ) -> thread::JoinHandle<Vec<Output>> {
        thread::spawn(move || {
            let mut released = Vec::new();
            for msg in rx {
                match msg {
                    Msg::OutputAvailable(index) => callback(index),
                    Msg::Release(o, reply) => {
                        released.push(o);
                        let _ = reply.send(());
                    }
                    Msg::Stop(reply) => {
                        let _ = reply.send(());
                        break;
                    }
                }
            }
            released
        })
    }

    #[test]
    fn outputs_announced_on_the_looper_are_released_in_order_also_when_stopping_at_once() {
        const FRAMES: usize = 1_000;
        let (post, rx) = channel();
        let (queue, outputs) = ReleaseQueue::new(FRAMES + 1); // one more for the close
        let queue = std::sync::Arc::new(queue);
        let q = queue.clone();
        let codec = looper(rx, move |i| assert!(q.push(out(i))));
        let p = post.clone();
        let releaser = thread::spawn(move || run(outputs, |o| call(&p, |r| Msg::Release(o, r))));

        for i in 0..FRAMES {
            post.send(Msg::OutputAvailable(i)).unwrap();
        }
        // The teardown order of the Android codec, with outputs still pending.
        queue.close();
        releaser.join().unwrap();
        call(&post, Msg::Stop);

        let released = codec.join().unwrap();
        // How many were announced before the close is a race; none of those is lost or moved.
        assert_eq!(released, (0..released.len()).map(out).collect::<Vec<_>>());
        assert!(queue.push(out(0)), "a late callback is not an error");
    }

    #[test]
    fn a_full_queue_refuses_at_once_and_keeps_what_it_has() {
        let (queue, outputs) = ReleaseQueue::new(3);
        assert!((0..2).all(|i| queue.push(out(i))));
        let config = Output {
            index: 2,
            render: false,
        };
        assert!(queue.push(config));
        assert!(!queue.push(out(3)), "refused, not dropped in silence");

        let mut released = Vec::new();
        thread::scope(|s| {
            s.spawn(|| queue.close()); // waits for a slot
            run(outputs, |o| released.push(o));
        });
        assert_eq!(released, [out(0), out(1), config]);
    }
}
