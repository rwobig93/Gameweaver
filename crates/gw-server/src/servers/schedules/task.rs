//! What a schedule does and when: actions, their parameters, cadences and warning texts.

use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::{Value, json};

use super::cleanup::CleanupPlan;
use crate::error::ApiError;
use crate::jobs::Schedule;
use crate::rbac::Verb;
use crate::servers::console::check_input;

/// Longest schedule name, in characters.
pub const MAX_NAME: usize = 64;
/// Longest warning lead time, in seconds.
pub const MAX_WARN_SECS: i64 = 3600;
/// Shortest time between runs of an action that restarts, updates, backs up or cleans.
pub const MIN_GAP_HEAVY: SignedDuration = SignedDuration::from_mins(15);
/// Shortest time between runs of a console or RCON command.
pub const MIN_GAP_COMMAND: SignedDuration = SignedDuration::from_mins(1);

/// The action of a schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAction {
    /// Restart the whole server.
    Restart,
    /// Send a line to the console input.
    Command,
    /// Send a command over RCON.
    Rcon,
    /// Back up the server.
    Backup,
    /// Update the game files.
    Update,
    /// Delete old files of a log directory.
    Cleanup,
}

impl TaskAction {
    /// Every action.
    pub const ALL: [Self; 6] = [
        Self::Restart,
        Self::Command,
        Self::Rcon,
        Self::Backup,
        Self::Update,
        Self::Cleanup,
    ];

    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Restart => "restart",
            Self::Command => "command",
            Self::Rcon => "rcon",
            Self::Backup => "backup",
            Self::Update => "update",
            Self::Cleanup => "cleanup",
        }
    }

    /// The action named `text`.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == text)
    }

    /// Every verb the account behind a schedule needs on the server.
    pub const fn verbs(self) -> &'static [Verb] {
        match self {
            Self::Restart => &[Verb::ServerStart, Verb::ServerStop],
            Self::Command | Self::Rcon => &[Verb::ServerConsoleWrite],
            Self::Backup => &[Verb::ServerBackup],
            Self::Update => &[Verb::ServerEdit],
            Self::Cleanup => &[Verb::ServerFilesWrite],
        }
    }

    const fn min_gap(self) -> SignedDuration {
        match self {
            Self::Command | Self::Rcon => MIN_GAP_COMMAND,
            Self::Restart | Self::Backup | Self::Update | Self::Cleanup => MIN_GAP_HEAVY,
        }
    }
}

