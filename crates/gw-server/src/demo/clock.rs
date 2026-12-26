//! The one point in time every demo row and reported value is relative to.

use time::{Duration, OffsetDateTime};

use crate::auth::{now, timestamp};

/// The start of the hour in which the demo was seeded. A browser whose clock is frozen here
/// sees the same ages on every run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DemoClock {
    anchor: OffsetDateTime,
}

impl DemoClock {
    pub(super) fn current() -> Self {
        Self::at(now())
    }

    pub(super) fn at(moment: OffsetDateTime) -> Self {
        let anchor = moment
            .replace_minute(0)
            .and_then(|t| t.replace_second(0))
            .and_then(|t| t.replace_nanosecond(0))
            .unwrap_or(moment);
        Self { anchor }
    }

    #[cfg(test)]
    pub(super) fn anchor(self) -> OffsetDateTime {
        self.anchor
    }

    /// The anchor as stored timestamps are written.
    pub(super) fn text(self) -> String {
        timestamp(self.anchor)
    }

    /// The stored form of the time `minutes` before the anchor.
    pub(super) fn ago(self, minutes: i64) -> String {
        timestamp(self.anchor - Duration::minutes(minutes))
    }

    /// The stored form of the time `minutes` after the anchor.
    pub(super) fn ahead(self, minutes: i64) -> String {
        self.ago(-minutes)
    }

    /// The daily cron schedule that ran `minutes` before the anchor.
    pub(super) fn daily_cron(self, minutes: i64) -> String {
        let at = self.anchor - Duration::minutes(minutes);
        format!("{} {} * * *", at.minute(), at.hour())
    }

    /// Milliseconds since the Unix epoch of the time `seconds` before the anchor.
    pub(super) fn millis_ago(self, seconds: i64) -> i64 {
        (self.anchor.unix_timestamp() - seconds) * 1000
    }
}
