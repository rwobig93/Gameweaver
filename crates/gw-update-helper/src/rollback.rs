//! Rolling back: automatically after an apply that failed or did not confirm health, and on
//! the component's `action: rollback` request (the Rollback button).
//!
//! The rollback target is always `cached_previous` from the helper's own state, never a
//! version the request names. For the rollback action its cached files are re-hashed against
//! the recorded SHA-256 and `rollback_allowed` requires it to be at or above the highest
//! floor seen; no manifest is needed. The database part follows the attempt's snapshot:
//! with one, the attempt moves to `restoring` (`db_restore_required`), the previous version
//! is started and the helper waits for its `restore.json` with no deadline while the
//! component runs, and only then for its health. Without one, binaries are restored only.
//!
//! A version whose apply rolled back or failed, and a version left through the rollback
//! action, is added to `failed_versions` so unattended updates skip it.

use gw_update::Version;
use gw_update::records::{CachedPrevious, HelperState, Phase, UpdateAction};
use gw_update::rollback_allowed;
use jiff::Timestamp;

use crate::health::Wait;
use crate::helper::{Ctx, Helper, HelperError, RunOutcome, attempt_mut};
use crate::request::{HelperComponent, LoadedRequest, Refusal};

impl Helper {
    /// Restores the cached previous version after a failed apply, then finishes the rollback.
    pub(crate) fn roll_back(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        reason: &str,
    ) -> Result<RunOutcome, HelperError> {
        self.log(Some(ctx.store), &format!("rolling back: {reason}"));
        attempt_mut(state)?.note_reason(reason)?;
        ctx.store.save(state)?;
        let Some(cached) = state.cached_previous.clone() else {
            return self.fail_touched(
                ctx,
                state,
                format!("{reason}; no previous version is cached"),
            );
        };
        if let Err(e) = ctx.engine(u64::MAX).restore(&cached) {
            return self.fail_touched(
                ctx,
                state,
                format!("{reason}; restoring {} failed: {e}", cached.version),
            );
        }
        self.finish_rollback(ctx, state, &cached)
    }

    /// The rollback action: verify the cached previous version, restore it and finish.
    pub(crate) fn rollback_action(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        loaded: &LoadedRequest,
        installed: &Version,
    ) -> Result<RunOutcome, HelperError> {
        Self::begin(ctx, state, loaded, installed)?;
        let engine = ctx.engine(u64::MAX);
        let Some(cached) = state.cached_previous.clone() else {
            return self.refuse(ctx, state, Refusal::new("no previous version is cached"));
        };
        if cached.version.cmp_precedence(&loaded.request.to).is_ne() {
            return self.refuse(
                ctx,
                state,
                Refusal::new(format!(
                    "the cached previous version is {}, not {}",
                    cached.version, loaded.request.to
                )),
            );
        }
        if cached.version.cmp_precedence(installed).is_eq() {
            return self.refuse(
                ctx,
                state,
                Refusal::new(format!("{installed} is already installed")),
            );
        }
        if let Err(refusal) = engine.verify_cache(&cached) {
            return self.refuse(ctx, state, refusal);
        }
        if !rollback_allowed(&cached.version, &state.trust) {
            let floor = state
                .trust
                .effective_floor()
                .map_or_else(String::new, ToString::to_string);
            return self.refuse(
                ctx,
                state,
                Refusal::new(format!(
                    "{} is below the minimum allowed version {floor}",
                    cached.version
                )),
            );
        }
        Self::mark_touched(ctx, None)?;
        attempt_mut(state)?.note_reason("an administrator requested the rollback")?;
        ctx.store.save(state)?;
        self.log(
            Some(ctx.store),
            &format!("rolling back {installed} -> {}", cached.version),
        );
        if let Err(e) = engine.restore(&cached) {
            return self.fail_touched(
                ctx,
                state,
                format!("restoring {} failed: {e}", cached.version),
            );
        }
        self.finish_rollback(ctx, state, &cached)
    }

