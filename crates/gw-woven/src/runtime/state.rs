//! What Woven observes about each server's current launch, in memory: its phase, a reported
//! condition, the last console lines and the readiness signal. The runtime record in
//! `runtime.db` stays the durable identity; this is rebuilt on attach.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gw_protocol::event::ConsoleLine;
use gw_protocol::limits::MAX_CRASH_TAIL_LINES;
use tokio::sync::watch;
use uuid::Uuid;

use super::readiness::{LogPattern, ReadySignal};
use super::{ActualState, Condition};

/// The phase of a server's latest launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Launched; readiness not reached yet.
    Starting,
    /// Readiness reached.
    Ready,
    /// A stop or kill is in progress.
    Stopping,
    /// The launch ended.
    Ended {
        /// Exit code, when the game exited with one.
        exit_code: Option<i32>,
        /// Whether it ended without a stop request.
        crashed: bool,
    },
}

impl Phase {
    /// Whether the launch is still running.
    pub const fn is_alive(self) -> bool {
        !matches!(self, Self::Ended { .. })
    }

    /// The runtime state of this phase.
    pub const fn actual(self) -> ActualState {
        match self {
            Self::Starting => ActualState::Starting,
            Self::Ready => ActualState::Running,
            Self::Stopping => ActualState::Stopping,
            Self::Ended {
                exit_code,
                crashed: true,
            } => ActualState::Crashed { exit_code },
            Self::Ended { crashed: false, .. } => ActualState::Stopped,
        }
    }
}

#[derive(Debug)]
struct Slot {
    launch_id: Uuid,
    phase: Phase,
    condition: Option<Condition>,
    players: Option<(u32, u32)>,
    tail: VecDeque<ConsoleLine>,
    patterns: Vec<LogPattern>,
    signal: Arc<ReadySignal>,
}

/// One launch step besides the primary: its key and the channel its launch is observed
/// under (slots are keyed by the server id for the primary and by the channel for others).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepSlot {
    /// Launch step key.
    pub key: String,
    /// The step's runtime channel ([`gw_protocol::launch::step_channel`]).
    pub channel: Uuid,
}

#[derive(Debug, Default)]
struct Steps {
    /// Non-primary steps of each server's current launch set, in start order.
    sets: HashMap<Uuid, Vec<StepSlot>>,
    /// Channel to server and step key.
    channels: HashMap<Uuid, (Uuid, String)>,
}

/// Every server's observed launch. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Observed {
    slots: Arc<Mutex<HashMap<Uuid, Slot>>>,
    steps: Arc<Mutex<Steps>>,
    changes: Arc<watch::Sender<u64>>,
}

impl Default for Observed {
    fn default() -> Self {
        Self {
            slots: Arc::default(),
            steps: Arc::default(),
            changes: Arc::new(watch::channel(0).0),
        }
    }
}

