//! The profile a start brings: the game definition, the configuration files and the launch
//! values, applied together or not at all.
//!
//! A step that fails puts everything back, so the server still starts the way it did before. A
//! crash of Woven in between is different: what was meant to apply is kept sealed until all of
//! it is in place, and the next start of the server finishes it first. Until then the files are
//! a mix that nothing puts back, so no failure on the way forgets the profile.

use std::path::PathBuf;
use std::sync::Arc;

use gw_common::paths::Confined;
use gw_gamedef::Definition;
use gw_protocol::command::StartProfile;
use zeroize::Zeroizing;

use super::config_apply::{ConfigApply, aggregate_hash};
use crate::exec::CommandError;
use crate::install::requirements::{CommandJavaProbe, JavaProbe, check_java};
use crate::runtime::launch_values::{LaunchValueStore, StoredValues};
use crate::state::{ServerRecord, StateError, StateStore, start_profile_name, unix_now};

/// Failure codes of a start with a profile.
pub mod codes {
    /// The profile was not applied and the host still has the previous one, whole.
    pub const NOT_APPLIED: &str = "profile_not_applied";
    /// A part of the profile is in place and the next start has to finish it.
    pub const INCOMPLETE: &str = "profile_incomplete";
}

fn not_applied(reason: &str) -> CommandError {
    CommandError::new(
        codes::NOT_APPLIED,
        format!("the new profile was not applied and the server keeps the previous one: {reason}"),
    )
}

fn incomplete(reason: &str) -> CommandError {
    CommandError::new(
        codes::INCOMPLETE,
        format!("the new profile is applied only in part; start the server again: {reason}"),
    )
}

/// Applies the profiles that starts bring.
#[derive(Clone)]
pub struct StartProfiles {
    state: StateStore,
    config: ConfigApply,
    java: Option<PathBuf>,
    probe: Arc<dyn JavaProbe>,
}

impl std::fmt::Debug for StartProfiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartProfiles").finish_non_exhaustive()
    }
}

impl StartProfiles {
    /// Applies profiles to the servers in `state`; written files go to the game account.
    pub fn new(state: &StateStore) -> Self {
        Self {
            state: state.clone(),
            config: ConfigApply::for_games(),
            java: None,
            probe: Arc::new(CommandJavaProbe),
        }
    }

    /// Check a changed Java requirement against `java`, the configured interpreter.
    #[must_use]
    pub fn with_java(mut self, java: Option<PathBuf>) -> Self {
        self.java = java;
        self
    }

    /// The game definition of `profile`; `None` when it cannot be read, which [`Self::apply`]
    /// refuses with the reason.
    pub fn definition(profile: &StartProfile) -> Option<Definition> {
        parse(profile).ok()
    }

    /// Whether the host already holds all of `profile` for `server`: the definition, the files
    /// and the values.
    pub async fn holds(&self, server: &ServerRecord, profile: &StartProfile) -> bool {
        let definition =
            parse(profile).and_then(|new| serde_json::to_string(&new).map_err(|e| e.to_string()));
        if !definition.is_ok_and(|json| json == server.definition_json) {
            return false;
        }
        let stored = LaunchValueStore::new(&self.state)
            .get(&server.server_id)
            .await;
        if stored.ok().flatten().unwrap_or_default() != StoredValues::from_wire(&profile.values) {
            return false;
        }
        let (config, dir) = (self.config.clone(), server.install_dir.clone());
        let files = profile.files.clone();
        tokio::task::spawn_blocking(move || {
            Confined::open_root(&dir).is_ok_and(|root| config.in_place(&root, &files))
        })
        .await
        .unwrap_or(false)
    }

