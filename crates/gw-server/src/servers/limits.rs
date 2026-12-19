//! Player and memory limits of a server: the values behind the `max_players`, `memory_min` and
//! `memory_max` placeholders.
//!
//! They are stored on the server row (`max_players`, `memory_min_mb`, `memory_max_mb`; null
//! while not set) and pushed to the host with the other launch values. A definition that uses a
//! placeholder needs its value, so creating a server without it is refused.

use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::hosts::{HostTelemetryRepo, SqlHostRepo};
use gw_gamedef::{Definition, Placeholder};

use super::install_plan::templates;
use crate::error::ApiError;

/// Accepted player limits.
pub const MAX_PLAYERS_RANGE: (i64, i64) = (1, 100_000);
/// Accepted memory sizes, in megabytes.
pub const MEMORY_MB_RANGE: (i64, i64) = (64, 1_048_576);

const MIB: u64 = 1024 * 1024;

/// The limits of one server; `None` leaves a limit unset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerLimits {
    /// Player limit.
    pub max_players: Option<i64>,
    /// Minimum memory in megabytes.
    pub memory_min_mb: Option<i64>,
    /// Maximum memory in megabytes.
    pub memory_max_mb: Option<i64>,
}

fn in_range(field: &str, value: Option<i64>, (low, high): (i64, i64)) -> Result<(), ApiError> {
    match value {
        Some(v) if !(low..=high).contains(&v) => Err(ApiError::Validation(format!(
            "{field}: must be between {low} and {high}"
        ))),
        _ => Ok(()),
    }
}

impl ServerLimits {
    /// The limits stored on `row`.
    pub fn of(row: &GameServerRow) -> Self {
        Self {
            max_players: row.max_players,
            memory_min_mb: row.memory_min_mb,
            memory_max_mb: row.memory_max_mb,
        }
    }

    /// Store the limits on `row`.
    pub fn apply(self, row: &mut GameServerRow) {
        row.max_players = self.max_players;
        row.memory_min_mb = self.memory_min_mb;
        row.memory_max_mb = self.memory_max_mb;
    }

    /// Checks ranges and order, and that the maximum fits the host's memory when the host
    /// reported it (`host_memory_bytes`).
    pub fn validate(&self, host_memory_bytes: Option<u64>) -> Result<(), ApiError> {
        in_range("max_players", self.max_players, MAX_PLAYERS_RANGE)?;
        in_range("memory_min_mb", self.memory_min_mb, MEMORY_MB_RANGE)?;
        in_range("memory_max_mb", self.memory_max_mb, MEMORY_MB_RANGE)?;
        if let (Some(min), Some(max)) = (self.memory_min_mb, self.memory_max_mb)
            && min > max
        {
            return Err(ApiError::Validation(
                "memory_min_mb: must not be above memory_max_mb".into(),
            ));
        }
        if let (Some(max), Some(total)) = (self.memory_max_mb, host_memory_bytes)
            && total > 0
            && u64::try_from(max).unwrap_or(u64::MAX) > total / MIB
        {
            return Err(ApiError::Validation(format!(
                "memory_max_mb: the host has {} MB of memory",
                total / MIB
            )));
        }
        Ok(())
    }

    /// The limits `definition` uses and this set does not hold, by field name.
    pub fn missing(&self, definition: &Definition) -> Vec<&'static str> {
        let used = |p: Placeholder| templates(definition).any(|t| t.placeholders().any(|q| q == p));
        [
            (Placeholder::MaxPlayers, "max_players", self.max_players),
            (Placeholder::MemoryMin, "memory_min_mb", self.memory_min_mb),
            (Placeholder::MemoryMax, "memory_max_mb", self.memory_max_mb),
        ]
        .into_iter()
        .filter(|(placeholder, _, value)| value.is_none() && used(*placeholder))
        .map(|(_, name, _)| name)
        .collect()
    }

    /// Refuses a set that lacks a limit `definition` uses.
    pub fn require(&self, definition: &Definition) -> Result<(), ApiError> {
        let missing = self.missing(definition);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(ApiError::Validation(format!(
                "the game needs {} to start; set {}",
                if missing.len() == 1 {
                    "a value"
                } else {
                    "values"
                },
                missing.join(", ")
            )))
        }
    }
}

/// The host's total memory in bytes from its stored inventory, when it reported one.
pub async fn host_memory_bytes(db: &gw_db::Db, host_id: &str) -> Option<u64> {
    let telemetry = SqlHostRepo::new(db.clone()).telemetry(host_id).await.ok()?;
    let inventory: gw_protocol::inventory::Inventory =
        serde_json::from_str(telemetry.inventory_json.as_deref()?).ok()?;
    Some(inventory.memory_total_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(args: &[&str]) -> Definition {
        let json = serde_json::json!({
            "schema_version": 1,
            "launch": [{
                "key": "run", "executable": "java",
                "args": args,
            }]
        });
        Definition::from_json(&json.to_string()).expect("definition")
    }

    #[test]
    fn ranges_order_and_host_memory_are_checked() {
        let ok = ServerLimits {
            max_players: Some(20),
            memory_min_mb: Some(512),
            memory_max_mb: Some(2048),
        };
        assert!(ok.validate(None).is_ok());
        assert!(ok.validate(Some(4096 * MIB)).is_ok());
        for bad in [
            ServerLimits {
                max_players: Some(0),
                ..ok
            },
            ServerLimits {
                max_players: Some(100_001),
                ..ok
            },
            ServerLimits {
                memory_min_mb: Some(63),
                ..ok
            },
            ServerLimits {
                memory_max_mb: Some(1_048_577),
                ..ok
            },
            ServerLimits {
                memory_min_mb: Some(4096),
                ..ok
            },
        ] {
            assert!(bad.validate(None).is_err(), "{bad:?}");
        }
        assert!(ok.validate(Some(1024 * MIB)).is_err());
        assert!(ok.validate(Some(0)).is_ok());
    }

    #[test]
    fn a_definition_needs_the_limits_it_uses() {
        let java = definition(&[
            "-Xms{{gw.memory_min}}",
            "-Xmx{{gw.memory_max}}",
            "{{gw.max_players}}",
        ]);
        let none = ServerLimits::default();
        assert_eq!(
            none.missing(&java),
            ["max_players", "memory_min_mb", "memory_max_mb"]
        );
        assert!(none.require(&java).is_err());
        let all = ServerLimits {
            max_players: Some(1),
            memory_min_mb: Some(64),
            memory_max_mb: Some(64),
        };
        assert!(all.require(&java).is_ok());
        assert!(
            none.require(&definition(&["--name={{gw.server_name}}"]))
                .is_ok()
        );
    }
}
