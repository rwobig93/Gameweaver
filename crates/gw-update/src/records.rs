//! Update records exchanged between a component and its privileged update helper.
//!
//! - The component (server or Woven) writes `update-request.json`, `health.json` and
//!   `restore.json` in its own spool dir.
//! - The helper writes its authoritative `state.json` in its own work dir and publishes
//!   `status.json` to a file the component can read but not write.
//!
//! Every schema only grows optional fields and unknown fields are ignored, because after a
//! rollback an older binary must read records a newer one wrote.

use std::io::{self, Read};

use gw_common::atomic;
use gw_common::paths::{Confined, FsError};
use jiff::Timestamp;
use semver::Version;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::manifest::{Component, InstallKind, is_safe_file_name};
use crate::trust::TrustState;

/// Schema version written by this build. Readers accept any version from 1 up.
pub const RECORD_SCHEMA: u32 = 1;
/// Largest record read.
pub const MAX_RECORD_BYTES: u64 = 1024 * 1024;

/// Why a record could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// File system failure.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Read failure.
    #[error("reading the record failed: {0}")]
    Io(#[from] io::Error),
    /// Larger than [`MAX_RECORD_BYTES`].
    #[error("the record is larger than allowed")]
    TooLarge,
    /// Not valid JSON for the record type.
    #[error("the record is malformed: {0}")]
    Json(#[from] serde_json::Error),
    /// Valid JSON with values the record does not allow.
    #[error("the record is invalid: {0}")]
    Invalid(&'static str),
}

/// A JSON record stored under a fixed file name and replaced atomically.
pub trait Record: Serialize + DeserializeOwned {
    /// File name in the spool or work dir.
    const FILE_NAME: &'static str;

    /// Checks values beyond their types.
    fn validate(&self) -> Result<(), RecordError> {
        Ok(())
    }

    /// Reads and validates a record from an open handle, at most [`MAX_RECORD_BYTES`]. The
    /// helper opens files in a service-writable spool itself (without following links) and
    /// passes the handle here.
    fn from_reader(reader: impl Read) -> Result<Self, RecordError> {
        let mut bytes = Vec::new();
        reader.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(RecordError::TooLarge);
        }
        let record: Self = serde_json::from_slice(&bytes)?;
        record.validate()?;
        Ok(record)
    }

    /// Reads the record from `dir`; `None` when there is none.
    fn load(dir: &Confined) -> Result<Option<Self>, RecordError> {
        match dir.open_read(Self::FILE_NAME) {
            Ok(file) => Self::from_reader(file).map(Some),
            Err(FsError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Validates the record and replaces it in `dir` atomically.
    fn store(&self, dir: &Confined) -> Result<(), RecordError> {
        self.validate()?;
        let bytes = serde_json::to_vec_pretty(self)?;
        atomic::write(dir, Self::FILE_NAME, &bytes)?;
        Ok(())
    }
}

fn check_schema(schema: u32) -> Result<(), RecordError> {
    if schema == 0 {
        return Err(RecordError::Invalid("schema must be 1 or later"));
    }
    Ok(())
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// What the component asks the helper to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateAction {
    /// Install a verified new version.
    Apply,
    /// Go back to the cached previous version.
    Rollback,
}

/// Database engine of a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbKind {
    /// SQLite file copy.
    Sqlite,
    /// PostgreSQL dump.
    Postgres,
}

/// The pre-update database snapshot a rollback restores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbSnapshot {
    /// Engine.
    pub kind: DbKind,
    /// Absolute path of the snapshot file.
    pub path: String,
    /// Lower-case hex SHA-256 of the snapshot file.
    pub sha256: String,
    /// When it was taken.
    pub taken_at: Timestamp,
    /// The newest audit row time in the snapshot, in Unix milliseconds. Audit rows from this
    /// time on that the restored database lacks (matched by row ID) are re-appended after a
    /// restore.
    pub audit_high_water: i64,
}

impl DbSnapshot {
    fn validate(&self) -> Result<(), RecordError> {
        if self.path.is_empty() || self.path.contains('\0') {
            return Err(RecordError::Invalid("db_snapshot.path is empty"));
        }
        if !is_sha256(&self.sha256) {
            return Err(RecordError::Invalid("db_snapshot.sha256 is not a SHA-256"));
        }
        Ok(())
    }
}

/// An admin's acknowledgement that this update has no automatic database rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoDbRollbackAck {
    /// Who acknowledged it.
    pub by: String,
    /// When.
    pub at: Timestamp,
}

/// `update-request.json`, written by the component in its spool dir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRequest {
    /// Record schema.
    pub schema: u32,
    /// Component to update.
    pub component: Component,
    /// Apply or roll back.
    pub action: UpdateAction,
    /// Target version.
    pub to: Version,
    /// Artifact file name in the spool (apply only).
    #[serde(default)]
    pub artifact: Option<String>,
    /// Manifest file name in the spool (apply only).
    #[serde(default)]
    pub manifest: Option<String>,
    /// Manifest signature file name in the spool (apply only).
    #[serde(default)]
    pub signature: Option<String>,
    /// Pre-update database snapshot, or `None` when acknowledged away.
    #[serde(default)]
    pub db_snapshot: Option<DbSnapshot>,
    /// Acknowledgement of an update without database rollback.
    #[serde(default)]
    pub ack_no_db_rollback: Option<NoDbRollbackAck>,
    /// How long the new or restored version has to confirm health, in seconds; the helper
    /// clamps it to its bounds and uses its default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_timeout_secs: Option<u64>,
}

