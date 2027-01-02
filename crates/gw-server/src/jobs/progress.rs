//! What a job tells about its work while it runs: a stage with a count, a message, counters and
//! a log.
//!
//! A job calls [`Progress`], which only changes memory. A task of its own stores what is new, at
//! most once a second. A job that wrote by itself would wait for itself whenever it reports
//! inside a transaction, because SQLite has one connection for writing.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gw_db::repo::job_run_log::{JobLogRow, JobProgressRow, LOG_HEAD, LOG_TAIL};
use gw_protocol::browser::JobLogLevel;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::clock::{Clock, SystemClock, stamp};
use super::filter::TextFilter;
use super::live::Live;
use super::store::JobStore;

/// Longest log line and message, in bytes.
pub const MAX_LINE: usize = 500;
/// Most counters of a run; further ones are ignored.
pub const MAX_COUNTERS: usize = 16;
/// Shortest time between two writes, which a change of the stage may use.
const STAGE_GAP: Duration = Duration::from_millis(200);

/// The handle a job reports through. Cheap to clone; every clone reports for the same run.
///
/// The names of stages and counters are fixed texts in the code. Everything else is filtered, see
/// [`TextFilter`]. A run that reports nothing leaves only its result, so jobs that run often
/// report only when they have something to do.
#[derive(Debug, Clone)]
pub struct Progress {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    state: Mutex<State>,
    filter: TextFilter,
    clock: Arc<dyn Clock>,
    changed: Notify,
    stage_changed: Notify,
}

#[derive(Debug, Default)]
struct State {
    stage: &'static str,
    done: u64,
    total: Option<u64>,
    message: String,
    counters: BTreeMap<&'static str, u64>,
    /// Lines that are not stored yet.
    pending: VecDeque<JobLogRow>,
    /// Number of the last line.
    lines: i64,
    /// Counts the changes and the changes of the stage, and which of them are stored.
    revision: u64,
    stage_revision: u64,
    stored_revision: u64,
    stored_stage_revision: u64,
}

/// What was reported since the last write.
#[derive(Debug)]
pub(super) struct Report {
    pub(super) progress: JobProgressRow,
    pub(super) lines: Vec<JobLogRow>,
    pub(super) counters: BTreeMap<String, u64>,
    /// The stage is another one than in the last report.
    pub(super) new_stage: bool,
    revision: u64,
    stage_revision: u64,
}

