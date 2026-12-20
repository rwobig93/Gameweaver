//! One helper run: prepare the work dir and status, recover an interrupted attempt, or read
//! the request and apply or roll back.
//!
//! Order on every start: secure the directories, read the install kind, load the
//! authoritative state, publish it, recover any non-terminal attempt (and stop there), and
//! only then read a new request. An apply is verified completely (manifest, scope, versions,
//! artifact key, artifact hashes, archive contents or package metadata, and the cached
//! previous version) before the component is stopped.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gw_common::fs_meta::FileOwner;
use gw_update::records::{Attempt, HelperState, Phase, UpdateAction};
use gw_update::{InstallKind, Target, Version};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::apply::{ATTEMPT_DIR, Engine};
use crate::health::{Timing, Wait, Watcher};
use crate::layout::{
    InstallLayout, Layout, install_layout, kind_matches_target, read_install_kind,
};
use crate::platform::Platform;
use crate::request::{self, ApplyPlan, HelperComponent, LoadedRequest, Refusal, VerifyInputs};
use crate::spool::{SpoolDir, SpoolPolicy};
use crate::state::{LastRequest, Securer, StateError, Store};

/// Builds the platform once the install kind is known.
pub type PlatformFactory =
    Box<dyn Fn(InstallKind, &InstallLayout) -> Box<dyn Platform> + Send + Sync>;

/// Everything a run needs; the binary builds it from the OS defaults, tests from temp dirs.
pub struct Config {
    /// Paths.
    pub layout: Layout,
    /// `/` on Linux, the component's install dir on Windows.
    pub install_root: PathBuf,
    /// The target the helper was built for.
    pub target: Target,
    /// Spool ownership rules.
    pub spool_policy: SpoolPolicy,
    /// Accepted owners of the `install-kind` file.
    pub trusted_owners: Vec<FileOwner>,
    /// Waits; the health timeout is the default when the request names none.
    pub timing: Timing,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// No request and nothing to recover.
    Idle,
    /// The request was refused before anything changed.
    Refused(String),
    /// The attempt reached this terminal phase.
    Ended(Phase),
    /// The helper was asked to stop; the attempt stays open for recover mode.
    Cancelled,
}

impl RunOutcome {
    /// Process exit code: 0 for idle, confirmed, rolled back and interrupted.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Idle | Self::Ended(Phase::Confirmed | Phase::RolledBack | Phase::Interrupted) => {
                0
            }
            Self::Refused(_) => 2,
            Self::Ended(_) => 3,
            Self::Cancelled => 4,
        }
    }
}

/// Why a run could not even start or record its outcome.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    /// The helper's own state could not be prepared, read or written.
    #[error(transparent)]
    State(#[from] StateError),
    /// The install or the request was refused before an attempt could be recorded.
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// An attempt transition was refused (a bug).
    #[error(transparent)]
    Transition(#[from] gw_update::records::TransitionError),
}

/// Per-attempt notes kept beside `state.json`: whether the install was touched yet, the
/// health timeout, and the staged artifact (to cache it after a confirmed package update).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptNotes {
    /// The attempt's start time, which identifies it.
    pub attempt_at: Timestamp,
    /// Set right before the first change to the install.
    pub touched: bool,
    /// Health timeout in seconds.
    pub health_timeout_secs: u64,
    /// The verified artifact in the work dir.
    #[serde(default)]
    pub artifact: Option<String>,
}

impl gw_update::records::Record for AttemptNotes {
    const FILE_NAME: &'static str = "attempt.json";
}

/// A helper for one component.
pub struct Helper {
    config: Config,
    securer: Option<Box<dyn Securer>>,
    platform_for: PlatformFactory,
    cancel: Arc<AtomicBool>,
}

/// What a run owns once the install kind is known.
pub(crate) struct Session {
    pub store: Store,
    pub kind: InstallKind,
    pub install: InstallLayout,
    pub platform: Box<dyn Platform>,
}

#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub component: HelperComponent,
    pub kind: InstallKind,
    pub install: &'a InstallLayout,
    pub platform: &'a dyn Platform,
    pub store: &'a Store,
    pub timing: Timing,
}

impl Ctx<'_> {
    pub(crate) fn engine(&self, max_file_bytes: u64) -> Engine<'_> {
        Engine {
            component: self.component,
            kind: self.kind,
            install: self.install,
            platform: self.platform,
            store: self.store,
            max_file_bytes,
        }
    }
}

