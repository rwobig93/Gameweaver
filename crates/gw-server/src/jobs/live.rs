//! Tells the people who watch job runs what happens: `jobs` carries the start, the stages and the
//! end of every run, `job:{run_id}` everything about one of them.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use gw_db::repo::job_run_log::{JobLogRow, dropped};
use gw_db::repo::job_runs::{JobRunRow, outcome};
use gw_protocol::browser::{EventPayload, JobLogLevel, JobLogLine, JobRunEvent};

use super::progress::Report;
use crate::events::bus::MAX_PAYLOAD_BYTES;
use crate::events::{EventBus, Topic};

/// Serialized size of the lines in one event, which leaves room for the message around them.
const MAX_LINES_BYTES: usize = MAX_PAYLOAD_BYTES - 1024;

/// Publishes on the event bus once one is attached.
#[derive(Debug, Clone, Default)]
pub(super) struct Live {
    bus: Arc<OnceLock<Arc<EventBus>>>,
}

impl Live {
    pub(super) fn attach(&self, bus: Arc<EventBus>) {
        let _ = self.bus.set(bus);
    }

    /// `run` started or ended.
    pub(super) fn changed(&self, run: &JobRunRow) {
        let event = event_of(run);
        self.publish(&Topic::job(&run.id), true, event.clone());
        self.publish(&Topic::jobs(), false, event);
    }

    /// The run `id` of `job` got further.
    pub(super) fn progressed(&self, id: &str, job: &str, report: &Report) {
        let topic = Topic::job(id);
        for lines in batches(&report.lines) {
            self.publish(&topic, true, EventPayload::JobLog { lines });
        }
        let run = &report.progress;
        let event = EventPayload::JobRun {
            run: Box::new(JobRunEvent {
                run_id: id.to_owned(),
                job: job.to_owned(),
                outcome: outcome::RUNNING.to_owned(),
                stage: run.stage.clone(),
                done: unsigned(run.done),
                total: run.total.map(unsigned),
                message: run.message.clone(),
                counters: report.counters.clone(),
                log_lines: unsigned(run.log_lines),
                log_dropped: unsigned(dropped(run.log_lines)),
                at: run.at.clone(),
            }),
        };
        if report.new_stage {
            self.publish(&Topic::jobs(), false, event.clone());
        }
        self.publish(&topic, true, event);
    }

    fn publish(&self, topic: &Topic, only_known: bool, payload: EventPayload) {
        let Some(bus) = self.bus.get() else {
            return;
        };
        let sent = if only_known {
            bus.publish_known(topic, payload).map(|_| ())
        } else {
            bus.publish(topic, payload).map(|_| ())
        };
        if let Err(error) = sent {
            tracing::warn!(%error, %topic, "cannot publish a job event");
        }
    }
}

fn event_of(run: &JobRunRow) -> EventPayload {
    let at = run.finished_at.as_ref().unwrap_or(&run.started_at);
    EventPayload::JobRun {
        run: Box::new(JobRunEvent {
            run_id: run.id.clone(),
            job: run.job.clone(),
            outcome: run.outcome.clone(),
            stage: run.stage.clone(),
            done: unsigned(run.done),
            total: run.total.map(unsigned),
            message: run.message.clone(),
            counters: counters_of(run),
            log_lines: unsigned(run.log_lines),
            log_dropped: unsigned(run.log_dropped),
            at: at.clone(),
        }),
    }
}

/// The counters stored with `run`.
pub(super) fn counters_of(run: &JobRunRow) -> BTreeMap<String, u64> {
    serde_json::from_str(&run.counters).unwrap_or_default()
}

pub(super) fn unsigned(number: i64) -> u64 {
    u64::try_from(number).unwrap_or_default()
}

/// A stored line as it is sent.
pub(super) fn line_of(row: &JobLogRow) -> JobLogLine {
    JobLogLine {
        seq: unsigned(row.seq),
        at: row.at.clone(),
        level: JobLogLevel::parse(&row.level).unwrap_or(JobLogLevel::Info),
        text: row.text.clone(),
    }
}

/// `rows` in parts that fit in one event each.
fn batches(rows: &[JobLogRow]) -> Vec<Vec<JobLogLine>> {
    let mut out: Vec<Vec<JobLogLine>> = Vec::new();
    let mut size = MAX_LINES_BYTES;
    for line in rows.iter().map(line_of) {
        let bytes = serde_json::to_vec(&line).map_or(MAX_LINES_BYTES, |json| json.len() + 1);
        if size + bytes > MAX_LINES_BYTES {
            out.push(Vec::new());
            size = 0;
        }
        size += bytes;
        if let Some(batch) = out.last_mut() {
            batch.push(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_log_is_sent_in_parts_that_the_bus_accepts() {
        let rows: Vec<JobLogRow> = (1..=1000)
            .map(|seq| JobLogRow {
                seq,
                at: "2027-01-01T00:00:00.000Z".to_owned(),
                level: "warning".to_owned(),
                text: "\"".repeat(500),
            })
            .collect();
        let bus = EventBus::new();
        let mut seen = 0;
        for lines in batches(&rows) {
            assert_eq!(lines[0].seq, seen + 1);
            seen = lines.last().unwrap().seq;
            bus.publish(&Topic::job("r"), EventPayload::JobLog { lines })
                .unwrap();
        }
        assert_eq!(seen, 1000);
        assert_eq!(batches(&[]).len(), 0);
    }
}
