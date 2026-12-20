//! `update-state.json` in the data dir: the server's own phases of an attempt up to the
//! hand-over and, from then on, a mirror of the helper's published status, with a bounded
//! log. It survives restarts so the progress page resumes, but it is never authoritative: a
//! deleted or edited file only loses the service-side detail, and the page falls back to the
//! helper's published status.
//!
//! Every change is announced on the `system` topic as `update_status_changed` (phase only);
//! the page then reads `GET /api/v1/updates/status`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use gw_protocol::browser::EventPayload;
use gw_update::records::{Attempt, DbSnapshot, Outcome, Phase, UpdateAction};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::events::{EventBus, Topic};

/// File name in the data dir.
pub const STATE_FILE: &str = "update-state.json";
/// Log lines kept per attempt.
pub const MAX_LOG: usize = 200;
/// Longest log line kept.
const MAX_LINE: usize = 500;

/// The server's own phases; from [`ServicePhase::Helper`] on the helper's phase applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServicePhase {
    /// Checking that the update can run.
    Precheck,
    /// Downloading and verifying the manifest and artifacts.
    Download,
    /// Entering maintenance mode.
    Maintenance,
    /// Taking the database snapshot.
    Snapshot,
    /// Writing the request and starting the helper.
    Handover,
    /// The helper runs the attempt; its published status applies.
    Helper,
    /// The server stopped the attempt before the hand-over.
    Failed,
}

/// An admin's acknowledgement that the attempt has no automatic database rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UpdateAck {
    /// Username of the admin.
    pub by: String,
    /// When, RFC 3339 UTC.
    pub at: String,
}

/// One log line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UpdateLogLine {
    /// When, RFC 3339 UTC.
    pub at: String,
    /// What happened.
    pub message: String,
}

/// The persisted state of the current or last attempt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateState {
    /// Record schema.
    pub schema: u32,
    /// Apply or roll back.
    pub action: UpdateAction,
    /// Version before the attempt.
    pub from: String,
    /// Version the attempt moves to.
    pub to: String,
    /// Username of who started it, or `system` for automatic installs.
    pub actor: String,
    /// When it started.
    pub started_at: Timestamp,
    /// The server's phase.
    pub phase: ServicePhase,
    /// When the helper was started.
    #[serde(default)]
    pub handed_over_at: Option<Timestamp>,
    /// Why the server stopped the attempt.
    #[serde(default)]
    pub error: Option<String>,
    /// The pre-update snapshot.
    #[serde(default)]
    pub db_snapshot: Option<DbSnapshot>,
    /// Acknowledgement of an update without database rollback.
    #[serde(default)]
    pub ack: Option<UpdateAck>,
    /// Applied migration level before the update.
    #[serde(default)]
    pub migration_level_before: Option<i64>,
    /// Applied migration level once the new version ran.
    #[serde(default)]
    pub migration_level_after: Option<i64>,
    /// When the helper published `confirmed`.
    #[serde(default)]
    pub confirmed_at: Option<Timestamp>,
    /// The helper phase last mirrored.
    #[serde(default)]
    pub helper_phase: Option<Phase>,
    /// Log lines, oldest first.
    #[serde(default)]
    pub log: Vec<UpdateLogLine>,
}

impl UpdateState {
    /// A new attempt in [`ServicePhase::Precheck`].
    pub fn new(action: UpdateAction, from: &str, to: &str, actor: &str) -> Self {
        Self {
            schema: 1,
            action,
            from: from.to_owned(),
            to: to.to_owned(),
            actor: actor.to_owned(),
            started_at: Timestamp::now(),
            phase: ServicePhase::Precheck,
            handed_over_at: None,
            error: None,
            db_snapshot: None,
            ack: None,
            migration_level_before: None,
            migration_level_after: None,
            confirmed_at: None,
            helper_phase: None,
            log: Vec::new(),
        }
    }

    /// Appends a log line, dropping the oldest past [`MAX_LOG`].
    pub fn push_log(&mut self, message: &str) {
        let message: String = message.chars().take(MAX_LINE).collect();
        self.log.push(UpdateLogLine {
            at: Timestamp::now().to_string(),
            message,
        });
        if self.log.len() > MAX_LOG {
            let excess = self.log.len() - MAX_LOG;
            self.log.drain(..excess);
        }
    }

    /// Whether the helper's `attempt` is the one this state handed over (it started at or
    /// after the hand-over, allowing for clock skew between the processes).
    pub fn owns(&self, attempt: &Attempt) -> bool {
        self.handed_over_at.is_some_and(|at| {
            attempt.at.as_second() + 5 >= at.as_second()
                && attempt.to.to_string() == self.to
                && attempt.action == self.action
        })
    }
}

/// The phase shown for an attempt: the server's before the hand-over, the helper's after.
pub fn phase_name(state: Option<&UpdateState>, attempt: Option<&Attempt>) -> String {
    match (state, attempt) {
        (Some(state), Some(attempt)) if state.owns(attempt) => helper_phase_name(attempt),
        (Some(state), _) if state.phase != ServicePhase::Helper => service_phase_name(state.phase),
        (_, Some(attempt)) => helper_phase_name(attempt),
        (Some(_), None) => "handover".to_owned(),
        (None, None) => "idle".to_owned(),
    }
}