impl Helper {
    /// A helper with `config`, the directory securer and the platform factory.
    pub fn new(
        config: Config,
        securer: Box<dyn Securer>,
        platform_for: PlatformFactory,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            config,
            securer: Some(securer),
            platform_for,
            cancel,
        }
    }

    pub(crate) fn component(&self) -> HelperComponent {
        self.config.layout.component
    }

    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    pub(crate) fn log(&self, store: Option<&Store>, message: &str) {
        let line = format!(
            "{} gw-update-helper[{}]: {message}",
            Timestamp::now(),
            self.component()
        );
        eprintln!("{line}");
        if let Some(store) = store {
            append_log(store.work_path(), &line);
        }
    }

    pub(crate) fn watcher(&self, timing: Timing) -> Watcher<'_> {
        Watcher {
            spool: &self.config.layout.spool_dir,
            policy: &self.config.spool_policy,
            timing,
            cancel: &self.cancel,
        }
    }

    /// Prepares the directories and reads the install kind; the first step of every run.
    pub(crate) fn open_session(&mut self) -> Result<Session, HelperError> {
        let securer = self
            .securer
            .take()
            .ok_or_else(|| Refusal::new("the helper already ran"))?;
        let store = Store::prepare(&self.config.layout, securer)?;
        let kind = read_install_kind(
            &self.config.layout.install_kind_files,
            &self.config.trusted_owners,
        )?;
        if !kind_matches_target(kind, self.config.target) {
            return Err(Refusal::new(format!(
                "install kind {} does not belong to target {}",
                kind.as_str(),
                self.config.target.triple()
            ))
            .into());
        }
        let install = install_layout(self.component(), kind, &self.config.install_root);
        let platform = (self.platform_for)(kind, &install);
        Ok(Session {
            store,
            kind,
            install,
            platform,
        })
    }

    pub(crate) fn ctx<'a>(&self, session: &'a Session) -> Ctx<'a> {
        Ctx {
            component: self.component(),
            kind: session.kind,
            install: &session.install,
            platform: session.platform.as_ref(),
            store: &session.store,
            timing: self.config.timing,
        }
    }

    /// One run.
    pub fn run(mut self) -> Result<RunOutcome, HelperError> {
        let session = self.open_session()?;
        let ctx = self.ctx(&session);
        let store = ctx.store;
        let component = ctx.component;
        let mut state = store.load(component, ctx.kind)?;
        store.save(&state)?;
        if let Some(outcome) = self.recover(&ctx, &mut state)? {
            return Ok(outcome);
        }
        let spool = match SpoolDir::open(&self.config.layout.spool_dir, &self.config.spool_policy) {
            Ok(spool) => spool,
            Err(crate::spool::SpoolError::Missing(_)) => return Ok(RunOutcome::Idle),
            Err(e) => {
                self.log(Some(store), &format!("the spool is refused: {e}"));
                return Ok(RunOutcome::Refused(e.to_string()));
            }
        };
        let loaded = match request::load(&spool, component) {
            Ok(Some(loaded)) => loaded,
            Ok(None) => return Ok(RunOutcome::Idle),
            Err(refusal) => {
                self.log(Some(store), &format!("the request is refused: {refusal}"));
                return Ok(RunOutcome::Refused(refusal.0));
            }
        };
        if store
            .private::<LastRequest>()?
            .is_some_and(|last| last.sha256 == loaded.digest)
        {
            return Ok(RunOutcome::Idle);
        }
        store.set_private(&LastRequest {
            sha256: loaded.digest.clone(),
        })?;
        let installed = match ctx.platform.installed_version() {
            Ok(version) => version,
            Err(e) => {
                let reason = format!("the installed version cannot be read: {e}");
                self.log(Some(store), &reason);
                return Ok(RunOutcome::Refused(reason));
            }
        };
        let ctx = Ctx {
            timing: Timing {
                health_timeout: loaded.health_timeout.unwrap_or(ctx.timing.health_timeout),
                ..ctx.timing
            },
            ..ctx
        };
        match loaded.request.action {
            UpdateAction::Apply => self.apply(&ctx, &mut state, &loaded, &spool, &installed),
            UpdateAction::Rollback => self.rollback_action(&ctx, &mut state, &loaded, &installed),
        }
    }

    pub(crate) fn begin(
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        loaded: &LoadedRequest,
        installed: &Version,
    ) -> Result<Timestamp, HelperError> {
        let request = &loaded.request;
        let attempt = Attempt::new(
            request.action,
            installed.clone(),
            request.to.clone(),
            request.db_snapshot.clone(),
            request.ack_no_db_rollback.clone(),
        );
        let at = attempt.at;
        state.attempt = Some(attempt);
        ctx.store.set_private(&AttemptNotes {
            attempt_at: at,
            touched: false,
            health_timeout_secs: ctx.timing.health_timeout.as_secs(),
            artifact: None,
        })?;
        ctx.store.save(state)?;
        Ok(at)
    }

    /// Ends an attempt that changed nothing.
    pub(crate) fn refuse(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        refusal: Refusal,
    ) -> Result<RunOutcome, HelperError> {
        self.log(Some(ctx.store), &format!("refused: {refusal}"));
        if let Some(attempt) = state.attempt.as_mut() {
            attempt.fail(refusal.0.clone())?;
        }
        ctx.store.save(state)?;
        Ok(RunOutcome::Refused(refusal.0))
    }

    pub(crate) fn mark_touched(ctx: &Ctx<'_>, artifact: Option<&Path>) -> Result<(), HelperError> {
        if let Some(mut notes) = ctx.store.private::<AttemptNotes>()? {
            notes.touched = true;
            if let Some(artifact) = artifact {
                notes.artifact = Some(artifact.to_string_lossy().into_owned());
            }
            ctx.store.set_private(&notes)?;
        }
        Ok(())
    }

    fn apply(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        loaded: &LoadedRequest,
        spool: &SpoolDir,
        installed: &Version,
    ) -> Result<RunOutcome, HelperError> {
        Self::begin(ctx, state, loaded, installed)?;
        self.log(
            Some(ctx.store),
            &format!("apply {installed} -> {} requested", loaded.request.to),
        );
        let attempt_dir = ctx.store.fresh_dir(ATTEMPT_DIR)?;
        let inputs = VerifyInputs {
            spool,
            attempt_dir: &attempt_dir,
            component: ctx.component,
            kind: ctx.kind,
            target: self.config.target,
            installed,
            max_artifact_bytes: self.config.spool_policy.max_file_bytes,
        };
        let verified = request::verify_apply(&loaded.request, &inputs, state);
        // A verified manifest has raised highest-seen and the floor; keep that even if a
        // later check refuses the update.
        ctx.store.save(state)?;
        let plan = match verified {
            Ok(plan) => plan,
            Err(refusal) => return self.refuse(ctx, state, refusal),
        };
        self.apply_verified(ctx, state, &plan, spool)
    }

    /// Everything after verification: unpack or check, cache the previous version, apply
    /// and wait for health.
    pub(crate) fn apply_verified(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        plan: &ApplyPlan,
        spool: &SpoolDir,
    ) -> Result<RunOutcome, HelperError> {
        let engine = ctx.engine(self.config.spool_policy.max_file_bytes);
        let prepared = match engine.prepare(plan) {
            Ok(prepared) => prepared,
            Err(refusal) => return self.refuse(ctx, state, refusal),
        };
        let cached = match engine.cache_previous(&plan.from, spool, &state.trust) {
            Ok(cached) => cached,
            Err(refusal) => return self.refuse(ctx, state, refusal),
        };
        state.cached_previous = Some(cached);
        // Recorded before the first change, so an interruption from here on always resumes
        // into the health wait and, failing that, a rollback.
        Self::mark_touched(ctx, Some(&plan.artifact.path))?;
        attempt_mut(state)?.mark_applied()?;
        ctx.store.save(state)?;
        self.log(Some(ctx.store), &format!("applying {}", plan.to));
        if let Err(e) = engine.apply(plan, &prepared) {
            return self.roll_back(ctx, state, &format!("applying {} failed: {e}", plan.to));
        }
        self.await_new_version(ctx, state)
    }

    /// Waits for the new version's health and confirms it, or rolls back.
    pub(crate) fn await_new_version(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
    ) -> Result<RunOutcome, HelperError> {
        let (to, since) = {
            let attempt = attempt_mut(state)?;
            (attempt.to.clone(), attempt.at)
        };
        match self.watcher(ctx.timing).health(&to, since) {
            Wait::Reported(health) => {
                attempt_mut(state)?.confirm(&health)?;
                let notes = ctx.store.private::<AttemptNotes>()?;
                if let Some(artifact) = notes.and_then(|n| n.artifact)
                    && let Err(e) = ctx
                        .engine(self.config.spool_policy.max_file_bytes)
                        .after_confirm(Path::new(&artifact), &to)
                {
                    self.log(
                        Some(ctx.store),
                        &format!("caching the installed package failed: {e}"),
                    );
                }
                ctx.store.save(state)?;
                self.log(Some(ctx.store), &format!("{to} confirmed"));
                Ok(RunOutcome::Ended(Phase::Confirmed))
            }
            Wait::Cancelled => Ok(RunOutcome::Cancelled),
            Wait::TimedOut | Wait::ComponentStopped => self.roll_back(
                ctx,
                state,
                &format!(
                    "{to} did not confirm health within {} s",
                    ctx.timing.health_timeout.as_secs()
                ),
            ),
        }
    }
}

pub(crate) fn attempt_mut(state: &mut HelperState) -> Result<&mut Attempt, HelperError> {
    state
        .attempt
        .as_mut()
        .ok_or_else(|| Refusal::new("there is no attempt").into())
}

const MAX_LOG_BYTES: u64 = 1024 * 1024;

fn append_log(work: &Path, line: &str) {
    let path = work.join("helper.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let _ = std::fs::rename(&path, work.join("helper.log.1"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{line}");
    }
}

/// Default timing for `component`.
pub fn default_timing(component: HelperComponent) -> Timing {
    Timing::with_health_timeout(component.default_health_timeout())
}

/// Health timeout from a stored attempt.
pub(crate) fn timing_from_notes(base: Timing, notes: Option<&AttemptNotes>) -> Timing {
    match notes {
        Some(n) if n.health_timeout_secs > 0 => Timing {
            health_timeout: Duration::from_secs(n.health_timeout_secs),
            ..base
        },
        _ => base,
    }
}