    /// Apply `profile` to the stopped `server`. Over a profile that a crash interrupted no
    /// failure leaves the host with a whole one.
    pub async fn apply(
        &self,
        server: &ServerRecord,
        profile: &StartProfile,
    ) -> Result<(), CommandError> {
        let name = start_profile_name(&server.server_id);
        let interrupted = self
            .state
            .local_secrets
            .get(&name)
            .await
            .map_err(|e| incomplete(&e.to_string()))?
            .is_some();
        let refused = |reason: &str| {
            if interrupted {
                incomplete(reason)
            } else {
                not_applied(reason)
            }
        };
        let definition = parse(profile).map_err(|e| refused(&e))?;
        gw_gamedef::validate_definition(&definition)
            .map_err(|e| refused(&format!("the game definition: {e}")))?;
        let before = server.definition::<Definition>().ok();
        if before.is_none_or(|old| old.requires != definition.requires) {
            check_java(&definition, self.java.as_ref(), &*self.probe)
                .await
                .map_err(|e| refused(&e.to_string()))?;
        }
        let pending = serde_json::to_vec(profile)
            .map(Zeroizing::new)
            .map_err(|e| refused(&e.to_string()))?;
        self.state
            .local_secrets
            .put(&name, &pending)
            .await
            .map_err(|e| refused(&e.to_string()))?;
        match self.carry_out(server, &definition, profile.clone()).await {
            Err(failed) if failed.files_as_before && !interrupted => {
                self.state
                    .local_secrets
                    .delete(&name)
                    .await
                    .map_err(|e| incomplete(&e.to_string()))?;
                Err(not_applied(&failed.reason))
            }
            other => other.map_err(|failed| incomplete(&failed.reason)),
        }
    }

    /// Finish a profile that a crash interrupted, before anything starts `server_id`.
    pub async fn finish(&self, server_id: &str) -> Result<(), CommandError> {
        let state = |e: StateError| CommandError::state(&e);
        let name = start_profile_name(server_id);
        let Some(bytes) = self.state.local_secrets.get(&name).await.map_err(state)? else {
            return Ok(());
        };
        let Some(server) = self.state.servers.get(server_id).await.map_err(state)? else {
            return Ok(());
        };
        let profile: StartProfile =
            serde_json::from_slice(&bytes).map_err(|e| incomplete(&e.to_string()))?;
        let definition = parse(&profile).map_err(|e| incomplete(&e))?;
        tracing::info!(server = %server_id, "finishing a profile that was applied in part");
        self.carry_out(&server, &definition, profile)
            .await
            .map_err(|failed| incomplete(&failed.reason))
    }

    async fn carry_out(
        &self,
        server: &ServerRecord,
        definition: &Definition,
        profile: StartProfile,
    ) -> Result<(), Failed> {
        let failed = |reason: String, files_as_before| Failed {
            reason,
            files_as_before,
        };
        let id = &server.server_id;
        let json = serde_json::to_string(definition).map_err(|e| failed(e.to_string(), true))?;
        let values = StoredValues::from_wire(&profile.values);
        let (config, dir) = (self.config.clone(), server.install_dir.clone());
        let outcomes = tokio::task::spawn_blocking(move || {
            let root = Confined::open_root(&dir).map_err(|e| failed(e.to_string(), true))?;
            config
                .apply_all(&root, &profile.files)
                .map_err(|e| failed(e.error.message, e.restored))
        })
        .await
        .map_err(|_| failed("the file task crashed".to_owned(), false))??;
        LaunchValueStore::new(&self.state)
            .put(id, &values)
            .await
            .map_err(|e| failed(e.to_string(), false))?;
        self.state
            .servers
            .set_profile(id, &json, &aggregate_hash(&outcomes), unix_now())
            .await
            .map_err(|e| failed(e.to_string(), false))?;
        Ok(())
    }
}

/// Why a profile is not in place.
struct Failed {
    reason: String,
    /// Every file is as it was before this attempt.
    files_as_before: bool,
}

