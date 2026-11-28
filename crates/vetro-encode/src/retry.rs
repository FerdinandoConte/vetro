//! Backoff for retrying a failed replacement encoder (`ffmpeg::FfmpegEncoder`): 0.5 s, then
//! doubling up to 30 s, reset by a success.

use std::time::{Duration, Instant};

pub const FIRST: Duration = Duration::from_millis(500);
pub const MAX: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
pub struct Retry {
    at: Option<Instant>,
    backoff: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            at: None,
            backoff: FIRST,
        }
    }
}

impl Retry {
    /// Whether a new attempt may start at `now`.
    pub fn due(&self, now: Instant) -> bool {
        self.at.is_none_or(|t| now >= t)
    }

    /// An attempt failed at `now`: the next one waits the current backoff, which doubles.
    /// Returns `true` for the first failure of a streak (the one worth logging).
    pub fn failed(&mut self, now: Instant) -> bool {
        let first = self.backoff == FIRST;
        self.at = Some(now + self.backoff);
        self.backoff = (self.backoff * 2).min(MAX);
        first
    }

    /// A new target arrived: try at once, but keep the backoff for the next failure.
    pub fn news(&mut self) {
        self.at = None;
    }

    pub fn succeeded(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_from_half_a_second_to_thirty() {
        let t0 = Instant::now();
        let mut r = Retry::default();
        assert!(r.due(t0));
        let mut now = t0;
        let mut waits = Vec::new();
        for i in 0..9 {
            assert_eq!(r.failed(now), i == 0, "only the first failure is logged");
            let next = (0..=60_000u64)
                .map(|ms| now + Duration::from_millis(ms))
                .find(|&t| r.due(t))
                .unwrap();
            waits.push((next - now).as_millis());
            assert!(!r.due(next - Duration::from_millis(1)));
            now = next;
        }
        assert_eq!(
            waits,
            [500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]
        );
        // News retries now without resetting the streak; success resets it.
        r.failed(now);
        r.news();
        assert!(r.due(now));
        assert!(!r.failed(now));
        r.succeeded();
        assert!(r.due(now) && r.failed(now));
    }
}