fn service_phase_name(phase: ServicePhase) -> String {
    serde_json::to_value(phase)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The helper phase name: `staged` while it verifies, then `applied`, `restoring` and the
/// terminal `confirmed`, `rolled_back`, `failed` or `interrupted`.
pub fn helper_phase_name(attempt: &Attempt) -> String {
    match attempt.phase() {
        Phase::Staged => "staged",
        Phase::Applied => "applied",
        Phase::Restoring => "restoring",
        Phase::Confirmed => "confirmed",
        Phase::RolledBack => "rolled_back",
        Phase::Failed => "failed",
        Phase::Interrupted => "interrupted",
    }
    .to_owned()
}

/// The outcome name of a terminal attempt.
pub fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Succeeded => "succeeded",
        Outcome::RolledBack => "rolled_back",
        Outcome::Failed => "failed",
        Outcome::Interrupted => "interrupted",
    }
}

/// The state file with an in-memory copy, announcing changes.
#[derive(Debug)]
pub struct Progress {
    path: PathBuf,
    state: Mutex<Option<UpdateState>>,
    events: Arc<EventBus>,
}

impl Progress {
    /// Loads `path`; an unreadable or edited file is ignored (the helper's status still
    /// shows the attempt).
    pub fn load(path: &Path, events: Arc<EventBus>) -> Self {
        let state = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<UpdateState>(&bytes).ok());
        Self {
            path: path.to_path_buf(),
            state: Mutex::new(state),
            events,
        }
    }

    /// A copy of the current state.
    pub fn get(&self) -> Option<UpdateState> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the state with `state` and saves it.
    pub fn begin(&self, state: UpdateState) {
        let phase = state.phase;
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
        self.save_and_announce(&service_phase_name(phase));
    }

    /// Changes the state with `f`, saves it and announces the phase.
    pub fn update(&self, f: impl FnOnce(&mut UpdateState)) {
        let phase = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(state) = guard.as_mut() else {
                return;
            };
            f(state);
            service_phase_name(state.phase)
        };
        self.save_and_announce(&phase);
    }

    /// Moves to `phase` and logs `message`.
    pub fn phase(&self, phase: ServicePhase, message: &str) {
        self.update(|s| {
            s.phase = phase;
            s.push_log(message);
        });
    }

    /// Logs `message` without changing the phase.
    pub fn log(&self, message: &str) {
        self.update(|s| s.push_log(message));
    }

    /// Stops the attempt before the hand-over with `error`.
    pub fn fail(&self, error: &str) {
        self.update(|s| {
            s.phase = ServicePhase::Failed;
            s.error = Some(error.to_owned());
            s.push_log(error);
        });
    }

    /// Announces a phase change seen in the helper's status.
    pub fn announce(&self, phase: &str) {
        let payload = EventPayload::UpdateStatusChanged {
            phase: phase.to_owned(),
        };
        if let Err(error) = self.events.publish(&Topic::system(), payload) {
            tracing::debug!(%error, "cannot announce the update phase");
        }
    }

    fn save_and_announce(&self, phase: &str) {
        if let Some(state) = self.get()
            && let Err(error) = save(&self.path, &state)
        {
            tracing::warn!(%error, "cannot save the update state");
        }
        self.announce(phase);
    }
}

fn save(path: &Path, state: &UpdateState) -> Result<(), String> {
    let dir = path.parent().ok_or("the state file has no directory")?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the state file has no name")?;
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    let confined = gw_common::paths::Confined::open_root(dir).map_err(|e| e.to_string())?;
    gw_common::atomic::write(&confined, name, &bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_survives_a_reload_and_an_edited_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let events = Arc::new(EventBus::default());
        let progress = Progress::load(&path, Arc::clone(&events));
        assert!(progress.get().is_none());
        progress.begin(UpdateState::new(
            UpdateAction::Apply,
            "1.2.0",
            "1.3.0",
            "boss",
        ));
        progress.phase(ServicePhase::Download, "downloading 1.3.0");
        let reloaded = Progress::load(&path, Arc::clone(&events));
        let state = reloaded.get().unwrap();
        assert_eq!(state.phase, ServicePhase::Download);
        assert_eq!(state.log.last().unwrap().message, "downloading 1.3.0");

        std::fs::write(&path, b"{ not json").unwrap();
        assert!(Progress::load(&path, Arc::clone(&events)).get().is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(Progress::load(&path, events).get().is_none());
    }

    #[test]
    fn the_log_is_bounded() {
        let mut state = UpdateState::new(UpdateAction::Apply, "1.2.0", "1.3.0", "boss");
        for i in 0..(MAX_LOG + 25) {
            state.push_log(&format!("line {i}"));
        }
        assert_eq!(state.log.len(), MAX_LOG);
        assert_eq!(state.log[0].message, "line 25");
    }

    #[test]
    fn the_helper_phase_wins_once_the_attempt_is_handed_over() {
        let mut state = UpdateState::new(UpdateAction::Apply, "1.2.0", "1.3.0", "boss");
        state.phase = ServicePhase::Snapshot;
        let attempt = Attempt::new(
            UpdateAction::Apply,
            gw_update::Version::new(1, 2, 0),
            gw_update::Version::new(1, 3, 0),
            None,
            None,
        );
        assert_eq!(phase_name(Some(&state), None), "snapshot");
        state.phase = ServicePhase::Helper;
        state.handed_over_at = Some(Timestamp::now());
        assert_eq!(phase_name(Some(&state), Some(&attempt)), "staged");
        assert_eq!(phase_name(None, Some(&attempt)), "staged");
        assert_eq!(phase_name(None, None), "idle");
    }
}
