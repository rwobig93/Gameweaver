//! Runtime settings: typed, validated values that administrators change while the server
//! runs, kept apart from the boot config in [`crate::config`].
//!
//! Features register [`SettingDef`]s in [`registry`] and read values through
//! [`Settings::get`], which serves an in-memory snapshot and never touches the database.
//! Writes are validated against the definition, stored in one transaction (sensitive values
//! sealed through the [`SecretStore`]), applied to the snapshot at once and announced on the
//! `settings` topic. Other server processes notice the changed rows by polling a cheap
//! change marker, so a change reaches every process within [`DEFAULT_POLL`].
//!
//! An environment variable `GW_SETTING__<GROUP>__<NAME>` forces a value: it wins over the
//! stored value and the API reports the setting as read-only.

pub mod builtin;
pub mod registry;
pub mod types;
pub mod ui;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use gw_db::repo::settings::{SettingRepo, SettingRow, SettingsStamp, SqlSettingRepo};
use gw_db::{Db, DbError};
use gw_protocol::browser::EventPayload;
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use types::{
    ENV_PREFIX, FromSetting, JsonCheck, KindView, SettingDef, SettingKind, StringCheck, TimeOfDay,
    env_name,
};

use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::crypto::{CryptoError, SecretBinding, SecretStore, SecretStoreError};
use crate::events::{EventBus, Topic};
use crate::rbac::catalog::Verb;

/// How often a server process checks for changes made by another process.
pub const DEFAULT_POLL: Duration = Duration::from_secs(2);
/// Most settings one request may change.
pub const MAX_CHANGES: usize = 64;
/// Settings that earlier releases had. A variable that still forces one is ignored with a
/// warning, so an upgrade does not stop the server.
const RETIRED: &[&str] = &["steam.web_api_key"];
/// Shown in place of a sensitive value that is set.
pub const MASK: &str = "********";

/// Failure of a settings operation.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// The key is not a registered setting.
    #[error("no setting named {0}")]
    Unknown(String),
    /// The setting holds a secret, which [`Settings::get_secret`] reads.
    #[error("setting {0} holds a secret")]
    Sensitive(String),
    /// The value has another type than asked for.
    #[error("setting {key} is not a {expected}")]
    Type {
        /// The setting.
        key: String,
        /// The type asked for.
        expected: &'static str,
    },
    /// Two definitions clash or one is malformed.
    #[error("invalid settings registry: {0}")]
    Registry(String),
    /// An environment variable that forces a setting is unusable.
    #[error("{name} {message}")]
    Env {
        /// The variable.
        name: String,
        /// What is wrong with it; never contains the value.
        message: String,
    },
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// A sensitive value could not be sealed or opened.
    #[error(transparent)]
    Secret(#[from] SecretStoreError),
    /// A sensitive value could not be sealed.
    #[error(transparent)]
    Seal(#[from] CryptoError),
}

/// Collects definitions before they are checked and frozen into a [`Registry`].
#[derive(Debug, Default)]
pub struct SettingsRegistry {
    defs: Vec<SettingDef>,
}

impl SettingsRegistry {
    /// No definitions.
    pub fn new() -> Self {
        Self::default()
    }

    /// The definitions of every feature of the server, see [`registry::register`].
    pub fn production() -> Self {
        let mut collected = Self::new();
        registry::register(&mut collected);
        collected
    }

    /// Add a definition; mistakes surface in [`SettingsRegistry::build`].
    pub fn add(&mut self, def: SettingDef) -> &mut Self {
        self.defs.push(def);
        self
    }

    /// Check the definitions and freeze them.
    ///
    /// Refuses malformed or repeated keys, defaults that their own kind rejects, sensitive
    /// settings that are not text, and `updates.*` settings that do not require
    /// `system.update`.
    pub fn build(self) -> Result<Registry, SettingsError> {
        let mut defs = self.defs;
        defs.sort_by_key(|def| def.key);
        let mut index = HashMap::new();
        for (position, def) in defs.iter().enumerate() {
            let fail = |why: &str| Err(SettingsError::Registry(format!("{}: {why}", def.key)));
            if !types::valid_key(def.key) {
                return fail("the key is malformed");
            }
            if index.insert(def.key, position).is_some() {
                return fail("the key is registered twice");
            }
            if let Err(reason) = def.kind.validate(&def.default) {
                return fail(&format!("the default {reason}"));
            }
            if def.sensitive && !matches!(def.kind, SettingKind::String { .. }) {
                return fail("only text settings can be sensitive");
            }
            if def.group() == "updates" && def.required_verb != Some(Verb::SystemUpdate) {
                return fail("every updates setting requires system.update");
            }
        }
        Ok(Registry { defs, index })
    }
}

/// The checked set of definitions.
#[derive(Debug)]
pub struct Registry {
    defs: Vec<SettingDef>,
    index: HashMap<&'static str, usize>,
}

impl Registry {
    /// The definition of `key`.
    pub fn get(&self, key: &str) -> Option<&SettingDef> {
        self.index.get(key).and_then(|i| self.defs.get(*i))
    }

    /// Every definition, ordered by key.
    pub fn iter(&self) -> impl Iterator<Item = &SettingDef> {
        self.defs.iter()
    }
}

/// Where a setting's current value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Nobody changed it.
    Default,
    /// An administrator set it.
    Stored,
    /// An environment variable forces it.
    Env,
}

