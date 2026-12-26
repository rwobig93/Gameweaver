//! `last-exit.json`: how a launch ended, written by the shim before it reports the exit, so a
//! Woven that was down sees the result when it starts again.
//!
//! The file lives in the game-writable server dir, so Woven treats it as untrusted: it opens
//! it without following links ([`MAX_BYTES`] at most), parses it with [`LastExit::parse`] and
//! only uses it when [`LastExit::belongs_to`] matches the runtime record.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::protocol::{ExitReason, ExitReport};

/// File name inside `<server_dir>/.gameweaver`.
pub const FILE_NAME: &str = "last-exit.json";
/// Largest file Woven reads.
pub const MAX_BYTES: usize = 4096;
/// Format version.
pub const VERSION: u32 = 1;

/// The exit record of one launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastExit {
    /// Format version, [`VERSION`].
    pub version: u32,
    /// The server.
    pub server_id: Uuid,
    /// The launch that ended.
    pub launch_id: Uuid,
    /// Exit code, when there is one.
    pub code: Option<i32>,
    /// Terminating signal (Linux), when there is one.
    pub signal: Option<i32>,
    /// Unix seconds of the exit.
    pub at: i64,
    /// Why the launch ended.
    pub reason: ExitReason,
    /// Last console sequence number of the launch.
    pub last_seq: u64,
}

/// A record that cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum LastExitError {
    /// Larger than [`MAX_BYTES`].
    #[error("last-exit.json is larger than {MAX_BYTES} bytes")]
    TooLarge,
    /// Not a valid record.
    #[error("last-exit.json is invalid: {0}")]
    Invalid(String),
}

impl LastExit {
    /// The record for `report`.
    pub fn new(server_id: Uuid, launch_id: Uuid, report: &ExitReport) -> Self {
        Self {
            version: VERSION,
            server_id,
            launch_id,
            code: report.code,
            signal: report.signal,
            at: report.at,
            reason: report.reason,
            last_seq: report.last_seq,
        }
    }

    /// Parses untrusted bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, LastExitError> {
        if bytes.len() > MAX_BYTES {
            return Err(LastExitError::TooLarge);
        }
        let record: Self =
            serde_json::from_slice(bytes).map_err(|e| LastExitError::Invalid(e.to_string()))?;
        if record.version != VERSION {
            return Err(LastExitError::Invalid(format!(
                "unknown version {}",
                record.version
            )));
        }
        if record.signal.is_some_and(|s| !(1..=128).contains(&s)) {
            return Err(LastExitError::Invalid("signal out of range".to_owned()));
        }
        if record.at < 0 {
            return Err(LastExitError::Invalid("negative time".to_owned()));
        }
        Ok(record)
    }

    /// Whether the record is about this server's `launch_id`; a record from an earlier launch
    /// says nothing about the current one.
    pub fn belongs_to(&self, server_id: Uuid, launch_id: Uuid) -> bool {
        self.server_id == server_id && self.launch_id == launch_id
    }

    /// The report the record holds.
    pub fn report(&self) -> ExitReport {
        ExitReport {
            code: self.code,
            signal: self.signal,
            at: self.at,
            reason: self.reason,
            last_seq: self.last_seq,
        }
    }

    /// JSON for the file.
    pub fn to_json(&self) -> Vec<u8> {
        // A struct of plain fields always serializes.
        serde_json::to_vec(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> LastExit {
        LastExit::new(
            Uuid::new_v4(),
            Uuid::new_v4(),
            &ExitReport {
                code: Some(0),
                signal: None,
                at: 1_797_567_152,
                reason: ExitReason::Shutdown,
                last_seq: 42,
            },
        )
    }

    #[test]
    fn round_trips_and_matches_only_its_launch() {
        let record = record();
        let parsed = LastExit::parse(&record.to_json()).unwrap();
        assert_eq!(parsed, record);
        assert!(parsed.belongs_to(record.server_id, record.launch_id));
        assert!(!parsed.belongs_to(record.server_id, Uuid::new_v4()));
        assert!(!parsed.belongs_to(Uuid::new_v4(), record.launch_id));
        let json = String::from_utf8(record.to_json()).unwrap();
        assert!(json.contains(r#""reason":"shutdown""#), "{json}");
    }

    #[test]
    fn rejects_oversized_and_malformed_records() {
        assert!(matches!(
            LastExit::parse(&vec![b' '; MAX_BYTES + 1]),
            Err(LastExitError::TooLarge)
        ));
        assert!(LastExit::parse(b"{}").is_err());
        let mut bad = record();
        bad.version = 9;
        assert!(LastExit::parse(&bad.to_json()).is_err());
        let mut bad = record();
        bad.signal = Some(500);
        assert!(LastExit::parse(&bad.to_json()).is_err());
        let mut bad = record();
        bad.at = -1;
        assert!(LastExit::parse(&bad.to_json()).is_err());
        let text = String::from_utf8(record().to_json())
            .unwrap()
            .replace("shutdown", "nonsense");
        assert!(LastExit::parse(text.as_bytes()).is_err());
    }
}
