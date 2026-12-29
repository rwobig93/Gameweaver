//! Where hosts get Woven updates: the version bundled with this server (`server`, the
//! default) or the latest release from the verified update manifest (`release`), and the
//! opt-in release fallback when the bundle cannot be used.
//!
//! [`SourceTargets`] replaces the default update-target provider. It never fetches anything:
//! `release` and the fallback read only the manifest cache of the update check (which exists
//! only while `updates.check_enabled` is on), re-verified for display. That manifest can come
//! from the check's default or fallback address; the package then downloads from the host the
//! same manifest names. With the release fallback off
//! an unusable bundle never makes the server contact the release host, and an unusable
//! release never offers the bundle.

use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use gw_protocol::inventory::InstallKind;
use gw_update::{Component, Manifest, Purpose, Target};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::bundle::{BundleStatus, BundledWoven};
use super::hub::semver_cmp;
use super::update_target::{UpdateQuery, UpdateState, UpdateStatus, UpdateTargets};
use crate::rbac::catalog::Verb;
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};
use crate::updates::check::CheckCache;
use crate::updates::helper_status;

/// Setting: where hosts get Woven updates.
pub const WOVEN_SOURCE: &str = "updates.woven_source";
/// Setting: offer the latest release when the bundled Woven cannot be used.
pub const WOVEN_RELEASE_FALLBACK: &str = "updates.woven_release_fallback";

/// Source: the Woven version bundled with this server.
pub const SERVER: &str = "server";
/// Source: the latest release from the update manifest.
pub const RELEASE: &str = "release";

/// Reasons of an `unavailable` target.
pub mod reasons {
    /// The host's Woven was not installed by an installer.
    pub const UNMANAGED_INSTALL: &str = "unmanaged_install";
    /// The host reported no usable version.
    pub const UNKNOWN_VERSION: &str = "unknown_version";
    /// No bundle is installed with the server.
    pub const BUNDLE_MISSING: &str = "bundle_missing";
    /// The bundle failed verification.
    pub const BUNDLE_INVALID: &str = "bundle_invalid";
    /// The bundle is still being verified after start-up.
    pub const BUNDLE_VERIFYING: &str = "bundle_verifying";
    /// The source has no artifact for the host's install kind and target.
    pub const NO_ARTIFACT: &str = "no_artifact";
    /// `updates.check_enabled` is off.
    pub const CHECK_DISABLED: &str = "check_disabled";
    /// The update check has no verified manifest.
    pub const NO_MANIFEST: &str = "no_manifest";
}

/// How often the cached release manifest is re-read.
const RELEASE_REFRESH: Duration = Duration::from_secs(60);

/// The Woven update settings. Both need `system.update`; writes also pass step-up for
/// `auth.stepup.updates` and are audited by the settings API.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            WOVEN_SOURCE,
            SettingKind::Enum {
                values: &[SERVER, RELEASE],
            },
            json!(SERVER),
            "Where hosts get Woven updates: the version bundled with this server, or the latest release from the update manifest",
        )
        .requires(Verb::SystemUpdate),
    );
    registry.add(
        SettingDef::boolean(
            WOVEN_RELEASE_FALLBACK,
            false,
            "When the Woven bundled with this server cannot be used for a host, offer the latest Woven release instead (needs the update check). The release can be newer than this server. No effect when the source is the latest release",
        )
        .requires(Verb::SystemUpdate),
    );
}

/// The value of `updates.woven_source` in `settings`: `release`, or `server` for anything else.
pub fn configured_source(settings: Option<&Settings>) -> &'static str {
    match settings
        .and_then(|s| s.get::<String>(WOVEN_SOURCE).ok())
        .as_deref()
    {
        Some(RELEASE) => RELEASE,
        _ => SERVER,
    }
}

/// The update-target provider honoring `updates.woven_source` and the release fallback.
#[derive(Debug)]
pub struct SourceTargets {
    bundle: Arc<BundledWoven>,
    settings: Option<Arc<Settings>>,
    cache_path: PathBuf,
    status_file: PathBuf,
    release: RwLock<Option<Arc<Manifest>>>,
}