impl Record for UpdateRequest {
    const FILE_NAME: &'static str = "update-request.json";

    fn validate(&self) -> Result<(), RecordError> {
        check_schema(self.schema)?;
        let files = [&self.artifact, &self.manifest, &self.signature];
        for name in files.iter().copied().flatten() {
            if !is_safe_file_name(name) {
                return Err(RecordError::Invalid(
                    "a spool file name is not a plain file name",
                ));
            }
        }
        if self.action == UpdateAction::Apply && files.iter().any(|f| f.is_none()) {
            return Err(RecordError::Invalid(
                "an apply request names the artifact, manifest and signature",
            ));
        }
        if let Some(snapshot) = &self.db_snapshot {
            snapshot.validate()?;
        }
        Ok(())
    }
}

/// `health.json`: the component confirms it started healthy on `version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    /// Running version.
    pub version: Version,
    /// When health was confirmed.
    pub confirmed_at: Timestamp,
}

impl Record for HealthReport {
    const FILE_NAME: &'static str = "health.json";
}

/// Writes `health.json` in the component's spool dir for the version now running.
pub fn confirm_healthy(spool: &Confined, version: &Version) -> Result<(), RecordError> {
    HealthReport {
        version: version.clone(),
        confirmed_at: Timestamp::now(),
    }
    .store(spool)
}

/// `restore.json`: the component reports a database restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreReport {
    /// SHA-256 of the snapshot that was restored.
    pub snapshot_sha256: String,
    /// When the restore finished.
    pub restored_at: Timestamp,
    /// Whether it succeeded.
    pub ok: bool,
    /// Failure summary.
    #[serde(default)]
    pub error: Option<String>,
}

impl Record for RestoreReport {
    const FILE_NAME: &'static str = "restore.json";

    fn validate(&self) -> Result<(), RecordError> {
        if !is_sha256(&self.snapshot_sha256) {
            return Err(RecordError::Invalid("snapshot_sha256 is not a SHA-256"));
        }
        Ok(())
    }
}

/// The previous version's artifact the helper keeps for rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedPrevious {
    /// Version.
    pub version: Version,
    /// Install kind of the artifact.
    pub kind: InstallKind,
    /// Lower-case hex SHA-256 of the artifact.
    pub sha256: String,
    /// Path of the artifact in the work dir.
    pub path: String,
}

