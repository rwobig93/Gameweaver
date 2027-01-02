//! The `steam.*` settings: the opt-in switches and the patterns that leave servers of the shipped
//! list out.

use std::sync::Arc;

use serde_json::json;

use super::matcher::Matcher;
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting that turns the daily sync on.
pub const SYNC_ENABLED_SETTING: &str = "steam.sync_enabled";
/// Setting holding the phrases that leave a listed server out.
pub const EXCLUDED_PATTERNS_SETTING: &str = "steam.excluded_name_patterns";
/// Setting that lets the server fetch the default images and the texts of games from Steam.
pub const IMAGES_ENABLED_SETTING: &str = "steam.images_enabled";

/// Register the Steam settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            SYNC_ENABLED_SETTING,
            false,
            "Add the dedicated servers on Steam that this release knows to the catalog, once a day (contacts Steam and a third-party SteamCMD mirror)",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            EXCLUDED_PATTERNS_SETTING,
            SettingKind::List {
                max_items: 64,
                item_max_len: 64,
                check: None,
            },
            json!([]),
            "The sync leaves out listed servers with one of these words or phrases in the name of the entry, the game or the server app (case-insensitive)",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::boolean(
            IMAGES_ENABLED_SETTING,
            true,
            "Fetch the default images of games with a Steam app id, and the texts of those that follow a catalog, from Steam and keep a copy on this server; off keeps what is already stored",
        )
        .admin_only(),
    );
}

/// The configured patterns; `None` and unreadable settings leave nothing out.
pub fn load_matcher(settings: Option<&Arc<Settings>>) -> Matcher {
    let excluded = settings
        .and_then(|s| s.get::<Vec<String>>(EXCLUDED_PATTERNS_SETTING).ok())
        .unwrap_or_default();
    Matcher::new(&excluded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_secret_and_all_need_an_admin() {
        let mut registry = SettingsRegistry::new();
        register_settings(&mut registry);
        let built = registry.build().expect("valid definitions");
        assert!(built.iter().all(|d| !d.sensitive && d.admin_only));
    }
}
