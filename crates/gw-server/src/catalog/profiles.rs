//! Profiles: the rules every profile write follows, the effective-config preview, the lookup
//! that makes profiles grantable entities, and the cleanup of unused shared profiles.
//!
//! A game's `default` profile holds a full definition; `shared` and `server` profiles hold
//! overlays on top of it. Every document is parsed and validated here before it is stored,
//! and the size limit `profiles.max_file_bytes` applies to the stored document and to the
//! content of raw file resources.
//!
//! The patches of an overlay that choose what runs on the host, which files it touches or what a
//! backup holds need `settings.manage`. Every route that stores an overlay calls
//! [`authorize_overlay`], and every route that gives one to a server, or takes one away,
//! [`authorize_assign`]. Removing a resource is open to every editor, unless the backup settings
//! in force name it: [`authorize_backup_content`].

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use axum::http::StatusCode;
use gw_db::repo::game_servers::{GameServerQuery, GameServerRepo, SqlGameServerRepo};
use gw_db::repo::grants::{GrantRepo, SqlGrantRepo};
use gw_db::repo::profiles::{KIND_SHARED, ProfileRepo, ProfileRow, SqlProfileRepo};
use gw_db::{Db, DbError};
use gw_gamedef::backup::BackupSpec;
use gw_gamedef::{
    AdminReason, ContentType, Definition, Issue, Layer, ProfileOverlay, Resolved, ValidationErrors,
    validate::{unfilled_items, unfilled_patches},
    validate_definition, validate_overlay,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::app::AppState;
use crate::error::ApiError;
use crate::jobs::clock::stamp;
use crate::jobs::{Job, JobContext, JobFuture, JobReport, Schedule, registry::JobDeps};
use crate::rbac::scope::{EntityLookup, LookupFuture};
use crate::rbac::{Authz, Scope, ScopeKind, Verb};
use crate::settings::{SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting holding the largest profile document, and the largest raw file resource, in bytes.
pub const MAX_FILE_BYTES_SETTING: &str = "profiles.max_file_bytes";
/// Default of [`MAX_FILE_BYTES_SETTING`]: 10 MiB.
pub const DEFAULT_MAX_FILE_BYTES: i64 = 10 * 1024 * 1024;
/// Setting that switches the cleanup of unused shared profiles on or off.
pub const AUTO_CLEANUP_SETTING: &str = "profiles.auto_cleanup";
/// Days a shared profile that allows auto-delete stays after its last change before the
/// cleanup job may remove it, if no server uses it.
pub const CLEANUP_AFTER_DAYS: i64 = 30;
/// Most profiles one cleanup run removes.
const CLEANUP_BATCH: u32 = 500;
/// Most validation issues quoted in an error message.
const ISSUES_SHOWN: usize = 10;

/// Register the profile settings.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            MAX_FILE_BYTES_SETTING,
            SettingKind::Int {
                min: 1024,
                max: 1 << 30,
            },
            json!(DEFAULT_MAX_FILE_BYTES),
            "Largest profile document and largest raw config file in a profile, in bytes; \
             also the largest request body of the profile create, update and preview requests",
        )
        .admin_only(),
    );
    registry.add(SettingDef::boolean(
        AUTO_CLEANUP_SETTING,
        true,
        "Delete shared profiles that allow it once no server uses them and they are 30 days old",
    ));
}

/// The kinds of profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileKind {
    /// A game's full definition; one per game.
    Default,
    /// An overlay servers can inherit from.
    Shared,
    /// An overlay that belongs to one server.
    Server,
}

impl ProfileKind {
    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Shared => "shared",
            Self::Server => "server",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Default, Self::Shared, Self::Server]
            .into_iter()
            .find(|k| k.as_str() == text)
    }
}

/// A validated document ready to store.
#[derive(Debug, Clone)]
pub struct Checked {
    /// The normalized JSON to store.
    pub json: String,
    /// Schema version of the document.
    pub schema_version: i64,
    /// What the writer should know about but that does not stop the write.
    pub warnings: Vec<Issue>,
}

