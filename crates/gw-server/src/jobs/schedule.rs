//! When a job runs: a fixed interval, a time of day in a time zone, or a cron expression.

use std::fmt;
use std::time::Duration;

use croner::Cron;
use croner::parser::{CronParser, Seconds};
use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;

/// Shortest interval an operator may configure.
pub const MIN_INTERVAL: Duration = Duration::from_secs(10);
/// Longest interval an operator may configure.
pub const MAX_INTERVAL: Duration = Duration::from_hours(720);

/// Longest accepted schedule or setting text.
const MAX_TEXT: usize = 128;

/// Share of an interval that may be added as jitter.
pub const JITTER_FRACTION: f64 = 0.1;

/// A schedule or setting that cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ScheduleError(pub String);

/// When a job runs.
#[derive(Debug, Clone)]
pub enum Schedule {
    /// Repeat after the given delay, measured from the end of the previous attempt, with up to
    /// 10 % jitter so jobs started together do not stay in step.
    Interval(Duration),
    /// Every day at a local time in a time zone. A time that does not exist on a day because
    /// clocks jump forward runs at the first instant after the gap; a time that occurs twice
    /// runs at its first occurrence.
    DailyAt(Time, TimeZone),
    /// A five-field cron expression evaluated in a time zone.
    Cron(Box<Cron>, TimeZone),
    /// Only when somebody starts it.
    OnDemand,
}

impl Schedule {
    /// The first run strictly after `after`, without jitter; `None` when no later time exists.
    pub fn next_after(&self, after: Timestamp) -> Option<Timestamp> {
        match self {
            Self::Interval(delay) => {
                let delay = jiff::SignedDuration::try_from(*delay).ok()?;
                after.checked_add(delay).ok()
            }
            Self::DailyAt(time, tz) => {
                let mut date = after.to_zoned_datetime(tz.clone()).date();
                // Three days cover a skipped day, so the loop always finds a later instant.
                for _ in 0..3 {
                    let candidate = tz.to_zoned_datetime(time.to_datetime(date)).ok()?;
                    if candidate.timestamp() > after {
                        return Some(candidate.timestamp());
                    }
                    date = date.tomorrow().ok()?;
                }
                None
            }
            Self::Cron(cron, tz) => cron
                .find_next_occurrence(&after.to_zoned_datetime(tz.clone()), false)
                .ok()
                .map(|zoned| zoned.timestamp()),
            Self::OnDemand => None,
        }
    }

    /// The jitter added to an interval run: `unit` in `[0, 1]` of `fraction` of the interval.
    /// Zero for every other schedule kind.
    pub fn jitter(&self, fraction: f64, unit: f64) -> Duration {
        match self {
            Self::Interval(delay) => {
                let share = (fraction.clamp(0.0, JITTER_FRACTION)) * unit.clamp(0.0, 1.0);
                delay.mul_f64(share)
            }
            Self::DailyAt(..) | Self::Cron(..) | Self::OnDemand => Duration::ZERO,
        }
    }

    /// Parse operator text: `every <n>s|m|h|d`, `daily HH:MM` or `cron <five fields>`. Times
    /// of day and cron expressions use `tz`.
    pub fn parse(text: &str, tz: &TimeZone) -> Result<Self, ScheduleError> {
        let text = text.trim();
        if text.is_empty() || text.len() > MAX_TEXT {
            return Err(ScheduleError(format!(
                "schedule must be 1 to {MAX_TEXT} characters"
            )));
        }
        let (kind, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let rest = rest.trim();
        match kind {
            "every" => parse_interval(rest).map(Self::Interval),
            "daily" => Ok(Self::DailyAt(parse_daily_time(rest)?, tz.clone())),
            "cron" => {
                let cron = CronParser::builder()
                    .seconds(Seconds::Disallowed)
                    .build()
                    .parse(rest)
                    .map_err(|e| ScheduleError(format!("invalid cron expression: {e}")))?;
                Ok(Self::Cron(Box::new(cron), tz.clone()))
            }
            _ => Err(ScheduleError(
                "schedule must start with every, daily or cron".into(),
            )),
        }
    }
}

/// Text form accepted by [`Schedule::parse`], except for a job without a schedule: an operator turns
/// a schedule off by disabling the job.
impl fmt::Display for Schedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interval(delay) => {
                let secs = delay.as_secs();
                if secs % 86_400 == 0 {
                    write!(f, "every {}d", secs / 86_400)
                } else if secs % 3600 == 0 {
                    write!(f, "every {}h", secs / 3600)
                } else if secs % 60 == 0 {
                    write!(f, "every {}m", secs / 60)
                } else {
                    write!(f, "every {secs}s")
                }
            }
            Self::DailyAt(time, _) => write!(f, "daily {:02}:{:02}", time.hour(), time.minute()),
            Self::Cron(cron, _) => write!(f, "cron {}", cron.as_str()),
            Self::OnDemand => f.write_str("on demand"),
        }
    }
}

fn parse_interval(text: &str) -> Result<Duration, ScheduleError> {
    let invalid = || ScheduleError("interval must look like 30s, 15m, 6h or 1d".into());
    let unit = text.chars().last().ok_or_else(invalid)?;
    let multiplier = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => return Err(invalid()),
    };
    let count: u64 = text[..text.len() - 1].parse().map_err(|_| invalid())?;
    let delay = Duration::from_secs(count.checked_mul(multiplier).ok_or_else(invalid)?);
    if !(MIN_INTERVAL..=MAX_INTERVAL).contains(&delay) {
        return Err(ScheduleError(
            "interval must be between 10 seconds and 30 days".into(),
        ));
    }
    Ok(delay)
}