impl Progress {
    /// A handle whose texts go through `filter`.
    pub(super) fn new(filter: TextFilter, clock: Arc<dyn Clock>) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::default(),
                filter,
                clock,
                changed: Notify::new(),
                stage_changed: Notify::new(),
            }),
        }
    }

    /// A handle nobody reads, for work that runs outside a job.
    pub fn detached() -> Self {
        Self::new(TextFilter::default(), Arc::new(SystemClock))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        {
            let mut state = self.state();
            change(&mut state);
            state.revision += 1;
        }
        self.shared.changed.notify_one();
    }

    /// Begin the stage `name` with `total` items, when their number is known. Counting starts
    /// over, the message is cleared and the log gets a line.
    pub fn stage(&self, name: &'static str, total: Option<usize>) {
        let line = match total {
            Some(total) => format!("{name}: {total} to do"),
            None => name.to_owned(),
        };
        self.change(|state| {
            state.stage = name;
            state.done = 0;
            state.total = total.map(|total| total as u64);
            state.message.clear();
            state.stage_revision += 1;
        });
        self.shared.stage_changed.notify_one();
        self.log(JobLogLevel::Info, &line);
    }

    /// Count `n` more items of the stage as done.
    pub fn advance(&self, n: usize) {
        self.change(|state| state.done = state.done.saturating_add(n as u64));
    }

    /// Say what the job does now; replaces the message before.
    pub fn message(&self, text: &str) {
        let text = self.shared.filter.clean(text, MAX_LINE);
        self.change(|state| state.message = text);
    }

    /// Add `n` to the counter `key`, such as `added`.
    pub fn count(&self, key: &'static str, n: usize) {
        self.change(|state| {
            if state.counters.len() < MAX_COUNTERS || state.counters.contains_key(key) {
                let count = state.counters.entry(key).or_default();
                *count = count.saturating_add(n as u64);
            }
        });
    }

    /// Add a line to the log.
    pub fn log(&self, level: JobLogLevel, text: &str) {
        let text = self.shared.filter.clean(text, MAX_LINE);
        let at = stamp(self.shared.clock.now());
        self.change(|state| {
            state.lines += 1;
            state.pending.push_back(JobLogRow {
                seq: state.lines,
                at,
                level: level.as_str().to_owned(),
                text,
            });
            // Lines that the log would not keep are not worth waiting for the write either.
            let last_gone = state.lines - LOG_TAIL;
            let first_late = state.pending.iter().position(|line| line.seq > LOG_HEAD);
            if let Some(index) = first_late
                && state.pending[index].seq <= last_gone
            {
                state.pending.remove(index);
            }
        });
    }

    /// Log that something happened.
    pub fn info(&self, text: &str) {
        self.log(JobLogLevel::Info, text);
    }

    /// Log that something went wrong while the run goes on.
    pub fn warn(&self, text: &str) {
        self.log(JobLogLevel::Warning, text);
    }

    /// Log that something failed.
    pub fn error(&self, text: &str) {
        self.log(JobLogLevel::Error, text);
    }

    /// `text` as a result or an error may be shown.
    pub(super) fn clean(&self, text: &str) -> String {
        self.shared.filter.clean(text, MAX_LINE)
    }

    /// Whether the job reported anything.
    pub(super) fn is_used(&self) -> bool {
        self.state().revision > 0
    }

    /// What is not stored yet; `None` when everything is.
    pub(super) fn report(&self) -> Option<Report> {
        let state = self.state();
        if state.revision == state.stored_revision {
            return None;
        }
        let counters: BTreeMap<String, u64> = state
            .counters
            .iter()
            .map(|(key, count)| ((*key).to_owned(), *count))
            .collect();
        let number = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        Some(Report {
            progress: JobProgressRow {
                stage: state.stage.to_owned(),
                done: number(state.done),
                total: state.total.map(number),
                message: state.message.clone(),
                counters: serde_json::to_string(&counters).unwrap_or_else(|_| "{}".to_owned()),
                log_lines: state.lines,
                at: stamp(self.shared.clock.now()),
            },
            lines: state.pending.iter().cloned().collect(),
            counters,
            new_stage: state.stage_revision != state.stored_stage_revision,
            revision: state.revision,
            stage_revision: state.stage_revision,
        })
    }

    /// Forget what `report` held.
    pub(super) fn stored(&self, report: &Report) {
        let mut state = self.state();
        state.stored_revision = report.revision;
        state.stored_stage_revision = report.stage_revision;
        if let Some(last) = report.lines.last() {
            state.pending.retain(|line| line.seq > last.seq);
        }
    }

    async fn stage_change(&self) {
        loop {
            {
                let state = self.state();
                if state.stage_revision != state.stored_stage_revision {
                    return;
                }
            }
            self.shared.stage_changed.notified().await;
        }
    }
}

/// Stores what one run reports and tells the people who watch it.
pub(super) struct Reporter {
    pub(super) run_id: String,
    pub(super) job: String,
    pub(super) progress: Progress,
    pub(super) store: Arc<dyn JobStore>,
    pub(super) live: Live,
    /// Shortest time between two writes.
    pub(super) every: Duration,
}

impl Reporter {
    /// Store what is new until `stop` fires.
    pub(super) async fn run(&self, stop: &CancellationToken) {
        let changed = &self.progress.shared.changed;
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                () = changed.notified() => {}
            }
            if !self.flush().await {
                changed.notify_one();
            }
            let written = Instant::now();
            tokio::select! {
                biased;
                () = stop.cancelled() => return,
                () = tokio::time::sleep_until(written + self.every) => {}
                () = async {
                    tokio::time::sleep_until(written + STAGE_GAP.min(self.every)).await;
                    self.progress.stage_change().await;
                } => {}
            }
        }
    }

    /// Store what is new now; `false` when it has to be tried again.
    pub(super) async fn flush(&self) -> bool {
        let Some(report) = self.progress.report() else {
            return true;
        };
        let saved = self
            .store
            .save_progress(&self.run_id, &report.progress, &report.lines)
            .await;
        match saved {
            Ok(stored) => {
                self.progress.stored(&report);
                // Told only after the write, so whoever misses a line finds it in the database.
                if stored {
                    self.live.progressed(&self.run_id, &self.job, &report);
                }
                true
            }
            Err(error) => {
                tracing::debug!(job = self.job, %error, "cannot store the progress of a job");
                false
            }
        }
    }
}