/// A validated overlay ready to store, once [`authorize_overlay`] passed.
#[derive(Debug, Clone)]
pub struct CheckedOverlay {
    /// The overlay, marked with the lowest schema version that can express it.
    pub overlay: ProfileOverlay,
    /// The document to store.
    pub document: Checked,
}

/// Refuse the parts of an overlay that only an admin may write or remove. `reasons` comes from
/// [`ProfileOverlay::admin_changes`] or [`ProfileOverlay::admin_only_to_assign`].
pub fn check_admin_only(
    reasons: &[AdminReason],
    is_admin: impl FnOnce() -> bool,
) -> Result<(), ApiError> {
    if reasons.is_empty() || is_admin() {
        return Ok(());
    }
    Err(needs_settings(reasons))
}

fn needs_settings(parts: &[impl ToString]) -> ApiError {
    let mut shown: Vec<String> = parts
        .iter()
        .take(ISSUES_SHOWN)
        .map(ToString::to_string)
        .collect();
    if parts.len() > ISSUES_SHOWN {
        shown.push(format!("{} more", parts.len() - ISSUES_SHOWN));
    }
    ApiError::Forbidden(format!(
        "this part of a profile needs the `settings.manage` permission: {}",
        shown.join(", ")
    ))
}

/// Refuse a change that takes a resource away which the backup settings of a server name.
/// `before` and `after` come from [`ProfileLayers::missing_in_backup`].
pub fn authorize_backup_content(
    authz: &Authz,
    before: &[String],
    after: &[String],
) -> Result<(), ApiError> {
    let lost: Vec<String> = after
        .iter()
        .filter(|key| !before.contains(key))
        .map(|key| format!("removal of resource `{key}`, which the backup settings name"))
        .collect();
    if lost.is_empty() || holds_settings(authz) {
        return Ok(());
    }
    Err(needs_settings(&lost))
}

/// [`authorize_backup_content`] for storing `overlay` in `row`: for every server that uses the
/// profile, and for a shared one also on its own.
pub async fn authorize_profile_backups(
    db: &Db,
    authz: &Authz,
    game_default: &Definition,
    row: &ProfileRow,
    overlay: &ProfileOverlay,
) -> Result<(), ApiError> {
    if holds_settings(authz) {
        return Ok(());
    }
    let stored = stored_overlay(row)?;
    // The document of a layer before and after the change.
    let both = async |id: &str| -> Result<(ProfileOverlay, ProfileOverlay), ApiError> {
        if id == row.id {
            return Ok((stored.clone(), overlay.clone()));
        }
        let other = SqlProfileRepo::new(db.clone())
            .get(id)
            .await
            .map_err(ApiError::internal)?;
        let other = stored_overlay(&other)?;
        Ok((other.clone(), other))
    };
    let missing = |shared: Option<ProfileOverlay>, own: &ProfileOverlay| {
        ProfileLayers {
            game_default: game_default.clone(),
            shared,
        }
        .missing_in_backup(own)
    };
    if row.kind == KIND_SHARED {
        let own = ProfileOverlay::default();
        authorize_backup_content(
            authz,
            &missing(Some(stored.clone()), &own),
            &missing(Some(overlay.clone()), &own),
        )?;
    }
    let query = GameServerQuery {
        game_id: Some(row.game_id.clone()),
        ..GameServerQuery::all()
    };
    let servers = SqlGameServerRepo::new(db.clone())
        .list(&query)
        .await
        .map_err(ApiError::internal)?;
    for server in servers {
        let shared = server.shared_profile_id.as_deref();
        if server.override_profile_id != row.id && shared != Some(row.id.as_str()) {
            continue;
        }
        let own = both(&server.override_profile_id).await?;
        let shared = match shared {
            Some(id) => both(id)
                .await
                .map(|(before, after)| (Some(before), Some(after)))?,
            None => (None, None),
        };
        authorize_backup_content(
            authz,
            &missing(shared.0, &own.0),
            &missing(shared.1, &own.1),
        )?;
    }
    Ok(())
}

fn holds_settings(authz: &Authz) -> bool {
    authz.authorize(Verb::SettingsManage, None).is_ok()
}

