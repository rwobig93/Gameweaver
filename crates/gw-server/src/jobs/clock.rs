//! Wall-clock source for the scheduler, replaceable so tests run on tokio's paused time.

use std::fmt;
use std::time::Duration;

use jiff::Timestamp;
use tokio::time::Instant;

/// Source of the current time.
pub trait Clock: Send + Sync + fmt::Debug {
    /// The current instant.
    fn now(&self) -> Timestamp;
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// A clock that starts at a chosen instant and advances with tokio's time, so a paused runtime
/// moves it only when the test advances time.
#[derive(Debug, Clone, Copy)]
pub struct TokioClock {
    start: Timestamp,
    anchor: Instant,
}

impl TokioClock {
    /// A clock reading `start` now.
    pub fn starting_at(start: Timestamp) -> Self {
        Self {
            start,
            anchor: Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Timestamp {
        let elapsed = jiff::SignedDuration::try_from(self.anchor.elapsed())
            .unwrap_or(jiff::SignedDuration::ZERO);
        self.start.checked_add(elapsed).unwrap_or(self.start)
    }
}

/// Whole-nanosecond distance from `from` to `to`, zero when `to` is not later.
pub fn until(from: Timestamp, to: Timestamp) -> Duration {
    let nanos = to.as_nanosecond().saturating_sub(from.as_nanosecond());
    u64::try_from(nanos).map_or(Duration::ZERO, Duration::from_nanos)
}

/// Timestamp text in the format used across the database.
pub fn stamp(at: Timestamp) -> String {
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(at.as_nanosecond())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    crate::auth::timestamp(at)
}