/// Where an attempt stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Verified and staged; nothing touched yet.
    Staged,
    /// New binaries in place, waiting for health.
    Applied,
    /// Restoring the pre-update database.
    Restoring,
    /// The new version confirmed health.
    Confirmed,
    /// The restored version confirmed health.
    RolledBack,
    /// Stopped with an error.
    Failed,
    /// Stopped before anything was touched.
    Interrupted,
}

impl Phase {
    /// Whether no further transition is allowed.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Confirmed | Self::RolledBack | Self::Failed | Self::Interrupted
        )
    }
}

/// How an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The target version runs.
    Succeeded,
    /// The previous version runs again.
    RolledBack,
    /// The attempt failed.
    Failed,
    /// The attempt stopped before anything changed.
    Interrupted,
}

/// A transition the attempt state machine refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot move an {action:?} attempt from {from:?} to {to:?}: {reason}")]
pub struct TransitionError {
    /// The attempt's action.
    pub action: UpdateAction,
    /// Current phase.
    pub from: Phase,
    /// Requested phase.
    pub to: Phase,
    /// Why.
    pub reason: &'static str,
}

/// The helper's current or last update attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    /// Apply or roll back.
    pub action: UpdateAction,
    /// Version before the attempt.
    pub from: Version,
    /// Version the attempt moves to.
    pub to: Version,
    /// When the attempt started.
    pub at: Timestamp,
    phase: Phase,
    #[serde(default)]
    outcome: Option<Outcome>,
    #[serde(default)]
    reason: Option<String>,
    /// Pre-update database snapshot, if one was taken.
    #[serde(default)]
    pub db_snapshot: Option<DbSnapshot>,
    #[serde(default)]
    db_restore_required: bool,
    #[serde(default)]
    db_restored: Option<bool>,
    /// Acknowledgement of an update without database rollback.
    #[serde(default)]
    pub ack_no_db_rollback: Option<NoDbRollbackAck>,
}

impl Attempt {
    /// A new attempt in [`Phase::Staged`].
    pub fn new(
        action: UpdateAction,
        from: Version,
        to: Version,
        db_snapshot: Option<DbSnapshot>,
        ack_no_db_rollback: Option<NoDbRollbackAck>,
    ) -> Self {
        Self {
            action,
            from,
            to,
            at: Timestamp::now(),
            phase: Phase::Staged,
            outcome: None,
            reason: None,
            db_snapshot,
            db_restore_required: false,
            db_restored: None,
            ack_no_db_rollback,
        }
    }

