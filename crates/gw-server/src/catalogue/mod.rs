//! The game catalogue: games, how their versions are found, and the rules for what they store.
//!
//! Module list is append-only: a feature adds one `pub mod` line.

pub mod builtin;
pub mod discovery;
pub mod export;
pub mod games;
pub mod legacy_import;
pub mod manual;
pub mod portable;
pub mod profiles;
pub mod source;
pub mod steam;
pub mod upstream_job;

use serde_json::json;

use crate::settings::{SettingDef, SettingKind, SettingsRegistry};

/// Setting holding the hosts catalogue images may be loaded from.
pub const IMAGE_HOSTS_SETTING: &str = "ui.allowed_image_hosts";

/// Steam CDN hosts, the default of [`IMAGE_HOSTS_SETTING`].
pub const DEFAULT_IMAGE_HOSTS: &[&str] = &[
    "cdn.cloudflare.steamstatic.com",
    "shared.cloudflare.steamstatic.com",
    "cdn.akamai.steamstatic.com",
    "shared.akamai.steamstatic.com",
    "cdn.fastly.steamstatic.com",
    "shared.fastly.steamstatic.com",
];

/// Register the catalogue settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::new(
        IMAGE_HOSTS_SETTING,
        SettingKind::List {
            max_items: 32,
            item_max_len: 253,
            check: Some(games::check_image_host),
        },
        json!(DEFAULT_IMAGE_HOSTS),
        "Hosts game images may be loaded from (https only); also allowed by the content security policy",
    ));
    manual::register_settings(registry);
    export::register_settings(registry);
    upstream_job::register_settings(registry);
}
