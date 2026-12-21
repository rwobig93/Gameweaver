//! Update records: forward compatibility, atomic storage and attempt transitions.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::assert_is_empty)]

use gw_common::paths::Confined;
use gw_update::records::{
    Attempt, DbKind, DbSnapshot, HealthReport, HelperState, Outcome, Phase, PublishedStatus,
    Record, RecordError, RestoreReport, UpdateAction, UpdateRequest, confirm_healthy,
};
use gw_update::{Component, InstallKind, Version};
use serde_json::{Value, json};

const SHA: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00112233445566778899aabbccddeeff0";

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn snapshot() -> DbSnapshot {
    DbSnapshot {
        kind: DbKind::Sqlite,
        path: "/var/lib/gameweaver/update/pre-1.3.0.db".into(),
        sha256: SHA.into(),
        taken_at: "2026-12-19T10:00:00Z".parse().unwrap(),
        audit_high_water: 4182,
    }
}

fn health(version: &str) -> HealthReport {
    HealthReport {
        version: v(version),
        confirmed_at: "2026-12-19T10:05:00Z".parse().unwrap(),
    }
}

fn restore(ok: bool) -> RestoreReport {
    RestoreReport {
        snapshot_sha256: SHA.into(),
        restored_at: "2026-12-19T10:04:00Z".parse().unwrap(),
        ok,
        error: None,
    }
}

fn request() -> UpdateRequest {
    UpdateRequest {
        schema: 1,
        component: Component::Server,
        action: UpdateAction::Apply,
        to: v("1.3.0"),
        artifact: Some("gameweaver-server_1.3.0_amd64.deb".into()),
        manifest: Some("manifest.json".into()),
        signature: Some("manifest.json.minisig2".into()),
        db_snapshot: Some(snapshot()),
        ack_no_db_rollback: None,
        health_timeout_secs: Some(300),
    }
}

fn helper_state() -> HelperState {
    let mut state = HelperState::new(Component::Server, InstallKind::Deb);
    state.attempt = Some(Attempt::new(
        UpdateAction::Apply,
        v("1.2.0"),
        v("1.3.0"),
        Some(snapshot()),
        None,
    ));
    state
}

/// Adds a field a newer release might write, at the top level and in every nested record
/// object (not inside the key ID maps of the trust state).
fn with_future_fields(mut value: Value) -> Value {
    fn add(value: &mut Value) {
        if let Value::Object(map) = value {
            for (key, nested) in map.iter_mut() {
                if key != "highest_seen" && key != "highest_floor" {
                    add(nested);
                }
            }
            map.insert(
                "added_by_a_newer_release".into(),
                json!({"any": ["shape", 1]}),
            );
        }
    }
    add(&mut value);
    value
}

fn read_back<T: Record>(record: &T) -> T {
    let value = with_future_fields(serde_json::to_value(record).unwrap());
    T::from_reader(serde_json::to_vec(&value).unwrap().as_slice()).unwrap()
}

#[test]
fn every_record_reads_with_fields_from_a_newer_release() {
    assert_eq!(read_back(&request()), request());
    assert_eq!(read_back(&health("1.3.0")), health("1.3.0"));
    assert_eq!(read_back(&restore(true)), restore(true));
    let state = helper_state();
    assert_eq!(read_back(&state), state);
    let status = state.published();
    assert_eq!(read_back(&status), status);
}

#[test]
fn newer_schema_numbers_are_read_and_missing_optionals_default() {
    let text = json!({
        "schema": 7,
        "component": "woven",
        "action": "rollback",
        "to": "1.2.0"
    });
    let request = UpdateRequest::from_reader(text.to_string().as_bytes()).unwrap();
    assert_eq!(request.schema, 7);
    assert!(request.db_snapshot.is_none());
    let status =
        PublishedStatus::from_reader(br#"{"schema": 2, "component": "server"}"#.as_slice())
            .unwrap();
    assert!(status.attempt.is_none());
    assert!(status.trust.effective_highest_seen().is_none());
}

#[test]
fn requests_are_validated() {
    let mut bad = request();
    bad.artifact = Some("../../etc/passwd".into());
    assert!(matches!(bad.store_check(), Err(RecordError::Invalid(_))));
    let mut bad = request();
    bad.signature = None;
    assert!(matches!(bad.store_check(), Err(RecordError::Invalid(_))));
    let mut bad = request();
    bad.db_snapshot.as_mut().unwrap().sha256 = "nothex".into();
    assert!(matches!(bad.store_check(), Err(RecordError::Invalid(_))));
    let mut bad = request();
    bad.schema = 0;
    assert!(matches!(bad.store_check(), Err(RecordError::Invalid(_))));
    let big = vec![b' '; 1024 * 1024 + 1];
    assert!(matches!(
        UpdateRequest::from_reader(big.as_slice()),
        Err(RecordError::TooLarge)
    ));
}

trait StoreCheck {
    fn store_check(&self) -> Result<(), RecordError>;
}

impl<T: Record> StoreCheck for T {
    fn store_check(&self) -> Result<(), RecordError> {
        self.validate()
    }
}

#[test]
fn records_are_stored_and_loaded_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let spool = Confined::open_root(dir.path()).unwrap();
    assert!(UpdateRequest::load(&spool).unwrap().is_none());
    request().store(&spool).unwrap();
    assert_eq!(UpdateRequest::load(&spool).unwrap(), Some(request()));
    confirm_healthy(&spool, &v("1.3.0")).unwrap();
    assert_eq!(
        HealthReport::load(&spool).unwrap().unwrap().version,
        v("1.3.0")
    );
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
}