    /// Current phase.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// How it ended, once terminal.
    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome
    }

    /// Failure or interruption reason.
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }

    /// Whether the database must be restored before the rollback completes.
    pub fn db_restore_required(&self) -> bool {
        self.db_restore_required
    }

    /// Whether the database restore succeeded, once reported.
    pub fn db_restored(&self) -> Option<bool> {
        self.db_restored
    }

    /// The version a completed rollback runs.
    pub fn rollback_version(&self) -> &Version {
        match self.action {
            UpdateAction::Apply => &self.from,
            UpdateAction::Rollback => &self.to,
        }
    }

    fn refuse(&self, to: Phase, reason: &'static str) -> TransitionError {
        TransitionError {
            action: self.action,
            from: self.phase,
            to,
            reason,
        }
    }

    fn check_open(&self, to: Phase) -> Result<(), TransitionError> {
        if self.phase.is_terminal() {
            return Err(self.refuse(to, "the attempt already ended"));
        }
        Ok(())
    }

    /// `staged -> applied`: the new binaries are in place (apply only).
    pub fn mark_applied(&mut self) -> Result<(), TransitionError> {
        self.check_open(Phase::Applied)?;
        if self.action != UpdateAction::Apply || self.phase != Phase::Staged {
            return Err(self.refuse(Phase::Applied, "only a staged apply can be applied"));
        }
        self.phase = Phase::Applied;
        Ok(())
    }

    /// `applied -> restoring` (apply that failed health) or `staged -> restoring` (rollback):
    /// the database is being restored from the snapshot.
    pub fn start_restore(&mut self) -> Result<(), TransitionError> {
        self.check_open(Phase::Restoring)?;
        let from_ok = match self.action {
            UpdateAction::Apply => self.phase == Phase::Applied,
            UpdateAction::Rollback => self.phase == Phase::Staged,
        };
        if !from_ok {
            return Err(self.refuse(Phase::Restoring, "not a phase a restore can start from"));
        }
        if self.db_snapshot.is_none() {
            return Err(self.refuse(Phase::Restoring, "there is no database snapshot"));
        }
        self.phase = Phase::Restoring;
        self.db_restore_required = true;
        Ok(())
    }

    /// Records the component's restore report while restoring. A report for another
    /// snapshot is refused; a failed restore ends the attempt as failed.
    pub fn record_restore(&mut self, report: &RestoreReport) -> Result<(), TransitionError> {
        if self.phase != Phase::Restoring {
            return Err(self.refuse(Phase::Restoring, "no restore is in progress"));
        }
        let expected = self.db_snapshot.as_ref().map(|s| s.sha256.as_str());
        if expected != Some(report.snapshot_sha256.as_str()) {
            return Err(self.refuse(Phase::Restoring, "the report is for another snapshot"));
        }
        self.db_restored = Some(report.ok);
        if !report.ok {
            self.end(
                Phase::Failed,
                Outcome::Failed,
                Some("the database restore failed"),
            );
        }
        Ok(())
    }

    /// `applied -> confirmed`: the new version reported health.
    pub fn confirm(&mut self, health: &HealthReport) -> Result<(), TransitionError> {
        self.check_open(Phase::Confirmed)?;
        if self.action != UpdateAction::Apply || self.phase != Phase::Applied {
            return Err(self.refuse(Phase::Confirmed, "only an applied update can be confirmed"));
        }
        if health.version.cmp_precedence(&self.to).is_ne() {
            return Err(self.refuse(Phase::Confirmed, "health was reported for another version"));
        }
        self.end(Phase::Confirmed, Outcome::Succeeded, None);
        Ok(())
    }

    /// `-> rolled_back` once the restored version reported health: from `restoring` after a
    /// successful database restore, or without a snapshot from `applied` (apply) or `staged`
    /// (binary-only rollback).
    pub fn complete_rollback(&mut self, health: &HealthReport) -> Result<(), TransitionError> {
        self.check_open(Phase::RolledBack)?;
        let to = Phase::RolledBack;
        match (self.phase, self.db_snapshot.is_some()) {
            (Phase::Restoring, _) => {
                if self.db_restored != Some(true) {
                    return Err(self.refuse(to, "the database restore has not succeeded"));
                }
            }
            (Phase::Applied, false) if self.action == UpdateAction::Apply => {}
            (Phase::Staged, false) if self.action == UpdateAction::Rollback => {}
            (Phase::Applied | Phase::Staged, true) => {
                return Err(self.refuse(to, "the database snapshot must be restored first"));
            }
            _ => return Err(self.refuse(to, "not a phase a rollback can complete from")),
        }
        if health
            .version
            .cmp_precedence(self.rollback_version())
            .is_ne()
        {
            return Err(self.refuse(to, "health was reported for another version"));
        }
        if self.db_snapshot.is_none() {
            self.db_restored = Some(false);
        }
        // The reason the rollback started stays: it is what the admin needs to see.
        let reason = self.reason.take();
        self.end(Phase::RolledBack, Outcome::RolledBack, reason.as_deref());
        Ok(())
    }

    /// Records why an open attempt is being rolled back, before the rollback completes.
    pub fn note_reason(&mut self, reason: impl Into<String>) -> Result<(), TransitionError> {
        self.check_open(self.phase)?;
        self.reason = Some(reason.into());
        Ok(())
    }

    /// Any open phase `-> failed`.
    pub fn fail(&mut self, reason: impl Into<String>) -> Result<(), TransitionError> {
        self.check_open(Phase::Failed)?;
        self.phase = Phase::Failed;
        self.outcome = Some(Outcome::Failed);
        self.reason = Some(reason.into());
        Ok(())
    }

    /// `staged -> interrupted`: stopped before anything was touched.
    pub fn interrupt(&mut self, reason: impl Into<String>) -> Result<(), TransitionError> {
        self.check_open(Phase::Interrupted)?;
        if self.phase != Phase::Staged {
            return Err(self.refuse(Phase::Interrupted, "something was already changed"));
        }
        self.phase = Phase::Interrupted;
        self.outcome = Some(Outcome::Interrupted);
        self.reason = Some(reason.into());
        Ok(())
    }

    fn end(&mut self, phase: Phase, outcome: Outcome, reason: Option<&str>) {
        self.phase = phase;
        self.outcome = Some(outcome);
        self.reason = reason.map(str::to_owned);
    }
}