/// Refuse to store `overlay` in place of `stored` when it changes a part only an admin may
/// change. What an admin wrote before may stay as it is, so every editor can still change the
/// rest of the profile.
pub fn authorize_overlay(
    authz: &Authz,
    overlay: &ProfileOverlay,
    stored: Option<&ProfileOverlay>,
) -> Result<(), ApiError> {
    check_admin_only(&overlay.admin_changes(stored), || holds_settings(authz))
}

/// Refuse to let a server inherit from `profile`, or to stop it, when the profile holds a part
/// only an admin may give to a server.
pub fn authorize_assign(authz: &Authz, profile: &ProfileRow) -> Result<(), ApiError> {
    check_admin_only(&stored_overlay(profile)?.admin_only_to_assign(), || {
        holds_settings(authz)
    })
}

/// The overlay of a stored `shared` or `server` profile. One that no longer parses is an
/// internal error: writes validate it.
pub fn stored_overlay(row: &ProfileRow) -> Result<ProfileOverlay, ApiError> {
    ProfileOverlay::from_json(&row.definition_json).map_err(|e| {
        ApiError::internal(anyhow::anyhow!(
            "stored {} profile {}: {e}",
            row.kind,
            row.id
        ))
    })
}

/// The answer to a write of the default profile of a linked game.
pub fn game_linked() -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: "game_linked",
        message: "the game follows a catalog, which writes its default profile; change the \
                  setting for one server, make a shared profile, or unlink the game first"
            .into(),
    }
}

/// The answer to a change of something else that belongs to the entry of a linked game.
pub fn entry_decides(what: &str) -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: "game_linked",
        message: format!("the game follows the catalog, which sets {what}; unlink the game first"),
    }
}

/// The size limit and the validation every profile write goes through.
#[derive(Debug, Clone, Copy)]
pub struct ProfileRules {
    max_bytes: usize,
}

fn too_large(what: &str, size: usize, limit: usize) -> ApiError {
    ApiError::Coded {
        status: StatusCode::PAYLOAD_TOO_LARGE,
        code: "payload_too_large",
        message: format!(
            "{what} is {size} bytes; the limit {MAX_FILE_BYTES_SETTING} is {limit} bytes"
        ),
    }
}

/// Refuse config items that would never be written.
fn check_filled(issues: Vec<Issue>) -> Result<(), ApiError> {
    if issues.is_empty() {
        Ok(())
    } else {
        Err(invalid(&ValidationErrors { issues }))
    }
}

fn invalid(errors: &ValidationErrors) -> ApiError {
    let shown: Vec<String> = errors
        .issues
        .iter()
        .take(ISSUES_SHOWN)
        .map(ToString::to_string)
        .collect();
    let more = errors.issues.len().saturating_sub(ISSUES_SHOWN);
    let tail = if more > 0 {
        format!("; and {more} more")
    } else {
        String::new()
    };
    ApiError::Validation(format!(
        "{} validation issue(s): {}{tail}",
        errors.issues.len(),
        shown.join("; ")
    ))
}

impl ProfileRules {
    /// Rules with the configured size limit.
    pub fn from_settings(settings: &Settings) -> Result<Self, ApiError> {
        let limit = settings
            .get::<i64>(MAX_FILE_BYTES_SETTING)
            .map_err(ApiError::internal)?;
        Ok(Self::with_limit(limit))
    }

    /// Rules with an explicit limit in bytes.
    pub fn with_limit(limit: i64) -> Self {
        Self {
            max_bytes: usize::try_from(limit).unwrap_or(usize::MAX),
        }
    }

    /// The limit in bytes.
    pub fn limit(&self) -> usize {
        self.max_bytes
    }

    fn text_of(self, what: &str, document: &Value) -> Result<String, ApiError> {
        let text = serde_json::to_string(document).map_err(ApiError::internal)?;
        if text.len() > self.max_bytes {
            return Err(too_large(what, text.len(), self.max_bytes));
        }
        Ok(text)
    }