fn attempt(action: UpdateAction, with_snapshot: bool) -> Attempt {
    let (from, to) = match action {
        UpdateAction::Apply => (v("1.2.0"), v("1.3.0")),
        UpdateAction::Rollback => (v("1.3.0"), v("1.2.0")),
    };
    Attempt::new(action, from, to, with_snapshot.then(snapshot), None)
}

#[test]
fn apply_confirms_after_health_of_the_new_version() {
    let mut a = attempt(UpdateAction::Apply, true);
    assert!(
        a.confirm(&health("1.3.0")).is_err(),
        "staged -> confirmed skips applied"
    );
    a.mark_applied().unwrap();
    assert!(
        a.confirm(&health("1.2.0")).is_err(),
        "health of the wrong version"
    );
    a.confirm(&health("1.3.0")).unwrap();
    assert_eq!(a.phase(), Phase::Confirmed);
    assert_eq!(a.outcome(), Some(Outcome::Succeeded));
    assert!(a.fail("late").is_err(), "terminal phases are final");
}

#[test]
fn failed_apply_with_a_snapshot_restores_before_rolling_back() {
    let mut a = attempt(UpdateAction::Apply, true);
    a.mark_applied().unwrap();
    assert!(
        a.complete_rollback(&health("1.2.0")).is_err(),
        "applied -> rolled_back needs the restore"
    );
    a.start_restore().unwrap();
    assert!(a.db_restore_required());
    assert!(
        a.complete_rollback(&health("1.2.0")).is_err(),
        "restore not reported yet"
    );
    let mut other = restore(true);
    other.snapshot_sha256 = "a".repeat(64);
    assert!(
        a.record_restore(&other).is_err(),
        "report for another snapshot"
    );
    a.record_restore(&restore(true)).unwrap();
    assert!(
        a.complete_rollback(&health("1.3.0")).is_err(),
        "health of the failed version"
    );
    a.complete_rollback(&health("1.2.0")).unwrap();
    assert_eq!(a.phase(), Phase::RolledBack);
    assert_eq!(a.db_restored(), Some(true));
}

#[test]
fn failed_apply_without_a_snapshot_rolls_back_binaries_only() {
    let mut a = attempt(UpdateAction::Apply, false);
    a.mark_applied().unwrap();
    assert!(a.start_restore().is_err(), "nothing to restore");
    a.note_reason("1.3.0 did not confirm health").unwrap();
    a.complete_rollback(&health("1.2.0")).unwrap();
    assert_eq!(a.outcome(), Some(Outcome::RolledBack));
    assert_eq!(a.db_restored(), Some(false), "no snapshot means no restore");
    assert_eq!(a.reason(), Some("1.3.0 did not confirm health"));
    assert!(
        a.note_reason("later").is_err(),
        "an ended attempt keeps its reason"
    );
}

#[test]
fn rollback_action_transitions() {
    let mut a = attempt(UpdateAction::Rollback, true);
    assert!(a.mark_applied().is_err(), "a rollback is never applied");
    assert!(
        a.complete_rollback(&health("1.2.0")).is_err(),
        "snapshot not restored"
    );
    a.start_restore().unwrap();
    a.record_restore(&restore(true)).unwrap();
    a.complete_rollback(&health("1.2.0")).unwrap();

    let mut a = attempt(UpdateAction::Rollback, false);
    a.complete_rollback(&health("1.2.0")).unwrap();
    assert_eq!(a.phase(), Phase::RolledBack);
}

#[test]
fn failures_and_interruptions() {
    let mut a = attempt(UpdateAction::Apply, true);
    a.interrupt("helper restarted").unwrap();
    assert_eq!(a.phase(), Phase::Interrupted);
    assert_eq!(a.reason(), Some("helper restarted"));

    let mut a = attempt(UpdateAction::Apply, true);
    a.mark_applied().unwrap();
    assert!(
        a.interrupt("too late").is_err(),
        "applied attempts already changed something"
    );
    a.start_restore().unwrap();
    a.record_restore(&restore(false)).unwrap();
    assert_eq!(a.phase(), Phase::Failed);
    assert_eq!(a.db_restored(), Some(false));
    assert!(a.complete_rollback(&health("1.2.0")).is_err());

    let mut a = attempt(UpdateAction::Apply, false);
    a.fail("signature refused").unwrap();
    assert_eq!(a.outcome(), Some(Outcome::Failed));
    assert!(a.mark_applied().is_err());
}