/// `state.json`: the helper's authoritative state, in its root- or SYSTEM-only work dir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperState {
    /// Record schema.
    pub schema: u32,
    /// The component this helper updates.
    pub component: Component,
    /// How the component was installed.
    pub install_kind: InstallKind,
    /// The anti-rollback trust state.
    #[serde(default)]
    pub trust: TrustState,
    /// The previous version's artifact, kept for rollback.
    #[serde(default)]
    pub cached_previous: Option<CachedPrevious>,
    /// Current or last attempt.
    #[serde(default)]
    pub attempt: Option<Attempt>,
}

impl HelperState {
    /// A fresh state.
    pub fn new(component: Component, install_kind: InstallKind) -> Self {
        Self {
            schema: RECORD_SCHEMA,
            component,
            install_kind,
            trust: TrustState::default(),
            cached_previous: None,
            attempt: None,
        }
    }

    /// The read-only copy the helper publishes for the component.
    pub fn published(&self) -> PublishedStatus {
        PublishedStatus {
            schema: RECORD_SCHEMA,
            component: self.component,
            trust: self.trust.clone(),
            attempt: self.attempt.clone(),
        }
    }
}

impl Record for HelperState {
    const FILE_NAME: &'static str = "state.json";

    fn validate(&self) -> Result<(), RecordError> {
        check_schema(self.schema)
    }
}

/// `status.json`: what the helper publishes to a file the component can read but not
/// write. Components build their pre-check [`TrustState`] from it and never treat it as
/// authoritative.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedStatus {
    /// Record schema.
    pub schema: u32,
    /// The component.
    pub component: Component,
    /// The helper's trust state at publication.
    #[serde(default)]
    pub trust: TrustState,
    /// Current or last attempt.
    #[serde(default)]
    pub attempt: Option<Attempt>,
}

impl Record for PublishedStatus {
    const FILE_NAME: &'static str = "status.json";

    fn validate(&self) -> Result<(), RecordError> {
        check_schema(self.schema)
    }
}

/// What a booting component has to do for the helper's published attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Duty {
    /// Nothing is open.
    None,
    /// An attempt is open and this binary must confirm its health for it.
    ConfirmHealth,
    /// The database snapshot must be restored before migrating, then health confirmed.
    RestoreDatabase,
    /// An attempt is open that this binary has no part in (the helper is still verifying,
    /// or it waits for another version); wait.
    Wait,
}

/// The duty of a component running `version` for `attempt`.
pub fn duty(attempt: Option<&Attempt>, version: &Version) -> Duty {
    let Some(attempt) = attempt else {
        return Duty::None;
    };
    if attempt.phase().is_terminal() {
        return Duty::None;
    }
    let is = |v: &Version| v.cmp_precedence(version).is_eq();
    match attempt.phase() {
        Phase::Restoring if attempt.db_restore_required() && is(attempt.rollback_version()) => {
            Duty::RestoreDatabase
        }
        Phase::Applied if attempt.action == UpdateAction::Apply && is(&attempt.to) => {
            Duty::ConfirmHealth
        }
        Phase::Applied | Phase::Staged
            if is(attempt.rollback_version())
                && attempt.db_snapshot.is_none()
                && !(attempt.phase() == Phase::Staged && attempt.action == UpdateAction::Apply) =>
        {
            Duty::ConfirmHealth
        }
        _ => Duty::Wait,
    }
}
