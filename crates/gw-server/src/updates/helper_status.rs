//! The helper's published status (`<state>/status/server.json`), a file the server can read
//! but not write. It is the source of truth for the attempt's phase and outcome and for the
//! trust state (highest-seen versions, floor, failed versions) the server's pre-checks use;
//! the server never treats its own copy as authoritative.

use std::io::{self, Read};
use std::path::Path;

use gw_update::TrustState;
use gw_update::records::{PublishedStatus, Record, RecordError};

/// Reads the published status; `None` when the helper has not published one (no update ever
/// ran, or the install has no helper).
pub fn read(path: &Path) -> Result<Option<PublishedStatus>, RecordError> {
    match std::fs::File::open(path) {
        Ok(file) => {
            PublishedStatus::from_reader(file.take(gw_update::records::MAX_RECORD_BYTES + 1))
                .map(Some)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Reads the published status, logging and ignoring a file that cannot be read.
pub fn read_or_log(path: &Path) -> Option<PublishedStatus> {
    match read(path) {
        Ok(status) => status,
        Err(error) => {
            tracing::warn!(%error, "cannot read the update helper's status");
            None
        }
    }
}

/// The trust state for pre-checks: the helper's, or an empty one before any update.
pub fn trust(status: Option<&PublishedStatus>) -> TrustState {
    status.map_or_else(TrustState::default, |s| s.trust.clone())
}

/// What a booting or running server has to do for the published attempt, shared with Woven.
pub use gw_update::records::{Duty, duty};

#[cfg(test)]
mod tests {
    use gw_update::Version;
    use gw_update::records::{
        Attempt, DbKind, DbSnapshot, HealthReport, RestoreReport, UpdateAction,
    };

    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn snapshot() -> DbSnapshot {
        DbSnapshot {
            kind: DbKind::Sqlite,
            path: "/var/lib/gameweaver/updates/db.sqlite3".into(),
            sha256: "a".repeat(64),
            taken_at: jiff::Timestamp::now(),
            audit_high_water: 0,
        }
    }

    #[test]
    fn duties_follow_the_attempt() {
        let mut apply = Attempt::new(
            UpdateAction::Apply,
            v("1.2.0"),
            v("1.3.0"),
            Some(snapshot()),
            None,
        );
        assert_eq!(
            duty(Some(&apply), &v("1.2.0")),
            Duty::Wait,
            "helper verifying"
        );
        apply.mark_applied().unwrap();
        assert_eq!(duty(Some(&apply), &v("1.3.0")), Duty::ConfirmHealth);
        assert_eq!(duty(Some(&apply), &v("1.2.0")), Duty::Wait);
        apply.start_restore().unwrap();
        assert_eq!(duty(Some(&apply), &v("1.2.0")), Duty::RestoreDatabase);
        apply
            .record_restore(&RestoreReport {
                snapshot_sha256: "a".repeat(64),
                restored_at: jiff::Timestamp::now(),
                ok: true,
                error: None,
            })
            .unwrap();
        apply
            .complete_rollback(&HealthReport {
                version: v("1.2.0"),
                confirmed_at: jiff::Timestamp::now(),
            })
            .unwrap();
        assert_eq!(duty(Some(&apply), &v("1.2.0")), Duty::None);

        let mut binary_only = Attempt::new(UpdateAction::Apply, v("1.2.0"), v("1.3.0"), None, None);
        binary_only.mark_applied().unwrap();
        assert_eq!(
            duty(Some(&binary_only), &v("1.2.0")),
            Duty::ConfirmHealth,
            "the binary went back without a snapshot"
        );
        let rollback = Attempt::new(UpdateAction::Rollback, v("1.3.0"), v("1.2.0"), None, None);
        assert_eq!(duty(Some(&rollback), &v("1.2.0")), Duty::ConfirmHealth);
        assert_eq!(duty(None, &v("1.2.0")), Duty::None);
    }
}
