//! What capture sees besides pictures: the pointer and whether the desktop can be captured
//! (ARCHITECTURE sections 5.2 and 7.1). The source thread sets the newest values; the session
//! loop takes them and sends cursor datagrams, `CursorShape` and `CaptureState`.
//!
//! Latest wins: positions that come faster than the session sends them are merged, never
//! queued. The lock is held only to copy a few fields (a shape change, which is rare, also
//! copies the shape).

use std::sync::{Mutex, PoisonError};
use tokio::sync::Notify;
use vetro_protocol::messages::{CaptureState, CursorShape};

/// Changes since the session last took them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Hotspot position on the virtual monitor, and visibility.
    pub position: Option<(i32, i32, bool)>,
    pub shape: Option<CursorShape>,
    pub state: Option<CaptureState>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.position.is_none() && self.shape.is_none() && self.state.is_none()
    }
}

#[derive(Default)]
pub struct Overlay {
    pending: Mutex<Changes>,
    changed: Notify,
}

impl Overlay {
    /// Source thread: records what changed (`None`: unchanged) and wakes the session.
    pub fn set(
        &self,
        position: Option<(i32, i32, bool)>,
        shape: Option<&CursorShape>,
        state: Option<CaptureState>,
    ) {
        if position.is_none() && shape.is_none() && state.is_none() {
            return;
        }
        {
            let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
            p.position = position.or(p.position);
            p.state = state.or(p.state);
            if let Some(s) = shape {
                match &mut p.shape {
                    Some(old) => old.clone_from(s),
                    None => p.shape = Some(s.clone()),
                }
            }
        }
        self.changed.notify_one();
    }

    /// Session loop: waits for changes and takes them. Cancel safe: nothing is taken until it
    /// returns, and a change made meanwhile leaves a permit.
    pub async fn changes(&self) -> Changes {
        loop {
            {
                let mut p = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                if !p.is_empty() {
                    return std::mem::take(&mut *p);
                }
            }
            self.changed.notified().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn shape(w: u16) -> CursorShape {
        CursorShape {
            width: w,
            height: 1,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: vec![0; usize::from(w) * 4],
        }
    }

    #[tokio::test]
    async fn the_latest_values_win_and_are_taken_once() {
        let o = Overlay::default();
        o.set(Some((1, 2, true)), Some(&shape(1)), None);
        o.set(
            Some((3, 4, false)),
            Some(&shape(2)),
            Some(CaptureState::SecureDesktop),
        );
        o.set(None, None, None);
        let c = o.changes().await;
        assert_eq!(c.position, Some((3, 4, false)));
        assert_eq!(c.shape, Some(shape(2)));
        assert_eq!(c.state, Some(CaptureState::SecureDesktop));
        // Nothing new: the session keeps waiting.
        let waited = tokio::time::timeout(Duration::from_millis(50), o.changes()).await;
        assert!(waited.is_err());
        // A position alone keeps the state it does not mention unset.
        o.set(Some((5, 6, true)), None, None);
        let c = o.changes().await;
        assert_eq!(
            (c.position, c.shape, c.state),
            (Some((5, 6, true)), None, None)
        );
    }

    #[tokio::test]
    async fn a_change_from_another_thread_wakes_the_session() {
        let o = std::sync::Arc::new(Overlay::default());
        let o2 = o.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            o2.set(None, None, Some(CaptureState::Live));
        });
        let c = tokio::time::timeout(Duration::from_secs(5), o.changes())
            .await
            .unwrap();
        assert_eq!(c.state, Some(CaptureState::Live));
        t.join().unwrap();
    }
}