#[derive(Debug, Default)]
struct Snapshot {
    values: HashMap<&'static str, Value>,
    secrets: HashMap<&'static str, SecretString>,
    stored: HashSet<&'static str>,
}

#[derive(Debug, Default)]
struct Loaded {
    snapshot: Arc<Snapshot>,
    stamp: Option<SettingsStamp>,
}

/// A setting with its current value, as the API shows it. A sensitive value is masked.
#[derive(Debug, Clone, Serialize, PartialEq, utoipa::ToSchema)]
pub struct SettingView {
    /// The key.
    pub key: &'static str,
    /// The group, the part of the key before the first dot.
    pub group: &'static str,
    /// One line for people.
    pub description: &'static str,
    /// What the setting accepts.
    pub kind: KindView,
    /// The current value, or [`MASK`] for a sensitive value that is set and `null` when it
    /// is not.
    #[schema(value_type = Object)]
    pub value: Value,
    /// The value while nobody changed it; `null` for sensitive settings.
    #[schema(value_type = Object)]
    pub default: Value,
    /// Where the current value comes from.
    pub source: Source,
    /// The value is a secret.
    pub sensitive: bool,
    /// A change takes effect after a restart.
    pub restart_required: bool,
    /// Writing needs this permission as well as `settings.manage`.
    #[schema(value_type = Option<String>)]
    pub required_verb: Option<Verb>,
    /// Only Admins may change it.
    pub admin_only: bool,
    /// The environment variable forcing the value, when one does.
    pub forced_by: Option<String>,
}

/// A validated change, ready for [`Settings::apply`].
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    key: &'static str,
    value: Option<Value>,
}

/// Why [`Settings::prepare`] refused a request, with the reason per key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejection {
    /// Values or keys are invalid.
    Invalid(BTreeMap<String, String>),
    /// Environment variables force the settings, so they cannot be changed.
    Forced(BTreeMap<String, String>),
}

/// What [`Settings::apply`] did to one setting.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    /// The setting.
    pub key: &'static str,
    /// The setting is sensitive; `before` and `after` are absent.
    pub sensitive: bool,
    /// Changes also notify the Admins.
    pub security_relevant: bool,
    /// The effective value before the change.
    pub before: Option<Value>,
    /// The effective value after the change.
    pub after: Option<Value>,
    /// The effective value differs; a request that changes nothing writes nothing.
    pub changed: bool,
}

/// The runtime settings of this server process.
pub struct Settings {
    registry: Registry,
    repo: SqlSettingRepo,
    db: Db,
    secrets: Arc<SecretStore>,
    events: Arc<EventBus>,
    forced: HashMap<&'static str, Value>,
    loaded: Arc<RwLock<Loaded>>,
}

/// One setting of a running server, read anew each time, for code that outlives a borrow of
/// [`Settings`] such as a transaction.
#[derive(Clone)]
pub struct LiveSetting {
    key: &'static str,
    loaded: Arc<RwLock<Loaded>>,
}

impl std::fmt::Debug for LiveSetting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LiveSetting").field(&self.key).finish()
    }
}

