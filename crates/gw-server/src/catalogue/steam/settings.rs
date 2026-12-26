//! The `steam.*` settings: the opt-in switches and the filters that narrow the shipped list of
//! dedicated servers.

use std::sync::Arc;

use serde_json::json;

use super::matcher::{DEFAULT_EXCLUDED_PATTERNS, DEFAULT_SERVER_PATTERNS, MatchRules};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting that turns the daily sync on.
pub const SYNC_ENABLED_SETTING: &str = "steam.sync_enabled";
/// Setting holding the phrases that mark a dedicated server app.
pub const SERVER_PATTERNS_SETTING: &str = "steam.server_name_patterns";
/// Setting holding the phrases that mark a build that is not the released game.
pub const EXCLUDED_PATTERNS_SETTING: &str = "steam.excluded_name_patterns";
/// Setting holding the [`FilterMode`].
pub const FILTER_MODE_SETTING: &str = "steam.filter_mode";

/// Setting that lets the server fetch the default game images from Steam.
pub const IMAGES_ENABLED_SETTING: &str = "steam.images_enabled";

/// How hard the sync checks a server app before it counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterMode {
    /// The server app must not be a demo, DLC, soundtrack or video to Steam.
    #[default]
    Strict,
    /// The type does not matter.
    Lenient,
}

impl FilterMode {
    /// Stored form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Lenient => "lenient",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Self {
        if text == Self::Lenient.as_str() {
            Self::Lenient
        } else {
            Self::Strict
        }
    }
}

/// Register the Steam settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            SYNC_ENABLED_SETTING,
            false,
            "Add the games with a dedicated server that this release knows, once a day (contacts Steam and a third-party SteamCMD mirror)",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            SERVER_PATTERNS_SETTING,
            SettingKind::List {
                max_items: 16,
                item_max_len: 64,
                check: None,
            },
            json!(DEFAULT_SERVER_PATTERNS),
            "The sync adds only listed servers whose name contains one of these phrases (case-insensitive)",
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
            json!(DEFAULT_EXCLUDED_PATTERNS),
            "Words that mark a beta, test, demo or tool build; the sync leaves out a server when only one of the names of server and game has such a word (case-insensitive)",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            FILTER_MODE_SETTING,
            SettingKind::Enum {
                values: &["strict", "lenient"],
            },
            json!(FilterMode::Strict.as_str()),
            "strict: leave out server apps that Steam lists as a demo, DLC, soundtrack or video; lenient: accept every type",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::boolean(
            IMAGES_ENABLED_SETTING,
            true,
            "Fetch the default images of games with a Steam app id from Steam and keep a copy on this server; off keeps the copies already stored",
        )
        .admin_only(),
    );
}

/// The filter settings as the sync reads them, falling back to the defaults.
#[derive(Debug, Clone, Default)]
pub struct SteamFilters {
    /// Phrases and excluded words.
    pub rules: MatchRules,
    /// How hard server apps are checked.
    pub mode: FilterMode,
}

impl SteamFilters {
    /// Read the settings; `None` yields the defaults.
    pub fn load(settings: Option<&Arc<Settings>>) -> Self {
        let Some(settings) = settings else {
            return Self::default();
        };
        let defaults = MatchRules::default();
        let rules = MatchRules::new(
            &settings
                .get::<Vec<String>>(SERVER_PATTERNS_SETTING)
                .unwrap_or(defaults.servers),
            &settings
                .get::<Vec<String>>(EXCLUDED_PATTERNS_SETTING)
                .unwrap_or(defaults.excluded),
        );
        let mode = settings
            .get::<String>(FILTER_MODE_SETTING)
            .map_or_else(|_| FilterMode::default(), |m| FilterMode::parse(&m));
        Self { rules, mode }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filters_have_defaults_and_nothing_is_secret() {
        let mut registry = SettingsRegistry::new();
        register_settings(&mut registry);
        let built = registry.build().expect("valid definitions");
        assert!(built.iter().all(|d| !d.sensitive && d.admin_only));
        let filters = SteamFilters::load(None);
        assert_eq!(filters.mode, FilterMode::Strict);
        assert_eq!(filters.rules, MatchRules::default());
    }
}
