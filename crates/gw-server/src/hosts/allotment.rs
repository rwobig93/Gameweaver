//! The editable allotment of a host: who may create servers on it and how many fit.
//!
//! A public host takes servers from every signed-in account, so those servers and their
//! mods run inside the host owner's trust boundary: they share the game user and the
//! servers directory and can read and change each other's files. A private host takes
//! servers only from accounts with a grant on it. `hosts.default_visibility` decides what
//! a newly enrolled host starts as.

use std::sync::Arc;

use gw_db::repo::host_allotment::{AllotmentRow, VISIBILITY_PRIVATE, VISIBILITY_PUBLIC};
use serde_json::json;

use crate::error::ApiError;
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting: the visibility a newly enrolled host starts with.
pub const DEFAULT_VISIBILITY: &str = "hosts.default_visibility";

/// Most servers a limit can be set to.
pub const MAX_SERVERS: i64 = 100_000;
/// Largest CPU reserve, in percent.
pub const MAX_RESERVE_CPU_PCT: i64 = 100;
/// Largest memory reserve, in MB.
pub const MAX_RESERVE_RAM_MB: i64 = 16_777_216;
/// Largest disk reserve, in GB.
pub const MAX_RESERVE_DISK_GB: i64 = 1_048_576;

/// Register the setting.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::new(
        DEFAULT_VISIBILITY,
        SettingKind::Enum {
            values: &[VISIBILITY_PUBLIC, VISIBILITY_PRIVATE],
        },
        json!(VISIBILITY_PRIVATE),
        "Whether a newly enrolled host accepts servers from every account (public) or only from accounts with a grant on it (private)",
    ));
}

/// The visibility new hosts start with; private without a settings store.
pub fn default_visibility(settings: Option<&Arc<Settings>>) -> &'static str {
    match settings.and_then(|s| s.get::<String>(DEFAULT_VISIBILITY).ok()) {
        Some(value) if value == VISIBILITY_PUBLIC => VISIBILITY_PUBLIC,
        _ => VISIBILITY_PRIVATE,
    }
}

/// Whether `value` names a visibility.
pub fn is_visibility(value: &str) -> bool {
    value == VISIBILITY_PUBLIC || value == VISIBILITY_PRIVATE
}

fn limit(name: &str, value: Option<i64>) -> Result<(), ApiError> {
    match value {
        Some(n) if !(1..=MAX_SERVERS).contains(&n) => Err(ApiError::Validation(format!(
            "{name}: 1 to {MAX_SERVERS}, or null for no limit"
        ))),
        _ => Ok(()),
    }
}

fn reserve(name: &str, value: i64, max: i64) -> Result<(), ApiError> {
    if (0..=max).contains(&value) {
        Ok(())
    } else {
        Err(ApiError::Validation(format!("{name}: 0 to {max}")))
    }
}

/// Reject an allotment the database would refuse, with a message that names the field.
pub fn validate(row: &AllotmentRow) -> Result<(), ApiError> {
    if !is_visibility(&row.visibility) {
        return Err(ApiError::Validation(
            "visibility: must be public or private".into(),
        ));
    }
    limit("max_servers", row.max_servers)?;
    limit("max_servers_per_user", row.max_servers_per_user)?;
    reserve("reserve_cpu_pct", row.reserve_cpu_pct, MAX_RESERVE_CPU_PCT)?;
    reserve("reserve_ram_mb", row.reserve_ram_mb, MAX_RESERVE_RAM_MB)?;
    reserve("reserve_disk_gb", row.reserve_disk_gb, MAX_RESERVE_DISK_GB)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> AllotmentRow {
        AllotmentRow {
            id: "h".into(),
            visibility: VISIBILITY_PRIVATE.into(),
            max_servers: Some(4),
            max_servers_per_user: None,
            reserve_cpu_pct: 10,
            reserve_ram_mb: 512,
            reserve_disk_gb: 5,
        }
    }

    #[test]
    fn a_sane_allotment_is_accepted() {
        assert!(validate(&row()).is_ok());
    }

    #[test]
    fn out_of_range_fields_are_named() {
        for (edit, field) in [
            (
                (|r: &mut AllotmentRow| r.visibility = "open".into()) as fn(&mut AllotmentRow),
                "visibility",
            ),
            (|r| r.max_servers = Some(0), "max_servers"),
            (
                |r| r.max_servers_per_user = Some(MAX_SERVERS + 1),
                "max_servers_per_user",
            ),
            (|r| r.reserve_cpu_pct = 101, "reserve_cpu_pct"),
            (|r| r.reserve_ram_mb = -1, "reserve_ram_mb"),
            (|r| r.reserve_disk_gb = i64::MAX, "reserve_disk_gb"),
        ] {
            let mut bad = row();
            edit(&mut bad);
            let message = validate(&bad).unwrap_err().to_string();
            assert!(message.starts_with(field), "{field}: {message}");
        }
    }
}