impl LiveSetting {
    /// The value now, or `None` when it is no `T`.
    pub fn get<T: FromSetting>(&self) -> Option<T> {
        let loaded = self.loaded.read().unwrap_or_else(PoisonError::into_inner);
        loaded
            .snapshot
            .values
            .get(self.key)
            .and_then(T::from_setting)
    }
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings").finish_non_exhaustive()
    }
}

fn binding(key: &str) -> SecretBinding<'_> {
    SecretBinding::new("settings", key, "secret_id")
}

impl Settings {
    /// Load the stored values of `registry` and apply the forcing variables in `env`.
    ///
    /// A variable `GW_SETTING__...` that names no setting or holds an invalid value is an
    /// error, so a typo does not silently leave a setting unforced. One that names a retired
    /// setting is ignored.
    pub async fn load(
        db: Db,
        secrets: Arc<SecretStore>,
        events: Arc<EventBus>,
        registry: Registry,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Arc<Self>, SettingsError> {
        let forced = Self::forced_from(&registry, env)?;
        let settings = Arc::new(Self {
            registry,
            repo: SqlSettingRepo::new(db.clone()),
            db,
            secrets,
            events,
            forced,
            loaded: Arc::new(RwLock::new(Loaded::default())),
        });
        settings.reload().await?;
        Ok(settings)
    }

    fn forced_from(
        registry: &Registry,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Result<HashMap<&'static str, Value>, SettingsError> {
        let mut forced = HashMap::new();
        for (name, raw) in env {
            let Some(key) = types::key_from_env_name(&name) else {
                continue;
            };
            if RETIRED.contains(&key.as_str()) {
                tracing::warn!(%name, "this setting no longer exists; remove the variable");
                continue;
            }
            let fail = |message: &str| SettingsError::Env {
                name: name.clone(),
                message: message.to_owned(),
            };
            let def = registry
                .get(&key)
                .ok_or_else(|| fail("does not name a runtime setting"))?;
            let value = def
                .kind
                .parse_env(&raw)
                .and_then(|value| def.kind.validate(&value))
                .map_err(|reason| {
                    // The value of a sensitive setting must not reach logs.
                    if def.sensitive {
                        fail("holds an invalid value")
                    } else {
                        fail(&format!("holds an invalid value: {reason}"))
                    }
                })?;
            forced.insert(def.key, value);
        }
        Ok(forced)
    }

    /// The registered definitions.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The definition of `key`.
    pub fn def(&self, key: &str) -> Option<&SettingDef> {
        self.registry.get(key)
    }

    fn snapshot(&self) -> Arc<Snapshot> {
        let loaded = self.loaded.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&loaded.snapshot)
    }

    /// The current value of `key` as `T`.
    ///
    /// Reads memory only. A registered key whose kind does not convert to `T` is a
    /// programming error that surfaces as [`SettingsError::Type`]; sensitive settings are
    /// read with [`Settings::get_secret`].
    pub fn get<T: FromSetting>(&self, key: &str) -> Result<T, SettingsError> {
        let def = self
            .registry
            .get(key)
            .ok_or_else(|| SettingsError::Unknown(key.to_owned()))?;
        if def.sensitive {
            return Err(SettingsError::Sensitive(key.to_owned()));
        }
        self.snapshot()
            .values
            .get(def.key)
            .and_then(T::from_setting)
            .ok_or_else(|| SettingsError::Type {
                key: key.to_owned(),
                expected: std::any::type_name::<T>(),
            })
    }

    /// A handle on `key` that always reads the current value; `None` for an unknown or a
    /// sensitive one.
    pub fn live(&self, key: &str) -> Option<LiveSetting> {
        let def = self.registry.get(key).filter(|def| !def.sensitive)?;
        Some(LiveSetting {
            key: def.key,
            loaded: Arc::clone(&self.loaded),
        })
    }

    /// The current value of the sensitive setting `key`, or `None` while it is unset.
    pub fn get_secret(&self, key: &str) -> Result<Option<SecretString>, SettingsError> {
        let def = self
            .registry
            .get(key)
            .ok_or_else(|| SettingsError::Unknown(key.to_owned()))?;
        if !def.sensitive {
            return Err(SettingsError::Type {
                key: key.to_owned(),
                expected: "sensitive setting",
            });
        }
        Ok(self
            .snapshot()
            .secrets
            .get(def.key)
            .map(|secret| SecretString::from(secret.expose_secret().to_owned())))
    }