fn parse(profile: &StartProfile) -> Result<Definition, String> {
    Definition::from_json(&profile.definition.to_string()).map_err(|e| e.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use gw_protocol::command::ConfigFile;
    use gw_protocol::launch::LaunchValue;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::*;
    use crate::keystore::Principal;

    const ID: &str = "11111111-1111-4111-8111-000000000001";

    fn definition(arg: &str) -> Value {
        json!({
            "schema_version": 1,
            "launch": [{ "key": "server", "executable": "bin/game", "args": [arg] }]
        })
    }

    fn file(path: &str, content: &str) -> ConfigFile {
        ConfigFile {
            path: path.to_owned(),
            content: content.to_owned().into(),
            edit: None,
        }
    }

    fn profile(arg: &str, files: Vec<ConfigFile>) -> StartProfile {
        StartProfile {
            definition: definition(arg),
            files,
            values: vec![LaunchValue::new("game_port", arg.len().to_string())],
        }
    }

    struct Rig {
        _state_dir: TempDir,
        install: TempDir,
        state: StateStore,
        profiles: StartProfiles,
    }

    impl Rig {
        /// A server that got the profile `old` with a start.
        async fn new() -> Self {
            let (state_dir, install) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let state = StateStore::open(state_dir.path(), Principal::CurrentUser)
                .await
                .unwrap();
            let profiles = StartProfiles::new(&state);
            state
                .servers
                .upsert(&ServerRecord {
                    server_id: ID.to_owned(),
                    game_id: "game".to_owned(),
                    install_dir: install.path().to_str().unwrap().to_owned(),
                    desired_state: "stopped".to_owned(),
                    actual_state: "stopped".to_owned(),
                    build_version: None,
                    definition_json: "{}".to_owned(),
                    config_hash: String::new(),
                    updated_at: 0,
                })
                .await
                .unwrap();
            let rig = Self {
                _state_dir: state_dir,
                install,
                state,
                profiles,
            };
            let old = profile("-old", vec![file("a.cfg", "old"), file("b.cfg", "old")]);
            rig.profiles.apply(&rig.server().await, &old).await.unwrap();
            rig
        }

        async fn server(&self) -> ServerRecord {
            self.state.servers.get(ID).await.unwrap().unwrap()
        }

        fn read(&self, path: &str) -> Option<String> {
            std::fs::read_to_string(self.install.path().join(path)).ok()
        }

        /// The argument of the definition, the content of `a.cfg` and the stored port.
        async fn holds(&self) -> (String, String, Option<String>) {
            let stored: Value = serde_json::from_str(&self.server().await.definition_json).unwrap();
            let values = LaunchValueStore::new(&self.state).get(ID).await.unwrap();
            (
                stored["launch"][0]["args"][0].as_str().unwrap().to_owned(),
                self.read("a.cfg").unwrap(),
                values.and_then(|v| v.get("game_port").map(str::to_owned)),
            )
        }

        async fn pending(&self) -> bool {
            let name = start_profile_name(ID);
            self.state.local_secrets.get(&name).await.unwrap().is_some()
        }
    }

    fn all(arg: &str, content: &str) -> (String, String, Option<String>) {
        (
            arg.to_owned(),
            content.to_owned(),
            Some(arg.len().to_string()),
        )
    }

    #[tokio::test]
    async fn the_definition_the_files_and_the_values_arrive_together() {
        let rig = Rig::new().await;
        assert_eq!(rig.holds().await, all("-old", "old"));
        let new = profile("-newer", vec![file("a.cfg", "new"), file("sub/c.cfg", "c")]);
        assert!(!rig.profiles.holds(&rig.server().await, &new).await);
        rig.profiles.apply(&rig.server().await, &new).await.unwrap();
        assert_eq!(rig.holds().await, all("-newer", "new"));
        assert_eq!(rig.read("sub/c.cfg").as_deref(), Some("c"));
        assert!(!rig.pending().await);
        let server = rig.server().await;
        assert!(rig.profiles.holds(&server, &new).await);
        assert_ne!(server.config_hash, "");
    }

    #[tokio::test]
    async fn a_file_that_fails_puts_everything_back() {
        let rig = Rig::new().await;
        std::fs::create_dir(rig.install.path().join("taken")).unwrap();
        for bad in ["taken", "../outside.cfg"] {
            let new = profile(
                "-newer",
                vec![file("a.cfg", "new"), file("fresh.cfg", "x"), file(bad, "x")],
            );
            let error = rig
                .profiles
                .apply(&rig.server().await, &new)
                .await
                .unwrap_err();
            assert_eq!(error.code, codes::NOT_APPLIED, "{bad}: {error:?}");
            assert_eq!(rig.holds().await, all("-old", "old"), "{bad}");
            assert_eq!(rig.read("fresh.cfg"), None, "{bad}");
            assert!(!rig.pending().await, "nothing is left to finish");
        }
    }

    /// Woven stopped after the first file of a profile, whose second one cannot be written.
    async fn interrupted() -> Rig {
        let rig = Rig::new().await;
        let new = profile("-newer", vec![file("a.cfg", "new"), file("b.cfg", "new")]);
        rig.state
            .local_secrets
            .put(&start_profile_name(ID), &serde_json::to_vec(&new).unwrap())
            .await
            .unwrap();
        std::fs::write(rig.install.path().join("a.cfg"), "new").unwrap();
        std::fs::remove_file(rig.install.path().join("b.cfg")).unwrap();
        std::fs::create_dir(rig.install.path().join("b.cfg")).unwrap();
        rig
    }

    #[tokio::test]
    async fn an_interrupted_profile_that_cannot_be_finished_stays_to_be_finished() {
        let rig = interrupted().await;
        for _ in 0..2 {
            let error = rig.profiles.finish(ID).await.unwrap_err();
            assert_eq!(error.code, codes::INCOMPLETE, "{error:?}");
            assert!(rig.pending().await, "no start may take the mixed files");
        }
        std::fs::remove_dir(rig.install.path().join("b.cfg")).unwrap();
        rig.profiles.finish(ID).await.unwrap();
        assert_eq!(rig.holds().await, all("-newer", "new"));
        assert_eq!(rig.read("b.cfg").as_deref(), Some("new"));
        assert!(!rig.pending().await);
    }

    #[tokio::test]
    async fn a_profile_that_fails_over_an_interrupted_one_does_not_count_as_put_back() {
        let bad_file = profile("-third", vec![file("a.cfg", "3"), file("b.cfg", "3")]);
        let mut bad_definition = profile("-third", vec![file("a.cfg", "3")]);
        bad_definition.definition["from_the_future"] = json!(true);
        for new in [bad_file, bad_definition] {
            let rig = interrupted().await;
            let error = rig
                .profiles
                .apply(&rig.server().await, &new)
                .await
                .unwrap_err();
            assert_eq!(error.code, codes::INCOMPLETE, "{error:?}");
            assert!(rig.pending().await);
        }
        // One that can be applied replaces it.
        let rig = interrupted().await;
        std::fs::remove_dir(rig.install.path().join("b.cfg")).unwrap();
        let new = profile("-third", vec![file("a.cfg", "3"), file("b.cfg", "3")]);
        rig.profiles.apply(&rig.server().await, &new).await.unwrap();
        assert_eq!(rig.holds().await, all("-third", "3"));
        assert!(!rig.pending().await);
    }

    #[tokio::test]
    async fn a_definition_the_host_cannot_run_changes_nothing() {
        let rig = Rig::new().await;
        let mut escaping = profile("-newer", vec![file("a.cfg", "new")]);
        escaping.definition["launch"][0]["executable"] = json!("../../bin/sh");
        let mut unknown = profile("-newer", vec![file("a.cfg", "new")]);
        unknown.definition["from_the_future"] = json!(true);
        for new in [escaping, unknown] {
            let error = rig
                .profiles
                .apply(&rig.server().await, &new)
                .await
                .unwrap_err();
            assert_eq!(error.code, codes::NOT_APPLIED, "{error:?}");
            assert_eq!(rig.holds().await, all("-old", "old"));
        }
    }

    #[tokio::test]
    async fn a_profile_a_crash_interrupted_is_finished_first() {
        let rig = Rig::new().await;
        // The crash came after the first file.
        let new = profile("-newer", vec![file("a.cfg", "new"), file("b.cfg", "new")]);
        rig.state
            .local_secrets
            .put(&start_profile_name(ID), &serde_json::to_vec(&new).unwrap())
            .await
            .unwrap();
        std::fs::write(rig.install.path().join("a.cfg"), "new").unwrap();

        rig.profiles.finish(ID).await.unwrap();
        assert_eq!(rig.holds().await, all("-newer", "new"));
        assert_eq!(rig.read("b.cfg").as_deref(), Some("new"));
        assert!(!rig.pending().await);
        // Without one there is nothing to do.
        rig.profiles.finish(ID).await.unwrap();
        assert_eq!(rig.holds().await, all("-newer", "new"));
    }
}
