//! Reconnect delays: exponential with full jitter.
//!
//! The ceiling doubles from `base` up to `cap` with every failed attempt and each delay is
//! drawn uniformly from zero to the ceiling, so a fleet that lost the server at the same
//! moment does not reconnect in lockstep. A session that stayed up for [`RESET_AFTER`] starts
//! again from `base`.

use std::time::Duration;

/// First ceiling.
pub const BASE: Duration = Duration::from_secs(1);
/// Largest ceiling.
pub const CAP: Duration = Duration::from_mins(1);
/// A session that lasted this long resets the backoff.
pub const RESET_AFTER: Duration = Duration::from_mins(5);

/// One drawn delay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delay {
    /// Failed attempts so far, including this one.
    pub attempt: u32,
    /// The ceiling the delay was drawn under.
    pub ceiling: Duration,
    /// How long to wait.
    pub delay: Duration,
}

/// Exponential backoff with full jitter.
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    attempt: u32,
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new(BASE, CAP)
    }
}

impl Backoff {
    /// Backoff from `base` doubling up to `cap`.
    pub fn new(base: Duration, cap: Duration) -> Self {
        let base = base.max(Duration::from_millis(1));
        Self {
            base,
            cap: cap.max(base),
            attempt: 0,
        }
    }

    /// Failed attempts since the last reset.
    pub fn attempts(&self) -> u32 {
        self.attempt
    }

    /// The ceiling of the next delay.
    pub fn ceiling(&self) -> Duration {
        let factor = 1u32.checked_shl(self.attempt.min(31)).unwrap_or(u32::MAX);
        self.base.saturating_mul(factor).min(self.cap)
    }

    /// Record a failed attempt and draw its delay.
    pub fn next_delay(&mut self) -> Delay {
        let ceiling = self.ceiling();
        self.attempt = self.attempt.saturating_add(1);
        Delay {
            attempt: self.attempt,
            ceiling,
            delay: jitter(ceiling, random_u64()),
        }
    }

    /// Start again from `base`.
    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

/// A uniform draw from zero to `ceiling` given 64 random bits.
fn jitter(ceiling: Duration, random: u64) -> Duration {
    let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(random % millis.saturating_add(1))
}

/// Random bits for the jitter; without the OS generator the delay is the ceiling.
fn random_u64() -> u64 {
    getrandom::u64().unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceilings_double_up_to_the_cap() {
        let mut backoff = Backoff::default();
        let ceilings: Vec<u64> = (0..9)
            .map(|_| backoff.next_delay().ceiling.as_secs())
            .collect();
        assert_eq!(ceilings, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(backoff.attempts(), 9);
        backoff.reset();
        assert_eq!(backoff.ceiling(), BASE);
    }

    #[test]
    fn delays_stay_within_their_ceiling() {
        let mut backoff = Backoff::new(Duration::from_millis(10), Duration::from_millis(80));
        for _ in 0..200 {
            let delay = backoff.next_delay();
            assert!(delay.delay <= delay.ceiling, "{delay:?}");
        }
        backoff.attempt = 40;
        assert_eq!(backoff.ceiling(), Duration::from_millis(80));
    }

    #[test]
    fn jitter_spans_zero_to_the_ceiling() {
        let ceiling = Duration::from_millis(1000);
        assert_eq!(jitter(ceiling, 0), Duration::ZERO);
        assert_eq!(jitter(ceiling, 1000), ceiling);
        assert_eq!(jitter(ceiling, 1001), Duration::ZERO);
        assert_eq!(jitter(Duration::ZERO, 12345), Duration::ZERO);
    }
}