impl SourceTargets {
    /// A provider over `bundle`, reading the update check cache at `cache_path` and the
    /// helper's published status (for revoked keys) at `status_file`.
    pub fn new(
        bundle: Arc<BundledWoven>,
        settings: Option<Arc<Settings>>,
        cache_path: PathBuf,
        status_file: PathBuf,
    ) -> Self {
        Self {
            bundle,
            settings,
            cache_path,
            status_file,
            release: RwLock::new(None),
        }
    }

    /// The configured source: `server` or `release`.
    pub fn source(&self) -> &'static str {
        configured_source(self.settings.as_deref())
    }

    /// Whether the release fallback is on.
    pub fn fallback_enabled(&self) -> bool {
        self.setting::<bool>(WOVEN_RELEASE_FALLBACK)
            .unwrap_or(false)
    }

    fn check_enabled(&self) -> bool {
        self.setting::<bool>(crate::updates::CHECK_ENABLED)
            .unwrap_or(true)
    }

    fn setting<T: crate::settings::FromSetting>(&self, key: &str) -> Option<T> {
        self.settings.as_ref().and_then(|s| s.get::<T>(key).ok())
    }

    /// Re-read the update check's cached manifest, verified for display (an embedded key that
    /// is not revoked, a `release` manifest); never fetches.
    pub async fn refresh_release(&self) {
        let (cache, status_file) = (self.cache_path.clone(), self.status_file.clone());
        let manifest = tokio::task::spawn_blocking(move || {
            let cache = CheckCache::load(&cache);
            let (manifest, signature) = (cache.manifest?, cache.signature?);
            let trust = helper_status::trust(helper_status::read_or_log(&status_file).as_ref());
            match gw_update::verify_for_display(
                manifest.as_bytes(),
                signature.as_bytes(),
                &trust,
                Purpose::WovenUpdate,
            ) {
                Ok(verified) if verified.get().scope() == gw_update::Scope::Release => {
                    Some(Arc::new(verified.into_inner()))
                }
                Ok(_) => None,
                Err(error) => {
                    tracing::warn!(%error, "the cached update manifest is refused for Woven updates");
                    None
                }
            }
        })
        .await
        .ok()
        .flatten();
        *self.release.write().unwrap_or_else(PoisonError::into_inner) = manifest;
    }

    /// Re-read the cached manifest every minute until `shutdown`.
    pub async fn refresh_loop(&self, shutdown: CancellationToken) {
        let mut tick = tokio::time::interval(RELEASE_REFRESH);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                _ = tick.tick() => self.refresh_release().await,
            }
        }
    }

    fn release_manifest(&self) -> Option<Arc<Manifest>> {
        self.release
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn server_status(&self, query: &UpdateQuery<'_>) -> UpdateStatus {
        if query.install_kind == InstallKind::Unmanaged {
            return unavailable(SERVER, reasons::UNMANAGED_INSTALL);
        }
        let target = self.bundle.expected_version().to_string();
        let Some(order) = semver_cmp(query.woven_version, &target) else {
            return unavailable(SERVER, reasons::UNKNOWN_VERSION);
        };
        let notes = self.bundle.verified().and_then(|b| b.notes_url.clone());
        if order != Ordering::Less {
            return compared(SERVER, order, &target, notes, query);
        }
        let bundle = match self.bundle.status() {
            BundleStatus::Verified(bundle) => bundle,
            BundleStatus::Verifying => return unavailable(SERVER, reasons::BUNDLE_VERIFYING),
            BundleStatus::Missing { .. } => return unavailable(SERVER, reasons::BUNDLE_MISSING),
            BundleStatus::Invalid { .. } => return unavailable(SERVER, reasons::BUNDLE_INVALID),
        };
        match woven_key(query) {
            Some(key) if bundle.entries.contains_key(&key) => {
                compared(SERVER, order, &target, notes, query)
            }
            _ => unavailable(SERVER, reasons::NO_ARTIFACT),
        }
    }

    fn release_status(&self, query: &UpdateQuery<'_>) -> UpdateStatus {
        if !self.check_enabled() {
            return unavailable(RELEASE, reasons::CHECK_DISABLED);
        }
        if query.install_kind == InstallKind::Unmanaged {
            return unavailable(RELEASE, reasons::UNMANAGED_INSTALL);
        }
        let Some(manifest) = self.release_manifest() else {
            return unavailable(RELEASE, reasons::NO_MANIFEST);
        };
        let target = manifest.version().to_string();
        let Some(order) = semver_cmp(query.woven_version, &target) else {
            return unavailable(RELEASE, reasons::UNKNOWN_VERSION);
        };
        let notes = manifest.notes_url().map(str::to_owned);
        if order != Ordering::Less {
            return compared(RELEASE, order, &target, notes, query);
        }
        match woven_key(query) {
            Some(gw_update::ArtifactKey::Package {
                kind, target: t, ..
            }) if manifest.artifact_for(Component::Woven, kind, t).is_some() => {
                compared(RELEASE, order, &target, notes, query)
            }
            _ => unavailable(RELEASE, reasons::NO_ARTIFACT),
        }
    }
}