    /// Every setting with its current value, ordered by key.
    pub fn views(&self) -> Vec<SettingView> {
        let snapshot = self.snapshot();
        self.registry
            .iter()
            .map(|def| {
                let forced = self.forced.contains_key(def.key);
                let source = if forced {
                    Source::Env
                } else if snapshot.stored.contains(def.key) {
                    Source::Stored
                } else {
                    Source::Default
                };
                let (value, default) = if def.sensitive {
                    let masked = if snapshot.secrets.contains_key(def.key) {
                        Value::String(MASK.to_owned())
                    } else {
                        Value::Null
                    };
                    (masked, Value::Null)
                } else {
                    (
                        snapshot
                            .values
                            .get(def.key)
                            .cloned()
                            .unwrap_or_else(|| def.default.clone()),
                        def.default.clone(),
                    )
                };
                SettingView {
                    key: def.key,
                    group: def.group(),
                    description: def.description,
                    kind: def.kind.view(),
                    value,
                    default,
                    source,
                    sensitive: def.sensitive,
                    restart_required: def.restart_required,
                    required_verb: def.required_verb,
                    admin_only: def.admin_only,
                    forced_by: forced.then(|| def.env_name()),
                }
            })
            .collect()
    }

    /// Whether an environment variable forces `key`.
    pub fn is_forced(&self, key: &str) -> bool {
        self.forced.contains_key(key)
    }

    /// Validate `changes` (a `null` resets the setting to its default) without storing
    /// anything.
    pub fn prepare(&self, changes: &BTreeMap<String, Value>) -> Result<Vec<Prepared>, Rejection> {
        let mut forced = BTreeMap::new();
        let mut invalid = BTreeMap::new();
        let mut prepared = Vec::with_capacity(changes.len());
        for (key, value) in changes {
            let Some(def) = self.registry.get(key) else {
                invalid.insert(key.clone(), "is not a runtime setting".to_owned());
                continue;
            };
            if self.forced.contains_key(def.key) {
                forced.insert(
                    key.clone(),
                    format!(
                        "is set by the environment variable {} and is read-only",
                        def.env_name()
                    ),
                );
                continue;
            }
            if value.is_null() {
                prepared.push(Prepared {
                    key: def.key,
                    value: None,
                });
                continue;
            }
            match def.kind.validate(value) {
                Ok(value) => prepared.push(Prepared {
                    key: def.key,
                    value: Some(value),
                }),
                Err(reason) => {
                    invalid.insert(key.clone(), reason);
                }
            }
        }
        if !forced.is_empty() {
            Err(Rejection::Forced(forced))
        } else if !invalid.is_empty() {
            Err(Rejection::Invalid(invalid))
        } else {
            Ok(prepared)
        }
    }

