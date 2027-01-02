//! Manual games: files the owner uploads or a URL check fetches, and the lookup of upstream
//! versions.
//!
//! [`files`] stores and hashes files, [`selectors`] picks values out of version check
//! responses, [`templates`] builds addresses from them, [`version_check`] makes the guarded
//! requests and holds the hourly job, and [`game_checks`] runs the check of one game and keeps
//! what it downloads.

pub mod files;
pub mod game_checks;
pub mod selectors;
pub mod templates;
pub mod version_check;

use serde_json::json;

use crate::settings::{SettingDef, SettingKind, SettingsRegistry};

/// Setting holding the largest accepted file, uploaded or fetched, in bytes.
pub const MAX_UPLOAD_SETTING: &str = "files.max_upload_bytes";

/// Register the settings of manual games.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            MAX_UPLOAD_SETTING,
            SettingKind::Int {
                min: 1024 * 1024,
                max: 64 * 1024 * 1024 * 1024,
            },
            json!(files::DEFAULT_MAX_UPLOAD_BYTES),
            "Largest game file in bytes that can be uploaded or fetched by a version check",
        )
        .admin_only(),
    );
}