    /// Fails with 413 when a raw file resource of `definition` holds more than the limit.
    /// Only items from layers other than the game default count when `skip_base` is set.
    fn check_raw(self, resolved: &Resolved, skip_base: bool) -> Result<(), ApiError> {
        for resource in &resolved.resources {
            if resource.content != ContentType::Raw {
                continue;
            }
            let size: usize = resource
                .items
                .iter()
                .filter(|i| !skip_base || i.provenance != Layer::GameDefault)
                .map(|i| i.item.value.as_str().len())
                .sum();
            if size > self.max_bytes {
                return Err(too_large(
                    &format!("raw file resource `{}`", resource.key),
                    size,
                    self.max_bytes,
                ));
            }
        }
        Ok(())
    }

    /// Parse and validate the full definition of a game default profile.
    pub fn check_default(&self, document: &Value) -> Result<Checked, ApiError> {
        let text = self.text_of("the profile", document)?;
        let definition =
            Definition::from_json(&text).map_err(|e| ApiError::Validation(e.to_string()))?;
        let validated = validate_definition(&definition).map_err(|e| invalid(&e))?;
        check_filled(unfilled_items(&definition))?;
        let resolved = gw_gamedef::resolve(&definition, None, &ProfileOverlay::default());
        self.check_raw(&resolved, false)?;
        Ok(Checked {
            json: serde_json::to_string(&definition).map_err(ApiError::internal)?,
            schema_version: i64::from(definition.schema_version),
            warnings: validated.warnings,
        })
    }

    /// Parse and validate an overlay, and the definition it resolves to on top of
    /// `game_default`.
    pub fn check_overlay(
        &self,
        game_default: &Definition,
        document: &Value,
    ) -> Result<CheckedOverlay, ApiError> {
        let overlay = self.parse_overlay(document)?;
        Self::check_items(&overlay)?;
        let resolved =
            gw_gamedef::resolve(game_default, Some(&overlay), &ProfileOverlay::default());
        let validated = validate_definition(&resolved.to_definition()).map_err(|e| invalid(&e))?;
        self.check_raw(&resolved, true)?;
        let document = Checked {
            json: serde_json::to_string(&overlay).map_err(ApiError::internal)?,
            schema_version: i64::from(overlay.schema_version),
            warnings: validated.warnings,
        };
        Ok(CheckedOverlay { overlay, document })
    }

    /// Refuse the items of an overlay that would never be written. Only for what somebody writes
    /// now: a stored overlay may have one from an earlier release, and the server says so.
    pub fn check_items(overlay: &ProfileOverlay) -> Result<(), ApiError> {
        check_filled(unfilled_patches(overlay))
    }

    /// Parse an overlay, validate it on its own and mark it with the schema version it needs.
    pub fn parse_overlay(&self, document: &Value) -> Result<ProfileOverlay, ApiError> {
        let text = self.text_of("the profile", document)?;
        let overlay =
            ProfileOverlay::from_json(&text).map_err(|e| ApiError::Validation(e.to_string()))?;
        validate_overlay(&overlay).map_err(|e| invalid(&e))?;
        Ok(overlay.normalized())
    }
}

/// The effective configuration of a server: the layers resolved, with where each value came
/// from, and the problems the resolved definition has.
///
/// Values are templates: placeholders such as `{{gw.password}}` stay as text, so no secret
/// value can appear.
#[derive(Debug, Clone, Serialize)]
pub struct EffectiveConfig {
    /// The resolved definition with provenance per resource, item, option and step.
    pub resolved: Resolved,
    /// Problems found in the overlays or the resolved definition; empty when it is valid. An
    /// issue blocks saves and installs.
    pub issues: Vec<Issue>,
    /// Config items that stand in each other's way or are never written; they block nothing.
    pub warnings: Vec<Issue>,
}

impl EffectiveConfig {
    /// Resolve `game_default`, then `shared`, then `server_override`, and validate the result.
    pub fn resolve(
        game_default: &Definition,
        shared: Option<&ProfileOverlay>,
        server_override: &ProfileOverlay,
    ) -> Self {
        let resolved = gw_gamedef::resolve(game_default, shared, server_override);
        let mut issues = Vec::new();
        for overlay in shared.into_iter().chain(Some(server_override)) {
            if let Err(e) = validate_overlay(overlay) {
                issues.extend(e.issues);
            }
        }
        let warnings = match validate_definition(&resolved.to_definition()) {
            Ok(validated) => validated.warnings,
            Err(e) => {
                issues.extend(e.issues);
                Vec::new()
            }
        };
        Self {
            resolved,
            issues,
            warnings,
        }
    }
}