    /// Store `prepared` in one transaction: either every change is written or none.
    ///
    /// Applies the new values to this process at once and announces the changed keys on the
    /// `settings` topic. `by` is the account that made the change.
    pub async fn apply(
        &self,
        prepared: Vec<Prepared>,
        by: Option<&str>,
    ) -> Result<Vec<Applied>, SettingsError> {
        let mut work = Vec::with_capacity(prepared.len());
        for change in prepared {
            let def = self
                .registry
                .get(change.key)
                .ok_or_else(|| SettingsError::Unknown(change.key.to_owned()))?
                .clone();
            let sealed = match (&change.value, def.sensitive) {
                (Some(value), true) => {
                    let text = value.as_str().unwrap_or_default();
                    Some(self.secrets.seal_row(&binding(def.key), text)?)
                }
                _ => None,
            };
            work.push((def, change.value, sealed));
        }
        let (repo, store) = (self.repo.clone(), Arc::clone(&self.secrets));
        let (by, at) = (by.map(str::to_owned), timestamp(now()));
        let applied = self
            .db
            .tx(move |tx| {
                Box::pin(async move {
                    let mut out = Vec::with_capacity(work.len());
                    for (def, value, sealed) in work {
                        let existing = repo.get_in(tx, def.key).await?;
                        let before = existing
                            .as_ref()
                            .and_then(|row| row.value_json.as_deref())
                            .and_then(|json| serde_json::from_str::<Value>(json).ok())
                            .unwrap_or_else(|| def.default.clone());
                        let old_secret = existing.as_ref().and_then(|row| row.secret_id.clone());
                        let after = value.clone().unwrap_or_else(|| def.default.clone());
                        let changed = if def.sensitive {
                            value.is_some() || old_secret.is_some()
                        } else {
                            after != before
                        };
                        if changed {
                            match (&value, sealed) {
                                (Some(_), Some(row)) => {
                                    store.insert_in(tx, &row).await?;
                                    repo.upsert_in(
                                        tx,
                                        &row_for(&def, None, Some(&row.id), by.as_deref(), &at),
                                    )
                                    .await?;
                                }
                                (Some(value), None) => {
                                    let json = value.to_string();
                                    repo.upsert_in(
                                        tx,
                                        &row_for(&def, Some(&json), None, by.as_deref(), &at),
                                    )
                                    .await?;
                                }
                                (None, _) => {
                                    repo.delete_in(tx, def.key).await?;
                                }
                            }
                            if let Some(id) = &old_secret {
                                store.delete_in(tx, id).await?;
                            }
                        }
                        out.push(Applied {
                            key: def.key,
                            sensitive: def.sensitive,
                            security_relevant: def.security_relevant(),
                            before: (!def.sensitive).then_some(before),
                            after: (!def.sensitive).then_some(after),
                            changed,
                        });
                    }
                    Ok(out)
                })
            })
            .await?;
        let changed: Vec<String> = applied
            .iter()
            .filter(|a| a.changed)
            .map(|a| a.key.to_owned())
            .collect();
        if !changed.is_empty() {
            if let Err(error) = self.reload().await {
                tracing::warn!(%error, "cannot refresh the settings after a change; the next poll retries");
            }
            if let Err(error) = self.events.publish(
                &Topic::settings(),
                EventPayload::SettingsChanged { keys: changed },
            ) {
                tracing::warn!(%error, "cannot publish a settings event");
            }
        }
        Ok(applied)
    }

    /// Rebuild the snapshot from the database.
    pub async fn reload(&self) -> Result<(), SettingsError> {
        // The marker is read first, so a write that lands during the load shows up as a
        // different marker at the next check and is loaded again.
        let stamp = self.repo.stamp().await?;
        let rows = self.repo.list().await?;
        let rows: HashMap<&str, &SettingRow> = rows.iter().map(|r| (r.key.as_str(), r)).collect();
        let mut snapshot = Snapshot::default();
        for def in self.registry.iter() {
            if let Some(value) = self.forced.get(def.key) {
                if def.sensitive {
                    let text = value.as_str().unwrap_or_default().to_owned();
                    snapshot.secrets.insert(def.key, SecretString::from(text));
                } else {
                    snapshot.values.insert(def.key, value.clone());
                }
                continue;
            }
            let row = rows.get(def.key).copied();
            if def.sensitive {
                if let Some(id) = row.and_then(|r| r.secret_id.as_deref()) {
                    match self.secrets.open(id, &binding(def.key)).await {
                        Ok(secret) => {
                            snapshot.secrets.insert(def.key, secret);
                            snapshot.stored.insert(def.key);
                        }
                        Err(error) => tracing::warn!(
                            key = def.key, %error,
                            "a sensitive setting cannot be opened and is treated as unset"
                        ),
                    }
                }
                continue;
            }
            let stored = row
                .and_then(|r| r.value_json.as_deref())
                .and_then(|json| serde_json::from_str::<Value>(json).ok())
                .and_then(|value| def.kind.validate(&value).ok());
            if let Some(value) = stored {
                snapshot.values.insert(def.key, value);
                snapshot.stored.insert(def.key);
            } else {
                if row.is_some() {
                    tracing::warn!(
                        key = def.key,
                        "the stored value is no longer valid; using the default"
                    );
                }
                snapshot.values.insert(def.key, def.default.clone());
            }
        }
        let mut loaded = self.loaded.write().unwrap_or_else(PoisonError::into_inner);
        *loaded = Loaded {
            snapshot: Arc::new(snapshot),
            stamp: Some(stamp),
        };
        Ok(())
    }

    /// Reload when another process changed the stored settings.
    pub async fn reload_if_changed(&self) -> Result<bool, SettingsError> {
        let stamp = self.repo.stamp().await?;
        let known = self
            .loaded
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .stamp;
        if known == Some(stamp) {
            return Ok(false);
        }
        self.reload().await?;
        Ok(true)
    }

