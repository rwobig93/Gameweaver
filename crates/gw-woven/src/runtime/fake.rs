//! An in-memory [`Runtime`] for tests: servers can be running before Woven starts, exit
//! while Woven is down, crash on demand, and every call is recorded.

#![allow(clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_gamedef::Definition;
use gw_protocol::event::ConsoleLine;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{ActualState, AttachOutcome, Condition, Orphan, Runtime, RuntimeError};
use crate::state::ServerRecord;

/// A call the fake received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// `attach_all`.
    AttachAll,
    /// `start`.
    Start(Uuid),
    /// `stop`.
    Stop(Uuid),
    /// `kill`.
    Kill(Uuid),
    /// `orphans`.
    Orphans,
}

#[derive(Debug, Default)]
struct Inner {
    states: HashMap<Uuid, ActualState>,
    gone: Vec<AttachOutcome>,
    failing: HashSet<Uuid>,
    failing_stops: HashSet<Uuid>,
    orphans: Vec<Orphan>,
    calls: Vec<Call>,
    first_starts: Vec<Uuid>,
    first_files: HashSet<Uuid>,
    slow_first_starts: HashSet<Uuid>,
    conditions: HashMap<Uuid, Condition>,
    degraded: HashMap<Uuid, Vec<String>>,
    tails: HashMap<Uuid, Vec<ConsoleLine>>,
}

/// The fake runtime.
#[derive(Debug, Default)]
pub struct FakeRuntime {
    inner: Mutex<Inner>,
}

fn id_of(server: &ServerRecord) -> Uuid {
    Uuid::parse_str(&server.server_id).unwrap()
}

impl FakeRuntime {
    /// A runtime with no servers.
    pub fn new() -> Self {
        Self::default()
    }

    /// `server` runs already, as if launched by an earlier Woven.
    pub fn already_running(&self, server: Uuid) {
        self.inner
            .lock()
            .unwrap()
            .states
            .insert(server, ActualState::Running);
    }

    /// `server` ended while Woven was down; `attach_all` reports it once.
    pub fn exited_while_down(&self, server: Uuid, exit_code: Option<i32>, requested: bool) {
        self.inner.lock().unwrap().gone.push(AttachOutcome::Exited {
            server_id: server,
            exit_code,
            requested,
            exited_at: Some(0),
        });
    }

    /// The record of `server` names a process that is something else now.
    pub fn mismatched(&self, server: Uuid) {
        self.inner
            .lock()
            .unwrap()
            .gone
            .push(AttachOutcome::Mismatch {
                server_id: server,
                detail: "process id reused".to_owned(),
            });
    }

    /// The process of `server` ends without a stop request.
    pub fn crash(&self, server: Uuid, exit_code: Option<i32>) {
        self.inner
            .lock()
            .unwrap()
            .states
            .insert(server, ActualState::Crashed { exit_code });
    }

    /// `server` has `condition` (or none).
    pub fn set_condition(&self, server: Uuid, condition: Option<Condition>) {
        let mut inner = self.inner.lock().unwrap();
        match condition {
            Some(condition) => inner.conditions.insert(server, condition),
            None => inner.conditions.remove(&server),
        };
    }

    /// Keys of `server`'s launch steps that are down while its primary runs.
    pub fn set_degraded(&self, server: Uuid, steps: &[&str]) {
        let steps = steps.iter().map(|s| (*s).to_owned()).collect();
        self.inner.lock().unwrap().degraded.insert(server, steps);
    }

    /// The last console lines of `server`.
    pub fn set_tail(&self, server: Uuid, lines: Vec<ConsoleLine>) {
        self.inner.lock().unwrap().tails.insert(server, lines);
    }

    /// Starts of `server` fail while `failing` is set.
    pub fn fail_starts(&self, server: Uuid, failing: bool) {
        let mut inner = self.inner.lock().unwrap();
        if failing {
            inner.failing.insert(server);
        } else {
            inner.failing.remove(&server);
        }
    }

    /// Stops of `server` fail and leave it running while `failing` is set.
    pub fn fail_stops(&self, server: Uuid, failing: bool) {
        let mut inner = self.inner.lock().unwrap();
        if failing {
            inner.failing_stops.insert(server);
        } else {
            inner.failing_stops.remove(&server);
        }
    }

    /// Report `orphan` from `orphans`.
    pub fn add_orphan(&self, orphan: Orphan) {
        self.inner.lock().unwrap().orphans.push(orphan);
    }

    /// What the fake thinks `server` is doing.
    pub fn state(&self, server: Uuid) -> ActualState {
        self.inner
            .lock()
            .unwrap()
            .states
            .get(&server)
            .copied()
            .unwrap_or(ActualState::Stopped)
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.inner.lock().unwrap().calls.clone()
    }

    /// The file of the step before the first start of `server` is missing until `first_start`
    /// makes it.
    pub fn first_file_missing(&self, server: Uuid) {
        self.inner.lock().unwrap().first_files.insert(server);
    }