/// The stored layers below a server's own override: the game default and the shared profile.
#[derive(Debug, Clone)]
pub struct ProfileLayers {
    /// The game's default definition.
    pub game_default: Definition,
    /// The shared profile the server inherits from.
    pub shared: Option<ProfileOverlay>,
}

impl ProfileLayers {
    /// Parse the stored documents of a game's default profile and an optional shared profile.
    /// A stored document that no longer parses is an internal error: writes validate it.
    pub fn parse(default: &ProfileRow, shared: Option<&ProfileRow>) -> Result<Self, ApiError> {
        Ok(Self {
            game_default: Definition::from_json(&default.definition_json)
                .map_err(|e| ApiError::internal(anyhow::anyhow!("stored default profile: {e}")))?,
            shared: shared.map(stored_overlay).transpose()?,
        })
    }

    /// The resources the backup settings of a server name and none of its layers has.
    pub fn missing_in_backup(&self, server_override: &ProfileOverlay) -> Vec<String> {
        BackupSpec::missing(&self.game_default, self.shared.as_ref(), server_override)
    }

    /// The effective configuration with `server_override` on top.
    pub fn effective(&self, server_override: &ProfileOverlay) -> EffectiveConfig {
        EffectiveConfig::resolve(&self.game_default, self.shared.as_ref(), server_override)
    }
}

/// Boxed future of a [`ProfileUsage`].
pub type UsageFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<String>, DbError>> + Send + 'a>>;

/// Tells which profiles servers reference. A profile in use cannot be deleted and is never
/// cleaned up.
pub trait ProfileUsage: Send + Sync + fmt::Debug {
    /// Ids of the profiles at least one server references.
    fn profile_ids_in_use(&self) -> UsageFuture<'_>;
}

static USAGE: RwLock<Vec<Arc<dyn ProfileUsage>>> = RwLock::new(Vec::new());

/// The registered [`ProfileUsage`] sources.
#[derive(Debug, Clone, Copy)]
pub struct ProfileUsages;

impl ProfileUsages {
    /// Add a source. The server feature registers one at startup.
    pub fn register(source: Arc<dyn ProfileUsage>) {
        USAGE
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(source);
    }

    /// Ids of the profiles in use according to any source.
    pub async fn in_use() -> Result<BTreeSet<String>, DbError> {
        let sources: Vec<Arc<dyn ProfileUsage>> =
            USAGE.read().unwrap_or_else(PoisonError::into_inner).clone();
        let mut ids = BTreeSet::new();
        for source in sources {
            ids.extend(source.profile_ids_in_use().await?);
        }
        Ok(ids)
    }
}

/// Finds profiles in the database, for grants and checks on profiles.
#[derive(Debug, Clone)]
pub struct ProfileLookup {
    db: Db,
}

impl ProfileLookup {
    /// Lookup over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

impl EntityLookup for ProfileLookup {
    fn find<'a>(&'a self, id: &'a str) -> LookupFuture<'a> {
        Box::pin(async move {
            match SqlProfileRepo::new(self.db.clone()).get(id).await {
                Ok(row) => Ok(Some(Scope::profile(row.id))),
                Err(DbError::NotFound) => Ok(None),
                Err(other) => Err(other),
            }
        })
    }
}

/// Make profiles grantable entities. Call once at startup, with the database attached.
pub fn register_lookup(state: &AppState, db: Db) {
    state
        .rbac
        .entities
        .register(ScopeKind::Profile, Arc::new(ProfileLookup::new(db)));
}

/// Deletes shared profiles that allow it once no server uses them and
/// [`CLEANUP_AFTER_DAYS`] passed since their last change.
pub struct ProfileCleanup {
    db: Db,
    settings: Option<Arc<Settings>>,
    schedule: Schedule,
}

impl ProfileCleanup {
    /// The job, running at the configured daily time.
    pub fn new(deps: &JobDeps) -> Self {
        Self {
            db: deps.db.clone(),
            settings: deps.settings.clone(),
            schedule: deps.daily.clone(),
        }
    }

