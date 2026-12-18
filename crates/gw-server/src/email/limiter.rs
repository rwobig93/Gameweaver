//! A sliding-window limiter keyed by account, for the actions that make the server open
//! outbound connections on request.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Keys kept before idle entries are dropped.
const MAX_KEYS: usize = 10_000;

/// At most `max` hits per key within `window`.
#[derive(Debug)]
pub struct RateWindow {
    max: usize,
    window: Duration,
    hits: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateWindow {
    /// A limiter of `max` hits per `window`.
    pub fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Count a hit for `key`, or return how long until one is free.
    pub fn hit(&self, key: &str) -> Result<(), Duration> {
        self.hit_at(key, Instant::now())
    }

    fn hit_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let mut hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        if hits.len() > MAX_KEYS {
            hits.retain(|_, queue| {
                queue
                    .back()
                    .is_some_and(|last| now.saturating_duration_since(*last) < self.window)
            });
        }
        let queue = hits.entry(key.to_owned()).or_default();
        while queue
            .front()
            .is_some_and(|first| now.saturating_duration_since(*first) >= self.window)
        {
            queue.pop_front();
        }
        if queue.len() >= self.max {
            let oldest = queue.front().copied().unwrap_or(now);
            return Err(self
                .window
                .saturating_sub(now.saturating_duration_since(oldest)));
        }
        queue.push_back(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_slides() {
        let limit = RateWindow::new(2, Duration::from_secs(10));
        let start = Instant::now();
        assert!(limit.hit_at("a", start).is_ok());
        assert!(limit.hit_at("a", start + Duration::from_secs(1)).is_ok());
        let wait = limit
            .hit_at("a", start + Duration::from_secs(2))
            .unwrap_err();
        assert_eq!(wait, Duration::from_secs(8));
        assert!(limit.hit_at("b", start).is_ok(), "keys are independent");
        assert!(limit.hit_at("a", start + Duration::from_secs(10)).is_ok());
        assert!(limit.hit_at("a", start + Duration::from_secs(10)).is_err());
    }
}