/// The parameters of an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskParams {
    /// The action takes none.
    None,
    /// A console line.
    Command(String),
    /// An RCON command.
    Rcon(String),
    /// An update, optionally verifying the files.
    Update {
        /// Verify existing files while updating.
        validate: bool,
    },
    /// A file cleanup.
    Cleanup(CleanupPlan),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandParams {
    line: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RconParams {
    command: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateParams {
    #[serde(default)]
    validate: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupParams {
    root: String,
    globs: Vec<String>,
    older_than_days: u32,
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::Validation(format!("params: {}", message.into()))
}

impl TaskParams {
    /// The parameters `value` gives for `action`, or a validation error.
    pub fn parse(action: TaskAction, value: &Value) -> Result<Self, ApiError> {
        let empty = value.is_null() || value.as_object().is_some_and(serde_json::Map::is_empty);
        let bad = |e: serde_json::Error| invalid(e.to_string());
        match action {
            TaskAction::Restart | TaskAction::Backup => {
                if empty {
                    Ok(Self::None)
                } else {
                    Err(invalid("this action takes no parameters"))
                }
            }
            TaskAction::Command => {
                let p: CommandParams = serde_json::from_value(value.clone()).map_err(bad)?;
                check_input("params.line", &p.line)?;
                Ok(Self::Command(p.line))
            }
            TaskAction::Rcon => {
                let p: RconParams = serde_json::from_value(value.clone()).map_err(bad)?;
                check_input("params.command", &p.command)?;
                Ok(Self::Rcon(p.command))
            }
            TaskAction::Update => {
                let p: UpdateParams = if empty {
                    UpdateParams { validate: false }
                } else {
                    serde_json::from_value(value.clone()).map_err(bad)?
                };
                Ok(Self::Update {
                    validate: p.validate,
                })
            }
            TaskAction::Cleanup => {
                let p: CleanupParams = serde_json::from_value(value.clone()).map_err(bad)?;
                let plan = CleanupPlan {
                    root: p.root,
                    globs: p.globs,
                    older_than_days: p.older_than_days,
                };
                plan.check().map_err(invalid)?;
                Ok(Self::Cleanup(plan))
            }
        }
    }

    /// The stored JSON form.
    pub fn to_json(&self) -> Value {
        match self {
            Self::None => json!({}),
            Self::Command(line) => json!({ "line": line }),
            Self::Rcon(command) => json!({ "command": command }),
            Self::Update { validate } => json!({ "validate": validate }),
            Self::Cleanup(plan) => json!({
                "root": plan.root,
                "globs": plan.globs,
                "older_than_days": plan.older_than_days,
            }),
        }
    }
}

/// How a schedule's times are computed.
#[derive(Debug, Clone)]
pub struct Cadence {
    schedule: Schedule,
}

impl Cadence {
    /// The cadence of kind `cron` (five fields) or `daily_at` (`HH:MM`) in `tz`.
    pub fn parse(kind: &str, expr: &str, tz: &TimeZone) -> Result<Self, ApiError> {
        let text = match kind {
            "cron" => format!("cron {}", expr.trim()),
            "daily_at" => format!("daily {}", expr.trim()),
            _ => {
                return Err(ApiError::Validation(
                    "kind: `cron` or `daily_at`".to_owned(),
                ));
            }
        };
        Schedule::parse(&text, tz)
            .map(|schedule| Self { schedule })
            .map_err(|e| ApiError::Validation(format!("schedule: {e}")))
    }

    /// The first run strictly after `after`.
    pub fn next_after(&self, after: Timestamp) -> Option<Timestamp> {
        self.schedule.next_after(after)
    }

    /// The next `count` runs after `after`.
    pub fn upcoming(&self, after: Timestamp, count: usize) -> Vec<Timestamp> {
        let mut out = Vec::with_capacity(count);
        let mut at = after;
        while out.len() < count {
            let Some(next) = self.next_after(at) else {
                break;
            };
            out.push(next);
            at = next;
        }
        out
    }

    /// Refuses a cadence that runs `action` more often than it allows, judged on the next
    /// runs after `from`.
    pub fn check_gap(&self, action: TaskAction, from: Timestamp) -> Result<(), ApiError> {
        let runs = self.upcoming(from, 4);
        let tight = runs
            .windows(2)
            .any(|pair| pair[1].duration_since(pair[0]) < action.min_gap());
        if tight {
            return Err(ApiError::Validation(format!(
                "schedule: {} runs at most every {} minutes",
                action.as_str(),
                action.min_gap().as_secs() / 60
            )));
        }
        Ok(())
    }
}

/// How a warning reaches the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarnVia {
    /// As console input.
    Console,
    /// Over RCON.
    Rcon,
}

impl WarnVia {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Console => "console",
            Self::Rcon => "rcon",
        }
    }

    /// The channel named `text`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "console" => Some(Self::Console),
            "rcon" => Some(Self::Rcon),
            _ => None,
        }
    }
}

/// What a run does when it came due while the server was down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissedPolicy {
    /// Leave it out and wait for the next run.
    Skip,
    /// Run once now, however many runs were missed.
    RunOnce,
}

impl MissedPolicy {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::RunOnce => "run_once",
        }
    }

    /// The policy named `text`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "skip" => Some(Self::Skip),
            "run_once" => Some(Self::RunOnce),
            _ => None,
        }
    }
}

/// Longest warning template, in bytes.
pub const MAX_TEMPLATE_BYTES: usize = 256;

/// The warning text of `template` for `remaining_secs` before `action`: `{seconds}`,
/// `{minutes}` (rounded up) and `{action}` are replaced; nothing else is interpreted.
pub fn render_warning(template: &str, remaining_secs: i64, action: TaskAction) -> String {
    let remaining = remaining_secs.max(0);
    template
        .replace("{seconds}", &remaining.to_string())
        .replace("{minutes}", &(remaining + 59).div_euclid(60).to_string())
        .replace("{action}", action.as_str())
}