impl UpdateTargets for SourceTargets {
    fn status(&self, query: &UpdateQuery<'_>) -> UpdateStatus {
        if self.source() == RELEASE {
            return self.release_status(query);
        }
        let primary = self.server_status(query);
        let falls_back = primary.state == UpdateState::Unavailable
            && matches!(
                primary.reason.as_deref(),
                Some(reasons::BUNDLE_MISSING | reasons::BUNDLE_INVALID | reasons::NO_ARTIFACT)
            );
        if !falls_back || !self.fallback_enabled() {
            return primary;
        }
        let release = self.release_status(query);
        if release.state != UpdateState::Available {
            return primary;
        }
        let reason = primary.reason.clone().unwrap_or_default();
        self.bundle.note_fallback(&reason);
        UpdateStatus {
            fallback: true,
            fallback_reason: Some(reason),
            ..release
        }
    }
}

/// The bundle key of the host's Woven artifact, when its kind and target are release ones.
pub(crate) fn woven_key(query: &UpdateQuery<'_>) -> Option<gw_update::ArtifactKey> {
    let kind = gw_update::InstallKind::parse(query.install_kind.as_str())?;
    let target = Target::from_triple(query.target)?;
    Some(gw_update::ArtifactKey::Package {
        component: Component::Woven,
        kind,
        target,
    })
}

fn compared(
    source: &str,
    order: Ordering,
    target: &str,
    notes_url: Option<String>,
    query: &UpdateQuery<'_>,
) -> UpdateStatus {
    let state = match order {
        Ordering::Less => UpdateState::Available,
        Ordering::Equal => UpdateState::UpToDate,
        Ordering::Greater => UpdateState::NewerThanTarget,
    };
    let previously_failed = query
        .failed_versions
        .iter()
        .any(|v| semver_cmp(v, target) == Some(Ordering::Equal));
    UpdateStatus {
        state,
        version: Some(target.to_owned()),
        source: Some(source.to_owned()),
        reason: None,
        previously_failed,
        fallback: false,
        fallback_reason: None,
        notes_url,
    }
}

fn unavailable(source: &str, reason: &str) -> UpdateStatus {
    UpdateStatus {
        state: UpdateState::Unavailable,
        version: None,
        source: Some(source.to_owned()),
        reason: Some(reason.to_owned()),
        previously_failed: false,
        fallback: false,
        fallback_reason: None,
        notes_url: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_settings_require_system_update_and_the_bundle_dir_is_not_one() {
        let mut registry = SettingsRegistry::new();
        register_settings(&mut registry);
        let built = registry.build().unwrap();
        for key in [WOVEN_SOURCE, WOVEN_RELEASE_FALLBACK] {
            let def = built.get(key).unwrap();
            assert_eq!(def.required_verb, Some(Verb::SystemUpdate), "{key}");
        }
        assert!(built.get("updates.woven_bundle_dir").is_none());
        assert_eq!(
            built.get(WOVEN_SOURCE).unwrap().default,
            json!(SERVER),
            "hosts follow the server's own version by default"
        );
        assert_eq!(
            built.get(WOVEN_RELEASE_FALLBACK).unwrap().default,
            json!(false)
        );
    }
}
