//! Every setting the server knows. Append-only: a feature that adds settings defines them in
//! its own module and adds one line to [`register`]; neighbouring lines stay as they are.
//!
//! A key that is not registered here is not a runtime setting. Values needed before the
//! database is open, such as addresses and key locations, belong to the boot config in
//! [`crate::config`], not here.

use super::SettingsRegistry;

/// Register the definitions of every feature. One line per feature.
pub fn register(registry: &mut SettingsRegistry) {
    super::builtin::register(registry);
    super::ui::register(registry);
    crate::email::settings::register(registry);
    crate::auth::oidc::register_settings(registry);
    crate::woven::telemetry::register_settings(registry);
    crate::woven::commands::register_settings(registry);
    crate::catalogue::register_settings(registry);
    crate::catalogue::profiles::register_settings(registry);
    crate::catalogue::steam::register_settings(registry);
    crate::servers::ports::register_settings(registry);
    crate::servers::metrics::register_settings(registry);
    crate::currency::register_settings(registry);
    crate::users::avatar::register_settings(registry);
    crate::hosts::allotment::register_settings(registry);
    crate::http::ipfilter::register_settings(registry);
    crate::updates::register_settings(registry);
    crate::woven::update_source::register_settings(registry);
    crate::woven::auto_rollout::register_settings(registry);
}