    /// Keep the snapshot current until `cancel` fires: reload when a `settings` event
    /// arrives on the bus and check for changes by other processes every `poll`.
    pub fn spawn_refresher(
        self: &Arc<Self>,
        cancel: CancellationToken,
        poll: Duration,
    ) -> JoinHandle<()> {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut feed = this
                .events
                .subscribe(&Topic::settings(), None)
                .ok()
                .map(|s| s.events);
            let mut ticker = tokio::time::interval(poll.max(Duration::from_millis(10)));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let wake = tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = ticker.tick() => true,
                    event = async {
                        match feed.as_mut() {
                            Some(feed) => feed.recv().await,
                            None => std::future::pending().await,
                        }
                    } => match event {
                        Err(RecvError::Closed) => {
                            feed = None;
                            false
                        }
                        Ok(_) | Err(RecvError::Lagged(_)) => true,
                    },
                };
                if wake && let Err(error) = this.reload_if_changed().await {
                    tracing::warn!(%error, "cannot refresh the settings");
                }
            }
        })
    }
}

fn row_for(
    def: &SettingDef,
    json: Option<&str>,
    secret: Option<&str>,
    by: Option<&str>,
    at: &str,
) -> SettingRow {
    SettingRow {
        key: def.key.to_owned(),
        value_json: json.map(str::to_owned),
        secret_id: secret.map(str::to_owned),
        version: 1,
        updated_by: by.map(str::to_owned),
        updated_at: at.to_owned(),
    }
}

/// Load the settings of `state`, attach them and start refreshing them.
///
/// Environment variables `GW_SETTING__...` force values. Await the returned handle after
/// the shutdown token fired and before closing the database.
pub async fn start(state: AppState) -> Result<(AppState, JoinHandle<()>), SettingsError> {
    let (Some(db), Some(secrets)) = (state.db.clone(), state.secrets.clone()) else {
        return Err(SettingsError::Registry(
            "the database and the secret store must be attached first".into(),
        ));
    };
    let registry = SettingsRegistry::production().build()?;
    let settings = Settings::load(
        db,
        secrets,
        Arc::clone(&state.events),
        registry,
        std::env::vars(),
    )
    .await?;
    let refresher = settings.spawn_refresher(state.shutdown.clone(), DEFAULT_POLL);
    Ok((state.with_settings(settings), refresher))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_production_registry_is_valid_and_has_no_boot_only_keys() {
        let registry = SettingsRegistry::production().build().unwrap();
        for key in [
            "auth.registration_enabled",
            "net.allowed_private_hosts",
            "auth.stepup.updates",
            "auth.stepup.users_roles",
            "auth.stepup.tokens",
            "auth.stepup.secrets",
            "auth.stepup.hosts",
        ] {
            assert!(registry.get(key).is_some(), "{key}");
        }
        assert!(registry.get("updates.pg_bin_dir").is_none());
        for def in registry
            .iter()
            .filter(|d| d.key.starts_with("auth.stepup."))
        {
            assert_eq!(def.default, Value::Bool(true), "{}", def.key);
            assert!(def.admin_only, "{}", def.key);
        }
    }

    #[test]
    fn registration_mistakes_are_refused() {
        let build = |defs: Vec<SettingDef>| {
            let mut r = SettingsRegistry::new();
            for def in defs {
                r.add(def);
            }
            r.build().map(|_| ()).unwrap_err().to_string()
        };
        let flag = |key| SettingDef::boolean(key, false, "x");
        assert!(build(vec![flag("a.b"), flag("a.b")]).contains("twice"));
        assert!(build(vec![flag("Bad")]).contains("malformed"));
        assert!(
            build(vec![SettingDef::new(
                "a.b",
                SettingKind::Int { min: 1, max: 2 },
                Value::from(5),
                "x"
            )])
            .contains("default")
        );
        assert!(build(vec![flag("a.b").sensitive()]).contains("sensitive"));
        assert!(build(vec![flag("updates.check")]).contains("system.update"));
        let ok = flag("updates.check").requires(Verb::SystemUpdate);
        assert_eq!(SettingsRegistry::new().add(ok).defs.len(), 1);
    }
}