    /// With the previous version's files back: restore the database when there is a
    /// snapshot, start the previous version and wait for its health.
    pub(crate) fn finish_rollback(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        cached: &CachedPrevious,
    ) -> Result<RunOutcome, HelperError> {
        let attempt = attempt_mut(state)?;
        if attempt.db_snapshot.is_some() && attempt.phase() != Phase::Restoring {
            attempt.start_restore()?;
        }
        let restoring = attempt.phase() == Phase::Restoring;
        let attempt_at = attempt.at;
        let snapshot = attempt.db_snapshot.as_ref().map(|s| s.sha256.clone());
        let previous = attempt.rollback_version().clone();
        ctx.store.save(state)?;
        let started_at = Timestamp::now();
        if let Err(e) = ctx.platform.start_component() {
            return self.fail_touched(ctx, state, format!("starting {previous} failed: {e}"));
        }
        let mut health_since = started_at;
        if restoring && let Some(sha) = snapshot {
            match self
                .watcher(ctx.timing)
                .restore(&sha, attempt_at, ctx.platform)
            {
                Wait::Reported(report) => {
                    attempt_mut(state)?.record_restore(&report)?;
                    if !report.ok {
                        self.log(Some(ctx.store), "the database restore failed");
                        return self.end_failed(ctx, state);
                    }
                    health_since = report.restored_at;
                }
                Wait::ComponentStopped => {
                    return self.fail_touched(
                        ctx,
                        state,
                        "the component stopped before the database restore finished".to_owned(),
                    );
                }
                Wait::Cancelled => return Ok(RunOutcome::Cancelled),
                Wait::TimedOut => {
                    return self.fail_touched(ctx, state, "the restore wait ended".to_owned());
                }
            }
        }
        match self.watcher(ctx.timing).health(&previous, health_since) {
            Wait::Reported(health) => {
                attempt_mut(state)?.complete_rollback(&health)?;
                Self::record_failed_version(state);
                state.cached_previous = None;
                if let Err(e) = ctx.engine(u64::MAX).after_rollback(cached) {
                    self.log(
                        Some(ctx.store),
                        &format!("caching the restored package failed: {e}"),
                    );
                }
                ctx.store.save(state)?;
                self.log(Some(ctx.store), &format!("rolled back to {previous}"));
                Ok(RunOutcome::Ended(Phase::RolledBack))
            }
            Wait::Cancelled => Ok(RunOutcome::Cancelled),
            Wait::TimedOut | Wait::ComponentStopped => self.fail_touched(
                ctx,
                state,
                format!("{previous} did not confirm health after the rollback"),
            ),
        }
    }

    /// Ends an attempt that changed the install as failed: the version is recorded as
    /// failed, and Woven is left stopped (the server stays up in maintenance on its own).
    pub(crate) fn fail_touched(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
        reason: String,
    ) -> Result<RunOutcome, HelperError> {
        self.log(Some(ctx.store), &format!("failed: {reason}"));
        let attempt = attempt_mut(state)?;
        if !attempt.phase().is_terminal() {
            attempt.fail(reason)?;
        }
        self.end_failed(ctx, state)
    }

    fn end_failed(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
    ) -> Result<RunOutcome, HelperError> {
        Self::record_failed_version(state);
        if ctx.component == HelperComponent::Woven
            && let Err(e) = ctx.platform.stop_component()
        {
            self.log(Some(ctx.store), &format!("stopping Woven failed: {e}"));
        }
        ctx.store.save(state)?;
        Ok(RunOutcome::Ended(Phase::Failed))
    }

    fn record_failed_version(state: &mut HelperState) {
        let Some(attempt) = state.attempt.as_ref() else {
            return;
        };
        let version = match attempt.action {
            UpdateAction::Apply => attempt.to.clone(),
            UpdateAction::Rollback => attempt.from.clone(),
        };
        state.trust.record_failed(version);
    }
}