impl Observed {
    fn slots(&self) -> MutexGuard<'_, HashMap<Uuid, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn step_table(&self) -> MutexGuard<'_, Steps> {
        self.steps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records the non-primary steps of `server_id`'s launch set, replacing earlier ones. An
    /// empty list is a single-step server.
    pub fn set_steps(&self, server_id: Uuid, steps: Vec<StepSlot>) {
        let mut table = self.step_table();
        if let Some(old) = table.sets.remove(&server_id) {
            for step in old {
                table.channels.remove(&step.channel);
            }
        }
        for step in &steps {
            table
                .channels
                .insert(step.channel, (server_id, step.key.clone()));
        }
        if !steps.is_empty() {
            table.sets.insert(server_id, steps);
        }
        drop(table);
        self.changed();
    }

    /// Adds one step to `server_id`'s set when it is not there yet (a step re-attached on
    /// its own).
    pub fn add_step(&self, server_id: Uuid, step: StepSlot) {
        let mut table = self.step_table();
        table
            .channels
            .insert(step.channel, (server_id, step.key.clone()));
        let set = table.sets.entry(server_id).or_default();
        if !set.iter().any(|s| s.channel == step.channel) {
            set.push(step);
        }
    }

    /// The non-primary steps of `server_id`'s launch set, in start order.
    pub fn steps(&self, server_id: Uuid) -> Vec<StepSlot> {
        self.step_table()
            .sets
            .get(&server_id)
            .cloned()
            .unwrap_or_default()
    }

    /// The server and step key of a launch step's channel.
    pub fn step_of(&self, channel: Uuid) -> Option<(Uuid, String)> {
        self.step_table().channels.get(&channel).cloned()
    }

    /// Keys of `server_id`'s non-primary steps that are not running, in start order.
    pub fn degraded(&self, server_id: Uuid) -> Vec<String> {
        let steps = self.steps(server_id);
        if steps.is_empty() {
            return Vec::new();
        }
        let slots = self.slots();
        steps
            .into_iter()
            .filter(|s| {
                !slots
                    .get(&s.channel)
                    .is_some_and(|slot| slot.phase.is_alive())
            })
            .map(|s| s.key)
            .collect()
    }

    fn changed(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// A receiver that sees every change of phase or condition.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Tracks a new launch of `server_id` in `phase`, replacing any earlier one, and returns
    /// the signal the console sets when a line matches one of `patterns`.
    pub fn begin(
        &self,
        server_id: Uuid,
        launch_id: Uuid,
        phase: Phase,
        patterns: Vec<LogPattern>,
    ) -> Arc<ReadySignal> {
        let signal = Arc::new(ReadySignal::default());
        self.slots().insert(
            server_id,
            Slot {
                launch_id,
                phase,
                condition: None,
                players: None,
                tail: VecDeque::new(),
                patterns,
                signal: Arc::clone(&signal),
            },
        );
        self.changed();
        signal
    }

    /// The launch and phase of `server_id`, if tracked.
    pub fn get(&self, server_id: Uuid) -> Option<(Uuid, Phase)> {
        self.slots()
            .get(&server_id)
            .map(|slot| (slot.launch_id, slot.phase))
    }

    /// Moves launch `launch_id` of `server_id` to `phase`; ignored for another launch and
    /// for one that already ended. Returns whether it moved.
    pub fn set_phase(&self, server_id: Uuid, launch_id: Uuid, phase: Phase) -> bool {
        let moved = {
            let mut slots = self.slots();
            match slots.get_mut(&server_id) {
                Some(slot) if slot.launch_id == launch_id && slot.phase.is_alive() => {
                    let moved = slot.phase != phase;
                    slot.phase = phase;
                    if !phase.is_alive() || phase == Phase::Stopping {
                        slot.condition = None;
                    }
                    moved
                }
                _ => false,
            }
        };
        if moved {
            self.changed();
        }
        moved
    }

    /// Ends whatever launch of `server_id` is tracked (a stop or kill that finished without
    /// an exit report, or the server found gone).
    pub fn end(&self, server_id: Uuid, exit_code: Option<i32>, crashed: bool) {
        let moved = {
            let mut slots = self.slots();
            match slots.get_mut(&server_id) {
                Some(slot) if slot.phase.is_alive() => {
                    slot.phase = Phase::Ended { exit_code, crashed };
                    slot.condition = None;
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.changed();
        }
    }

    /// Ends launch `launch_id` of `server_id` from its exit report.
    pub fn exited(&self, server_id: Uuid, launch_id: Uuid, exit_code: Option<i32>, crashed: bool) {
        let moved = {
            let mut slots = self.slots();
            match slots.get_mut(&server_id) {
                Some(slot) if slot.launch_id == launch_id && slot.phase.is_alive() => {
                    // A stop in progress makes any exit a requested one.
                    let crashed = crashed && slot.phase != Phase::Stopping;
                    slot.phase = Phase::Ended { exit_code, crashed };
                    slot.condition = None;
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.changed();
        }
    }

    /// Forgets an ended crash, so the server reads as stopped (a user stop of a crashed
    /// server).
    pub fn settle(&self, server_id: Uuid) {
        let moved = {
            let mut slots = self.slots();
            match slots.get_mut(&server_id) {
                Some(slot) if matches!(slot.phase, Phase::Ended { crashed: true, .. }) => {
                    slot.phase = Phase::Ended {
                        exit_code: None,
                        crashed: false,
                    };
                    true
                }
                _ => false,
            }
        };
        if moved {
            self.changed();
        }
    }

    /// Forgets `server_id` (a launch that failed before it ran).
    pub fn forget(&self, server_id: Uuid, launch_id: Uuid) {
        let removed = {
            let mut slots = self.slots();
            if slots
                .get(&server_id)
                .is_some_and(|slot| slot.launch_id == launch_id)
            {
                slots.remove(&server_id);
                true
            } else {
                false
            }
        };
        if removed {
            self.changed();
        }
    }

    /// Sets or clears the condition of a live launch. Returns whether it changed.
    pub fn set_condition(
        &self,
        server_id: Uuid,
        launch_id: Uuid,
        condition: Option<Condition>,
    ) -> bool {
        let changed = {
            let mut slots = self.slots();
            match slots.get_mut(&server_id) {
                Some(slot)
                    if slot.launch_id == launch_id
                        && slot.phase.is_alive()
                        && slot.condition != condition =>
                {
                    slot.condition = condition;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.changed();
        }
        changed
    }

    /// The condition of `server_id`, if any.
    pub fn condition(&self, server_id: Uuid) -> Option<Condition> {
        self.slots().get(&server_id).and_then(|slot| slot.condition)
    }

    /// Records the player count and capacity a query probe found for a live launch; `None`
    /// when the probe got no answer. Ignored for another launch or one that ended.
    pub fn set_players(&self, server_id: Uuid, launch_id: Uuid, players: Option<(u32, u32)>) {
        let mut slots = self.slots();
        if let Some(slot) = slots.get_mut(&server_id)
            && slot.launch_id == launch_id
            && slot.phase.is_alive()
        {
            slot.players = players;
        }
    }

    /// The last player count and capacity a probe found for the live launch of `server_id`.
    pub fn players(&self, server_id: Uuid) -> Option<(u32, u32)> {
        self.slots()
            .get(&server_id)
            .filter(|slot| slot.phase.is_alive())
            .and_then(|slot| slot.players)
    }

    /// Records console lines of `server_id`: keeps the last [`MAX_CRASH_TAIL_LINES`] and sets
    /// the readiness signal when a line matches a pattern.
    pub fn console(&self, server_id: Uuid, lines: &[ConsoleLine]) {
        let mut slots = self.slots();
        let Some(slot) = slots.get_mut(&server_id) else {
            return;
        };
        for line in lines {
            if slot.tail.len() == MAX_CRASH_TAIL_LINES {
                slot.tail.pop_front();
            }
            slot.tail.push_back(line.clone());
        }
        if !slot.patterns.is_empty() && !slot.signal.is_set() {
            let matched = lines
                .iter()
                .any(|line| slot.patterns.iter().any(|p| p.is_match(&line.text)));
            if matched {
                slot.signal.set();
            }
        }
    }

    /// The last console lines of `server_id`, oldest first.
    pub fn tail(&self, server_id: Uuid) -> Vec<ConsoleLine> {
        self.slots()
            .get(&server_id)
            .map_or_else(Vec::new, |slot| slot.tail.iter().cloned().collect())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use gw_protocol::event::ConsoleStream;

    use super::*;

    fn line(text: &str) -> ConsoleLine {
        ConsoleLine {
            at: 0,
            stream: ConsoleStream::Stdout,
            text: text.to_owned(),
        }
    }

    #[test]
    fn phases_belong_to_one_launch() {
        let observed = Observed::default();
        let server = Uuid::new_v4();
        let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
        let mut changes = observed.subscribe();
        observed.begin(server, one, Phase::Starting, Vec::new());
        assert!(changes.has_changed().unwrap());
        changes.mark_unchanged();

        assert!(!observed.set_phase(server, two, Phase::Ready));
        assert!(observed.set_phase(server, one, Phase::Ready));
        assert!(observed.set_condition(server, one, Some(Condition::Unresponsive)));
        assert!(!observed.set_condition(server, one, Some(Condition::Unresponsive)));
        assert_eq!(observed.condition(server), Some(Condition::Unresponsive));

        observed.exited(server, one, Some(3), true);
        assert_eq!(
            observed.get(server).unwrap().1.actual(),
            ActualState::Crashed { exit_code: Some(3) }
        );
        assert_eq!(observed.condition(server), None);
        // Ended launches do not move again.
        assert!(!observed.set_phase(server, one, Phase::Ready));
        observed.settle(server);
        assert_eq!(
            observed.get(server).unwrap().1.actual(),
            ActualState::Stopped
        );
    }

    #[test]
    fn an_exit_during_a_stop_is_not_a_crash() {
        let observed = Observed::default();
        let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
        observed.begin(server, launch, Phase::Ready, Vec::new());
        observed.set_phase(server, launch, Phase::Stopping);
        observed.exited(server, launch, Some(1), true);
        assert_eq!(
            observed.get(server).unwrap().1.actual(),
            ActualState::Stopped
        );
    }

    #[test]
    fn the_console_keeps_a_bounded_tail_and_signals_a_match() {
        let observed = Observed::default();
        let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
        let signal = observed.begin(
            server,
            launch,
            Phase::Starting,
            vec![LogPattern::new("^ready pid=").unwrap()],
        );
        let lines: Vec<ConsoleLine> = (0..60).map(|i| line(&format!("line {i}"))).collect();
        observed.console(server, &lines);
        let tail = observed.tail(server);
        assert_eq!(tail.len(), MAX_CRASH_TAIL_LINES);
        assert_eq!(tail[0].text, "line 10");
        assert!(!signal.is_set());
        observed.console(server, &[line("ready pid=42")]);
        assert!(signal.is_set());
    }
}
