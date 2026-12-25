//! The `steam.*` settings: the opt-in switch, the optional Web API key and the filters that
//! decide which Steam apps count as dedicated servers and base games.

use std::sync::Arc;

use secrecy::SecretString;
use serde_json::json;

use super::matcher::{DEFAULT_EXCLUDED_PATTERNS, DEFAULT_SERVER_PATTERNS, MatchRules};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting that turns the daily sync on.
pub const SYNC_ENABLED_SETTING: &str = "steam.sync_enabled";
/// Setting holding the Steam Web API key; optional, sensitive.
pub const WEB_API_KEY_SETTING: &str = "steam.web_api_key";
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
    /// The server app must be a Steam `Tool` app.
    #[default]
    Strict,
    /// A matching name is enough.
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
            "Sync games with a dedicated server from Steam once a day (contacts Steam and a third-party SteamCMD mirror)",
        )
        .admin_only(),
    );
    registry.add(
        SettingDef::new(
            WEB_API_KEY_SETTING,
            SettingKind::String {
                max_len: 128,
                check: None,
            },
            json!(""),
            "Optional Steam Web API key; with it the sync reads Steam's list of games instead of testing every app, and it is the fallback when the keyless app list is gone",
        )
        .sensitive()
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
            "Steam apps whose name contains one of these phrases count as dedicated servers (case-insensitive)",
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
            "Words that mark a beta, test, demo or tool build; apps carrying them are never paired (case-insensitive)",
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
            "strict: a server app must be a Steam tool app; lenient: a matching name is enough",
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
    /// The Web API key, when one is set.
    pub api_key: Option<SecretString>,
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
        let api_key = settings
            .get_secret(WEB_API_KEY_SETTING)
            .ok()
            .flatten()
            .filter(|k| !secrecy::ExposeSecret::expose_secret(k).trim().is_empty());
        Self {
            rules,
            mode,
            api_key,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_web_api_key_is_sensitive_and_the_filters_have_defaults() {
        let mut registry = SettingsRegistry::new();
        register_settings(&mut registry);
        let built = registry.build().expect("valid definitions");
        assert!(built.get(WEB_API_KEY_SETTING).is_some_and(|d| d.sensitive));
        assert!(
            ![
                SERVER_PATTERNS_SETTING,
                EXCLUDED_PATTERNS_SETTING,
                FILTER_MODE_SETTING
            ]
            .iter()
            .any(|k| built.get(k).is_none_or(|d| d.sensitive))
        );
        let filters = SteamFilters::load(None);
        assert_eq!(filters.mode, FilterMode::Strict);
        assert!(filters.api_key.is_none());
        assert_eq!(filters.rules, MatchRules::default());
    }
}