/// Checks a warning template as it is saved: one line that is valid console input once
/// rendered with the largest values.
pub fn check_template(template: &str) -> Result<(), ApiError> {
    if template.len() > MAX_TEMPLATE_BYTES {
        return Err(ApiError::Validation(format!(
            "warn_command_template: at most {MAX_TEMPLATE_BYTES} bytes"
        )));
    }
    let sample = render_warning(template, MAX_WARN_SECS, TaskAction::Update);
    check_input("warn_command_template", &sample)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::jobs::schedule::parse_timezone;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn actions_need_the_verbs_of_what_they_do() {
        assert_eq!(
            TaskAction::Restart.verbs(),
            [Verb::ServerStart, Verb::ServerStop]
        );
        assert_eq!(TaskAction::Command.verbs(), [Verb::ServerConsoleWrite]);
        assert_eq!(TaskAction::Rcon.verbs(), [Verb::ServerConsoleWrite]);
        assert_eq!(TaskAction::Backup.verbs(), [Verb::ServerBackup]);
        assert_eq!(TaskAction::Update.verbs(), [Verb::ServerEdit]);
        assert_eq!(TaskAction::Cleanup.verbs(), [Verb::ServerFilesWrite]);
        for action in TaskAction::ALL {
            assert_eq!(TaskAction::parse(action.as_str()), Some(action));
        }
        assert_eq!(TaskAction::parse("kill"), None);
    }

    #[test]
    fn params_follow_the_action() {
        assert_eq!(
            TaskParams::parse(TaskAction::Restart, &json!({})).unwrap(),
            TaskParams::None
        );
        assert!(TaskParams::parse(TaskAction::Restart, &json!({"x": 1})).is_err());
        assert_eq!(
            TaskParams::parse(TaskAction::Command, &json!({"line": "save-all"})).unwrap(),
            TaskParams::Command("save-all".into())
        );
        assert!(TaskParams::parse(TaskAction::Command, &json!({"line": "a\nb"})).is_err());
        assert!(TaskParams::parse(TaskAction::Command, &json!({"line": ""})).is_err());
        assert!(TaskParams::parse(TaskAction::Command, &json!({"command": "x"})).is_err());
        assert_eq!(
            TaskParams::parse(TaskAction::Rcon, &json!({"command": "list"})).unwrap(),
            TaskParams::Rcon("list".into())
        );
        assert_eq!(
            TaskParams::parse(TaskAction::Update, &Value::Null).unwrap(),
            TaskParams::Update { validate: false }
        );
        let cleanup = json!({"root": "logs", "globs": ["*.log"], "older_than_days": 14});
        let parsed = TaskParams::parse(TaskAction::Cleanup, &cleanup).unwrap();
        assert_eq!(parsed.to_json(), cleanup);
        assert!(
            TaskParams::parse(
                TaskAction::Cleanup,
                &json!({"root": "logs", "globs": ["../*"], "older_than_days": 14})
            )
            .is_err()
        );
    }

    #[test]
    fn cadences_are_evaluated_in_their_zone() {
        let berlin = parse_timezone("Europe/Berlin").unwrap();
        let daily = Cadence::parse("daily_at", "04:00", &berlin).unwrap();
        // 04:00 in Berlin is 03:00 UTC in winter and 02:00 UTC in summer.
        assert_eq!(
            daily.next_after(at("2027-01-10T00:00:00Z")),
            Some(at("2027-01-10T03:00:00Z"))
        );
        assert_eq!(
            daily.next_after(at("2027-07-10T00:00:00Z")),
            Some(at("2027-07-10T02:00:00Z"))
        );
        let cron = Cadence::parse("cron", "30 4 * * 1", &berlin).unwrap();
        assert_eq!(
            cron.next_after(at("2027-01-10T00:00:00Z")),
            Some(at("2027-01-11T03:30:00Z"))
        );
        assert!(Cadence::parse("cron", "nonsense", &berlin).is_err());
        assert!(Cadence::parse("daily_at", "25:00", &berlin).is_err());
        assert!(Cadence::parse("every", "5m", &berlin).is_err());
    }

    #[test]
    fn heavy_actions_cannot_run_every_minute() {
        let utc = TimeZone::UTC;
        let every_minute = Cadence::parse("cron", "* * * * *", &utc).unwrap();
        let from = at("2027-01-10T00:00:00Z");
        assert!(every_minute.check_gap(TaskAction::Restart, from).is_err());
        assert!(every_minute.check_gap(TaskAction::Command, from).is_ok());
        let quarter = Cadence::parse("cron", "*/15 * * * *", &utc).unwrap();
        assert!(quarter.check_gap(TaskAction::Backup, from).is_ok());
        let tight = Cadence::parse("cron", "*/10 * * * *", &utc).unwrap();
        assert!(tight.check_gap(TaskAction::Update, from).is_err());
    }

    #[test]
    fn warnings_fill_in_the_time_left() {
        assert_eq!(
            render_warning(
                "say {action} in {minutes} min ({seconds}s)",
                290,
                TaskAction::Restart
            ),
            "say restart in 5 min (290s)"
        );
        assert!(check_template("say Restarting in {minutes} minutes").is_ok());
        assert!(check_template("say a\nstop").is_err());
        assert!(check_template(&"x".repeat(MAX_TEMPLATE_BYTES + 1)).is_err());
    }
}
