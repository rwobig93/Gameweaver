//! Recover mode. Before reading a request, every start checks the helper's own state; a
//! non-terminal attempt left by an interrupted run (host reboot, helper crash) is resumed
//! instead of starting a new one, and the run ends there:
//!
//! - `staged` (apply, or a rollback action that had not touched the install) becomes
//!   `interrupted`: nothing was changed.
//! - a rollback action that had started restoring redoes the restore (it is idempotent) and
//!   finishes the rollback.
//! - `applied` resumes the health wait for the target version and confirms or rolls back.
//! - `restoring` resumes waiting for the restore report and the previous version's health.
//!
//! The service and Woven start the helper through the same grant when they boot and the
//! published status shows a non-terminal phase while the helper is not running.

use gw_update::records::{HelperState, Phase, UpdateAction};

use crate::helper::{
    AttemptNotes, Ctx, Helper, HelperError, RunOutcome, attempt_mut, timing_from_notes,
};

impl Helper {
    /// Resumes a non-terminal attempt; `None` when there is none.
    pub(crate) fn recover(
        &self,
        ctx: &Ctx<'_>,
        state: &mut HelperState,
    ) -> Result<Option<RunOutcome>, HelperError> {
        let Some(attempt) = state.attempt.as_ref() else {
            return Ok(None);
        };
        if attempt.phase().is_terminal() {
            return Ok(None);
        }
        let (phase, action, at) = (attempt.phase(), attempt.action, attempt.at);
        let notes = ctx
            .store
            .private::<AttemptNotes>()?
            .filter(|n| n.attempt_at == at);
        let touched = notes.as_ref().is_some_and(|n| n.touched);
        let ctx = Ctx {
            timing: timing_from_notes(ctx.timing, notes.as_ref()),
            ..*ctx
        };
        self.log(
            Some(ctx.store),
            &format!("recovering an interrupted {action:?} attempt in phase {phase:?}"),
        );
        let outcome = match (phase, action) {
            (Phase::Staged, UpdateAction::Rollback) if touched => {
                let Some(cached) = state.cached_previous.clone() else {
                    return self
                        .fail_touched(&ctx, state, "no previous version is cached".to_owned())
                        .map(Some);
                };
                if let Err(e) = ctx.engine(u64::MAX).restore(&cached) {
                    return self
                        .fail_touched(
                            &ctx,
                            state,
                            format!("restoring {} failed: {e}", cached.version),
                        )
                        .map(Some);
                }
                self.finish_rollback(&ctx, state, &cached)?
            }
            (Phase::Staged, _) => {
                attempt_mut(state)?.interrupt("the helper stopped before anything was changed")?;
                ctx.store.save(state)?;
                RunOutcome::Ended(Phase::Interrupted)
            }
            (Phase::Applied, UpdateAction::Apply) => self.await_new_version(&ctx, state)?,
            (Phase::Restoring, _) => {
                let Some(cached) = state.cached_previous.clone() else {
                    return self
                        .fail_touched(&ctx, state, "no previous version is cached".to_owned())
                        .map(Some);
                };
                self.finish_rollback(&ctx, state, &cached)?
            }
            _ => self.fail_touched(&ctx, state, format!("cannot resume phase {phase:?}"))?,
        };
        Ok(Some(outcome))
    }
}
