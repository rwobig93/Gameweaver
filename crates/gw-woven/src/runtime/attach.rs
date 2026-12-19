//! Re-attach after a Woven restart: each runtime record is checked against the live process
//! or unit before anything is signalled.
//!
//! - Alive with the same identity: wait up to [`ATTACH_WAIT`] for its shim to dial back.
//! - Gone: the shim's `last-exit.json` of the same launch says how it ended; without one the
//!   end is unknown and counts as a crash.
//! - Something else holds the identity (pid reuse, another invocation): never signalled; the
//!   record is cleared and a host warning is logged.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use gw_common::fs_meta::FileOwner;
use gw_common::paths::Confined;
use gw_shim::last_exit::{self, LastExit};
use gw_shim::protocol::ExitReport;
use gw_shim::spec::STATE_DIR;
use uuid::Uuid;

use super::AttachOutcome;

/// How long Woven waits for a live shim to dial back after a restart.
pub const ATTACH_WAIT: Duration = Duration::from_secs(30);

/// What the OS says about a runtime record's process or unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// The recorded process or unit runs.
    Alive,
    /// It no longer runs.
    Gone,
    /// Something else holds the identity; never signal it.
    Different(String),
    /// The check itself failed; treated as alive and never signalled.
    Unknown(String),
}

/// The exit record the shim of `launch_id` left in `server_dir`, if it is there, belongs to
/// that launch and parses. `owner` is the account the shim runs as; `None` reads it as a
/// file of Woven's own (isolation `none`).
pub fn read_last_exit(
    server_dir: &Path,
    owner: Option<&FileOwner>,
    server_id: Uuid,
    launch_id: Uuid,
) -> Option<ExitReport> {
    read_step_exit(server_dir, None, owner, server_id, launch_id)
}

/// [`read_last_exit`] for launch step `step` (its start-order index; `None` for the primary),
/// whose shim records its exit under `ipc_id` (the step's channel id) in its own state
/// directory.
pub fn read_step_exit(
    server_dir: &Path,
    step: Option<u8>,
    owner: Option<&FileOwner>,
    ipc_id: Uuid,
    launch_id: Uuid,
) -> Option<ExitReport> {
    let server_id = ipc_id;
    let root = Confined::open_root(server_dir).ok()?;
    let rel = match step {
        None => format!("{STATE_DIR}/{}", last_exit::FILE_NAME),
        Some(index) => format!("{STATE_DIR}/s{index}/{}", last_exit::FILE_NAME),
    };
    let file = match owner {
        Some(owner) => root.open_read_untrusted(&rel, owner),
        None => root.open_read(&rel),
    }
    .ok()?;
    let mut bytes = Vec::new();
    let limit = u64::try_from(last_exit::MAX_BYTES).ok()? + 1;
    file.take(limit).read_to_end(&mut bytes).ok()?;
    if bytes.len() > last_exit::MAX_BYTES {
        return None;
    }
    LastExit::parse(&bytes)
        .ok()
        .filter(|exit| exit.belongs_to(server_id, launch_id))
        .map(|exit| exit.report())
}

/// The outcome of a server whose launch ended while Woven was down.
pub fn exited(server_id: Uuid, report: Option<&ExitReport>) -> AttachOutcome {
    AttachOutcome::Exited {
        server_id,
        exit_code: report.and_then(|r| r.code),
        requested: report.is_some_and(|r| r.reason.requested()),
        exited_at: report.map(|r| r.at),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use gw_shim::protocol::ExitReason;

    use super::*;

    fn report(reason: ExitReason) -> ExitReport {
        ExitReport {
            code: Some(0),
            signal: None,
            at: 1_700_000_000,
            reason,
            last_seq: 12,
        }
    }

    #[test]
    fn the_exit_record_of_the_same_launch_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
        assert!(read_last_exit(dir.path(), None, server, launch).is_none());
        std::fs::create_dir(dir.path().join(STATE_DIR)).unwrap();
        let record = LastExit::new(server, launch, &report(ExitReason::Stop));
        std::fs::write(
            dir.path().join(STATE_DIR).join(last_exit::FILE_NAME),
            record.to_json(),
        )
        .unwrap();
        let read = read_last_exit(dir.path(), None, server, launch).unwrap();
        assert_eq!(read.reason, ExitReason::Stop);
        assert!(read_last_exit(dir.path(), None, server, Uuid::new_v4()).is_none());

        let outcome = exited(server, Some(&read));
        assert_eq!(
            outcome,
            AttachOutcome::Exited {
                server_id: server,
                exit_code: Some(0),
                requested: true,
                exited_at: Some(1_700_000_000),
            }
        );
        let unknown = exited(server, None);
        assert!(matches!(
            unknown,
            AttachOutcome::Exited {
                requested: false,
                ..
            }
        ));
    }

    #[test]
    fn an_oversized_or_foreign_exit_record_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
        std::fs::create_dir(dir.path().join(STATE_DIR)).unwrap();
        let path = dir.path().join(STATE_DIR).join(last_exit::FILE_NAME);
        std::fs::write(&path, vec![b' '; last_exit::MAX_BYTES + 1]).unwrap();
        assert!(read_last_exit(dir.path(), None, server, launch).is_none());
        let foreign = LastExit::new(Uuid::new_v4(), launch, &report(ExitReason::Exited));
        std::fs::write(&path, foreign.to_json()).unwrap();
        assert!(read_last_exit(dir.path(), None, server, launch).is_none());
    }
}