    fn enabled(&self) -> bool {
        self.settings
            .as_ref()
            .and_then(|s| s.get::<bool>(AUTO_CLEANUP_SETTING).ok())
            .unwrap_or(true)
    }
}

impl Job for ProfileCleanup {
    fn name(&self) -> &'static str {
        "profiles.cleanup"
    }

    fn description(&self) -> &'static str {
        "Delete unused shared profiles that allow auto-delete and are 30 days old"
    }

    fn schedule(&self) -> Schedule {
        self.schedule.clone()
    }

    fn run<'a>(&'a self, ctx: &'a JobContext) -> JobFuture<'a> {
        Box::pin(async move {
            if !self.enabled() {
                return Ok(JobReport::new(format!("{AUTO_CLEANUP_SETTING} is off")));
            }
            let age = jiff::SignedDuration::from_hours(24 * CLEANUP_AFTER_DAYS);
            let cutoff = stamp(ctx.clock.now().checked_sub(age)?);
            let repo = SqlProfileRepo::new(self.db.clone());
            let candidates = repo.stale_auto_delete(&cutoff, CLEANUP_BATCH).await?;
            let in_use = ProfileUsages::in_use().await?;
            let mut removed = 0_u32;
            for id in candidates.into_iter().filter(|id| !in_use.contains(id)) {
                if ctx.cancel.is_cancelled() {
                    break;
                }
                let (profiles, grants, scoped) =
                    (repo.clone(), SqlGrantRepo::new(self.db.clone()), id.clone());
                let done = self
                    .db
                    .tx(move |tx| {
                        Box::pin(async move {
                            grants
                                .delete_scope_in(tx, ScopeKind::Profile.as_str(), &scoped)
                                .await?;
                            profiles.delete_in(tx, &scoped).await
                        })
                    })
                    .await;
                match done {
                    Ok(()) => removed += 1,
                    // Removed by someone else since the list was read.
                    Err(DbError::NotFound) => {}
                    Err(other) => return Err(other.into()),
                }
            }
            Ok(JobReport::new(format!(
                "{removed} unused shared profiles removed"
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_doc() -> Value {
        json!({
            "schema_version": 1,
            "resources": [{
                "key": "notes", "kind": "config_file", "content": "raw",
                "path_linux": "notes.txt",
                "items": [{ "key": "line", "value": "line" }]
            }]
        })
    }

    #[test]
    fn kinds_round_trip() {
        for kind in [
            ProfileKind::Default,
            ProfileKind::Shared,
            ProfileKind::Server,
        ] {
            assert_eq!(ProfileKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ProfileKind::parse("other"), None);
    }

    #[test]
    fn an_oversize_raw_file_is_refused_with_the_limit() {
        let rules = ProfileRules::with_limit(1024);
        assert!(rules.check_default(&default_doc()).is_ok());
        let mut big = default_doc();
        big["resources"][0]["items"] = json!([
            { "key": "a", "value": "x".repeat(600) },
            { "key": "b", "value": "y".repeat(600) },
        ]);
        let Err(ApiError::Coded {
            status, message, ..
        }) = rules.check_default(&big)
        else {
            panic!("expected a 413");
        };
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(message.contains("1024"), "{message}");
    }

    #[test]
    fn a_default_document_is_not_an_overlay() {
        let rules = ProfileRules::with_limit(1 << 20);
        let definition = Definition::from_json(&default_doc().to_string())
            .unwrap_or_else(|_| Definition::empty());
        assert!(
            rules
                .check_overlay(&definition, &json!({ "schema_version": 1 }))
                .is_ok()
        );
        assert!(matches!(
            rules.check_overlay(&definition, &json!({ "schema_version": 1, "stop": {} })),
            Err(ApiError::Validation(_))
        ));
    }
}