/// Parse a 24-hour `HH:MM` time of day.
pub fn parse_daily_time(text: &str) -> Result<Time, ScheduleError> {
    let invalid = || ScheduleError("time of day must look like 04:00 (24-hour HH:MM)".into());
    let (hour, minute) = text.trim().split_once(':').ok_or_else(invalid)?;
    let digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hour) || !digits(minute) {
        return Err(invalid());
    }
    let hour: i8 = hour.parse().map_err(|_| invalid())?;
    let minute: i8 = minute.parse().map_err(|_| invalid())?;
    Time::new(hour, minute, 0, 0).map_err(|_| invalid())
}

/// Look up an IANA time zone name such as `UTC` or `Europe/Berlin`.
pub fn parse_timezone(name: &str) -> Result<TimeZone, ScheduleError> {
    let name = name.trim();
    let plausible = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'));
    if !plausible {
        return Err(ScheduleError("not a valid IANA time zone name".into()));
    }
    TimeZone::get(name).map_err(|_| ScheduleError(format!("unknown time zone {name:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn tz(name: &str) -> TimeZone {
        parse_timezone(name).unwrap()
    }

    #[test]
    fn daily_at_tracks_the_offset_across_the_spring_forward_change() {
        let schedule =
            Schedule::DailyAt(parse_daily_time("04:00").unwrap(), tz("America/New_York"));
        // 2027-03-14 is the US spring-forward day: 04:00 is UTC-5 before it and UTC-4 after.
        let before = schedule.next_after(at("2027-03-13T00:00:00Z")).unwrap();
        assert_eq!(before, at("2027-03-13T09:00:00Z"));
        let after = schedule.next_after(before).unwrap();
        assert_eq!(after, at("2027-03-14T08:00:00Z"));
    }

    #[test]
    fn daily_at_tracks_the_offset_across_the_fall_back_change() {
        let schedule =
            Schedule::DailyAt(parse_daily_time("04:00").unwrap(), tz("America/New_York"));
        // 2027-11-07 is the US fall-back day.
        let before = schedule.next_after(at("2027-11-06T00:00:00Z")).unwrap();
        assert_eq!(before, at("2027-11-06T08:00:00Z"));
        let after = schedule.next_after(before).unwrap();
        assert_eq!(after, at("2027-11-07T09:00:00Z"));
    }

    #[test]
    fn daily_at_skips_to_after_the_gap_when_the_time_does_not_exist() {
        let schedule =
            Schedule::DailyAt(parse_daily_time("02:30").unwrap(), tz("America/New_York"));
        let next = schedule.next_after(at("2027-03-14T00:00:00Z")).unwrap();
        // 02:30 does not exist on 2027-03-14; the run moves to 03:30 EDT.
        assert_eq!(next, at("2027-03-14T07:30:00Z"));
    }

    #[test]
    fn daily_at_runs_a_repeated_time_once_at_its_first_occurrence() {
        let schedule =
            Schedule::DailyAt(parse_daily_time("01:30").unwrap(), tz("America/New_York"));
        let first = schedule.next_after(at("2027-11-07T00:00:00Z")).unwrap();
        assert_eq!(first, at("2027-11-07T05:30:00Z"));
        let next = schedule.next_after(first).unwrap();
        assert_eq!(next, at("2027-11-08T06:30:00Z"));
    }

    #[test]
    fn daily_at_in_utc_is_strictly_after() {
        let schedule = Schedule::DailyAt(parse_daily_time("04:00").unwrap(), TimeZone::UTC);
        assert_eq!(
            schedule.next_after(at("2027-01-01T04:00:00Z")).unwrap(),
            at("2027-01-02T04:00:00Z")
        );
    }

    #[test]
    fn cron_uses_the_time_zone() {
        let schedule = Schedule::parse("cron 30 4 * * *", &tz("Europe/Berlin")).unwrap();
        assert_eq!(
            schedule.next_after(at("2027-07-01T00:00:00Z")).unwrap(),
            at("2027-07-01T02:30:00Z")
        );
    }

    #[test]
    fn interval_jitter_stays_within_ten_percent() {
        let schedule = Schedule::Interval(Duration::from_secs(600));
        assert_eq!(schedule.jitter(0.1, 0.0), Duration::ZERO);
        assert_eq!(schedule.jitter(0.1, 1.0), Duration::from_secs(60));
        assert_eq!(schedule.jitter(5.0, 1.0), Duration::from_secs(60));
        assert_eq!(schedule.jitter(0.0, 1.0), Duration::ZERO);
        let daily = Schedule::DailyAt(Time::midnight(), TimeZone::UTC);
        assert_eq!(daily.jitter(0.1, 1.0), Duration::ZERO);
    }

    #[test]
    fn parse_round_trips_and_rejects_bad_text() {
        let utc = TimeZone::UTC;
        for text in [
            "every 15m",
            "every 90s",
            "every 6h",
            "every 2d",
            "daily 04:00",
        ] {
            assert_eq!(Schedule::parse(text, &utc).unwrap().to_string(), text);
        }
        for text in [
            "",
            "every",
            "every 5s",
            "every 31d",
            "every 1w",
            "every -5m",
            "daily 25:00",
            "daily 4:00",
            "daily 04:60",
            "cron",
            "cron * * *",
            "cron * * * * * *",
            "hourly",
        ] {
            assert!(
                Schedule::parse(text, &utc).is_err(),
                "{text:?} was accepted"
            );
        }
    }

    #[test]
    fn timezone_names_are_validated() {
        assert!(parse_timezone("UTC").is_ok());
        assert!(parse_timezone("Europe/Berlin").is_ok());
        assert!(parse_timezone("Nowhere/Land").is_err());
        assert!(parse_timezone("../etc/passwd").is_err());
        assert!(parse_timezone("").is_err());
    }
}
