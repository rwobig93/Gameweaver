//! Settings of the server core: self-registration, network allow lists and which sensitive
//! operations ask for a fresh second factor.

use serde_json::json;

use super::SettingsRegistry;
use super::types::{SettingDef, SettingKind};

/// Operations that can require a fresh second factor, as `auth.stepup.<name>`.
const STEP_UP: &[(&str, &str)] = &[
    (
        "auth.stepup.updates",
        "Ask for a fresh second factor before changing or applying server updates",
    ),
    (
        "auth.stepup.users_roles",
        "Ask for a fresh second factor before changing accounts, roles and grants",
    ),
    (
        "auth.stepup.tokens",
        "Ask for a fresh second factor before creating or revoking API tokens",
    ),
    (
        "auth.stepup.secrets",
        "Ask for a fresh second factor before revealing or replacing stored secrets",
    ),
    (
        "auth.stepup.hosts",
        "Ask for a fresh second factor before enrolling or removing hosts",
    ),
];

/// A host name, address or CIDR range: letters, digits and the punctuation they use.
fn host_entry(entry: &str) -> Result<(), String> {
    if entry.is_empty() {
        return Err("must not be empty".to_owned());
    }
    let allowed = |c: char| c.is_ascii_alphanumeric() || ".-:/_*[]%".contains(c);
    if entry.chars().all(allowed) {
        Ok(())
    } else {
        Err("must be a host name, address or address range".to_owned())
    }
}

/// Add the core settings.
pub fn register(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::boolean(
            "auth.registration_enabled",
            false,
            "Let people create their own accounts from the sign-in page; needs verified email",
        )
        .admin_only(),
    );
    registry.add(SettingDef::new(
        "net.allowed_private_hosts",
        SettingKind::List {
            max_items: 256,
            item_max_len: 255,
            check: Some(host_entry),
        },
        json!([]),
        "Private or loopback hosts the server may contact on behalf of users, such as an internal image host",
    ));
    for (key, description) in STEP_UP {
        registry.add(SettingDef::boolean(key, true, description).admin_only());
    }
}
