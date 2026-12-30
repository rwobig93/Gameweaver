//! Stop requests: which one wins, what runs, and the reason recorded for the exit.
//!
//! A graceful stop runs the stop spec once, however many requests arrive (Woven's `Stop`,
//! SIGTERM from the unit, a console or service shutdown event), and the game is killed when
//! the graceful timeout passes. A kill request kills at once. The first request decides the
//! recorded reason.

use std::time::Duration;

use crate::protocol::{ExitReason, StopMode};
use crate::spec::{StopMethod, StopSpec};
use crate::stdio::StdinSender;

/// Where a stop request came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopCause {
    /// Woven's `Stop` message.
    Woven(StopMode),
    /// SIGTERM or SIGINT (Linux), or a console or service shutdown event (Windows).
    Shutdown,
}

/// What the supervisor must do for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopAction {
    /// Nothing new: a stop is already under way.
    None,
    /// Run the stop spec and start the graceful timeout.
    Graceful,
    /// Kill the game now.
    Kill,
}

/// Stop bookkeeping of one launch.
#[derive(Debug, Default)]
pub struct StopState {
    reason: Option<ExitReason>,
    graceful_started: bool,
    killed: bool,
}

impl StopState {
    /// Records `cause` and returns what to do.
    pub fn request(&mut self, cause: StopCause) -> StopAction {
        let reason = match cause {
            StopCause::Woven(StopMode::Graceful) => ExitReason::Stop,
            StopCause::Woven(StopMode::Kill) => ExitReason::Killed,
            StopCause::Shutdown => ExitReason::Shutdown,
        };
        self.reason.get_or_insert(reason);
        match cause {
            StopCause::Woven(StopMode::Kill) if !self.killed => {
                self.killed = true;
                StopAction::Kill
            }
            StopCause::Woven(StopMode::Graceful) | StopCause::Shutdown
                if !self.graceful_started && !self.killed =>
            {
                self.graceful_started = true;
                StopAction::Graceful
            }
            _ => StopAction::None,
        }
    }

    /// The graceful timeout passed with the game still running.
    pub fn timed_out(&mut self) -> StopAction {
        if self.killed {
            StopAction::None
        } else {
            self.killed = true;
            StopAction::Kill
        }
    }

    /// Whether any stop was requested.
    pub fn requested(&self) -> bool {
        self.reason.is_some()
    }

    /// The reason to record when the game exits.
    pub fn exit_reason(&self) -> ExitReason {
        self.reason.unwrap_or(ExitReason::Exited)
    }
}

/// Writes the lines that come before the stop command. Returns how long to wait for the game to
/// take them; `None` when there is nothing to wait for.
pub fn run_before(spec: &StopSpec, stdin: &StdinSender) -> Option<Duration> {
    for line in &spec.before {
        if let Err(error) = stdin.send(line) {
            tracing::warn!(%error, "cannot send a command before the stop command");
        }
    }
    let waits = !spec.before.is_empty() && spec.wait_secs > 0;
    waits.then(|| Duration::from_secs(u64::from(spec.wait_secs)))
}

/// Asks the game to stop, after [`run_before`].
pub fn run_stop_spec(spec: &StopSpec, game_pid: Option<u32>, stdin: &StdinSender) {
    match spec.method {
        StopMethod::Stdin => {
            let command = spec.command.as_deref().unwrap_or_default();
            if let Err(error) = stdin.send(command) {
                tracing::warn!(%error, "cannot send the stop command; the game is killed after the graceful timeout");
            }
        }
        StopMethod::Signal => {
            let Some(pid) = game_pid else {
                return;
            };
            if let Err(error) = crate::platform::graceful_signal(pid, spec.signal) {
                tracing::warn!(%error, "cannot signal the game; it is killed after the graceful timeout");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graceful_runs_once_whatever_asks() {
        let mut state = StopState::default();
        assert_eq!(state.request(StopCause::Shutdown), StopAction::Graceful);
        assert_eq!(state.request(StopCause::Shutdown), StopAction::None);
        assert_eq!(
            state.request(StopCause::Woven(StopMode::Graceful)),
            StopAction::None
        );
        assert_eq!(state.exit_reason(), ExitReason::Shutdown);
        assert_eq!(state.timed_out(), StopAction::Kill);
        assert_eq!(state.timed_out(), StopAction::None);
        assert_eq!(
            state.request(StopCause::Woven(StopMode::Kill)),
            StopAction::None
        );
    }

    #[test]
    fn kill_escalates_a_graceful_stop_and_the_first_reason_stays() {
        let mut state = StopState::default();
        assert!(!state.requested());
        assert_eq!(state.exit_reason(), ExitReason::Exited);
        assert_eq!(
            state.request(StopCause::Woven(StopMode::Graceful)),
            StopAction::Graceful
        );
        assert_eq!(
            state.request(StopCause::Woven(StopMode::Kill)),
            StopAction::Kill
        );
        assert_eq!(state.exit_reason(), ExitReason::Stop);

        let mut state = StopState::default();
        assert_eq!(
            state.request(StopCause::Woven(StopMode::Kill)),
            StopAction::Kill
        );
        assert_eq!(state.request(StopCause::Shutdown), StopAction::None);
        assert_eq!(state.exit_reason(), ExitReason::Killed);
    }
}
