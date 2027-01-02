//! The game catalog: games, how their versions are found, and the rules for what they store.
//!
//! Module list is append-only: a feature adds one `pub mod` line.

pub mod add;
pub mod builtin;
pub mod checks;
pub mod collection;
pub mod details;
pub mod discovery;
pub mod entry;
pub mod export;
pub mod follow;
pub mod games;
pub mod images;
pub mod legacy_import;
pub mod link;
pub mod manual;
pub mod portable;
pub mod profiles;
pub mod rename;
pub mod repo_sync;
pub mod repository;
pub mod source;
pub mod steam;
pub mod systems;
pub mod upstream_job;

use serde_json::json;

use crate::settings::{SettingDef, SettingKind, SettingsRegistry};

/// Setting holding the hosts the images admins link to may be fetched from.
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

/// Register the catalog settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(SettingDef::new(
        IMAGE_HOSTS_SETTING,
        SettingKind::List {
            max_items: 32,
            item_max_len: 253,
            check: Some(games::check_image_host),
        },
        json!(DEFAULT_IMAGE_HOSTS),
        "Hosts the server may fetch the game images from that admins link to (https only); browsers load the server's own copy",
    ));
    manual::register_settings(registry);
    export::register_settings(registry);
    upstream_job::register_settings(registry);
    repo_sync::register_settings(registry);
    add::register_settings(registry);
    details::register_settings(registry);
}