    /// Somebody put the file of [`Self::first_file_missing`] there.
    pub fn first_file_there(&self, server: Uuid) {
        self.inner.lock().unwrap().first_files.remove(&server);
    }

    /// The step before the first start of `server` ends only when it is canceled, and takes a
    /// moment then.
    pub fn slow_first_start(&self, server: Uuid) {
        self.inner.lock().unwrap().slow_first_starts.insert(server);
    }

    /// Whether the step of [`Self::slow_first_start`] has not ended yet.
    pub fn is_slow(&self, server: Uuid) -> bool {
        self.inner
            .lock()
            .unwrap()
            .slow_first_starts
            .contains(&server)
    }

    /// How many times `first_start` was called for `server`.
    pub fn first_starts(&self, server: Uuid) -> usize {
        let inner = self.inner.lock().unwrap();
        inner
            .first_starts
            .iter()
            .filter(|id| **id == server)
            .count()
    }

    /// How many times `start` was called for `server`.
    pub fn starts(&self, server: Uuid) -> usize {
        self.calls()
            .iter()
            .filter(|c| **c == Call::Start(server))
            .count()
    }
}

impl Runtime for FakeRuntime {
    fn attach_all(&self) -> BoxFuture<'_, Result<Vec<AttachOutcome>, RuntimeError>> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(Call::AttachAll);
        let mut outcomes: Vec<AttachOutcome> = inner
            .states
            .iter()
            .filter(|(_, state)| state.is_alive())
            .map(|(id, _)| AttachOutcome::Attached { server_id: *id })
            .collect();
        outcomes.sort_by_key(AttachOutcome::server_id);
        outcomes.append(&mut inner.gone);
        Box::pin(std::future::ready(Ok(outcomes)))
    }

    fn first_start<'a>(
        &'a self,
        server: &'a ServerRecord,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        let id = id_of(server);
        let mut inner = self.inner.lock().unwrap();
        inner.first_starts.push(id);
        if inner.slow_first_starts.contains(&id) {
            return Box::pin(async move {
                cancel.cancelled().await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.inner.lock().unwrap().slow_first_starts.remove(&id);
                Err(RuntimeError::Canceled)
            });
        }
        inner.first_files.remove(&id);
        Box::pin(std::future::ready(Ok(())))
    }

    fn check_first_start(
        &self,
        server: &ServerRecord,
        _definition: Option<&Definition>,
    ) -> Result<(), RuntimeError> {
        if self
            .inner
            .lock()
            .unwrap()
            .first_files
            .contains(&id_of(server))
        {
            return Err(RuntimeError::FirstStartNeeded(
                "the file is missing".to_owned(),
            ));
        }
        Ok(())
    }

    fn start<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        let id = id_of(server);
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(Call::Start(id));
        let result = if inner.first_files.contains(&id) {
            Err(RuntimeError::FirstStartNeeded(
                "the file is missing".to_owned(),
            ))
        } else if inner.failing.contains(&id) {
            Err(RuntimeError::Failed("the launch failed".to_owned()))
        } else {
            let state = inner.states.entry(id).or_insert(ActualState::Stopped);
            if !state.is_alive() {
                *state = ActualState::Running;
            }
            Ok(())
        };
        Box::pin(std::future::ready(result))
    }

    fn stop<'a>(
        &'a self,
        server: &'a ServerRecord,
        _graceful_timeout: Duration,
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        let id = id_of(server);
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(Call::Stop(id));
        if inner.failing_stops.contains(&id) {
            return Box::pin(std::future::ready(Err(RuntimeError::Failed(
                "the stop failed".to_owned(),
            ))));
        }
        inner.states.insert(id, ActualState::Stopped);
        Box::pin(std::future::ready(Ok(())))
    }

    fn kill<'a>(&'a self, server: &'a ServerRecord) -> BoxFuture<'a, Result<(), RuntimeError>> {
        let id = id_of(server);
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(Call::Kill(id));
        inner.states.insert(id, ActualState::Stopped);
        Box::pin(std::future::ready(Ok(())))
    }

    fn status<'a>(
        &'a self,
        server: &'a ServerRecord,
    ) -> BoxFuture<'a, Result<ActualState, RuntimeError>> {
        Box::pin(std::future::ready(Ok(self.state(id_of(server)))))
    }

    fn orphans(&self) -> BoxFuture<'_, Result<Vec<Orphan>, RuntimeError>> {
        let mut inner = self.inner.lock().unwrap();
        inner.calls.push(Call::Orphans);
        Box::pin(std::future::ready(Ok(inner.orphans.clone())))
    }

    fn condition(&self, server_id: Uuid) -> Option<Condition> {
        self.inner
            .lock()
            .unwrap()
            .conditions
            .get(&server_id)
            .copied()
    }

    fn degraded_steps(&self, server_id: Uuid) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .degraded
            .get(&server_id)
            .cloned()
            .unwrap_or_default()
    }

    fn last_lines(&self, server_id: Uuid) -> Vec<ConsoleLine> {
        self.inner
            .lock()
            .unwrap()
            .tails
            .get(&server_id)
            .cloned()
            .unwrap_or_default()
    }
}
