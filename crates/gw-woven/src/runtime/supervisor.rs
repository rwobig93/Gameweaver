//! The receiving side of every shim session: turns shim events into observed state, keeps the
//! console tail and readiness signal, settles exits and passes console output on.

use futures_util::future::BoxFuture;
use gw_protocol::event::{ConsoleLine, ConsoleStream};
use gw_shim::protocol::{ConsoleLine as ShimLine, Stream};
use tokio::sync::broadcast;
use uuid::Uuid;

use super::ipc_server::{ShimEvent, ShimEventSink};
use super::state::Observed;
use crate::state::StateStore;

/// Console batches a slow subscriber may fall behind by before it misses some.
const FEED_CAPACITY: usize = 1024;

/// Console output of one server, as the shim delivered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsoleFeed {
    /// New lines; `first_seq` is the shim sequence number of the first.
    Lines {
        /// The server.
        server_id: Uuid,
        /// Shim sequence number of the first line.
        first_seq: u64,
        /// The lines, in order.
        lines: Vec<ConsoleLine>,
    },
    /// Lines `first..=last` are lost (older than the shim's log retention).
    Gap {
        /// The server.
        server_id: Uuid,
        /// First missing sequence number.
        first: u64,
        /// Last missing sequence number.
        last: u64,
    },
}

/// The shim event sink Woven binds the runtime endpoint with.
#[derive(Debug)]
pub struct Supervisor {
    observed: Observed,
    state: StateStore,
    feed: broadcast::Sender<ConsoleFeed>,
}

impl Supervisor {
    /// A sink recording into `observed`; exits clear runtime records in `state`.
    pub fn new(observed: Observed, state: StateStore) -> Self {
        Self {
            observed,
            state,
            feed: broadcast::channel(FEED_CAPACITY).0,
        }
    }

    /// What Woven observes about each launch, shared with the runtime.
    pub fn observed(&self) -> &Observed {
        &self.observed
    }

    /// Every server's console output from now on. A receiver that falls more than
    /// `FEED_CAPACITY` batches behind gets `Lagged` and should replay from the shim.
    pub fn console_feed(&self) -> broadcast::Receiver<ConsoleFeed> {
        self.feed.subscribe()
    }

    /// An exit on `server_id`: a server's primary launch step, or a launch step's channel.
    async fn exited(&self, server_id: Uuid, report: gw_shim::protocol::ExitReport) {
        let key = server_id.to_string();
        let launch = match self.state.runtime.get_channel(&key).await {
            Ok(Some(record)) => Uuid::parse_str(&record.launch_id).ok(),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error, server = %server_id, "cannot read the runtime record of an exited server");
                None
            }
        };
        let Some(launch) = launch.or_else(|| self.observed.get(server_id).map(|(l, _)| l)) else {
            return;
        };
        let crashed = !report.reason.requested();
        tracing::info!(
            server = %server_id,
            step = ?self.observed.step_of(server_id).map(|(_, key)| key),
            reason = report.reason.as_str(),
            code = ?report.code,
            signal = ?report.signal,
            "game server exited"
        );
        self.observed
            .exited(server_id, launch, report.code, crashed);
        if let Err(error) = self.state.runtime.remove_channel(&key).await {
            tracing::warn!(%error, server = %server_id, "cannot clear the runtime record of an exited server");
        }
    }
}

impl ShimEventSink for Supervisor {
    fn deliver(&self, server_id: Uuid, event: ShimEvent) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            match event {
                ShimEvent::Attached {
                    launch_id,
                    shim_version,
                    protocol,
                    shim_pid,
                } => {
                    tracing::info!(server = %server_id, launch = %launch_id, shim_version, protocol, shim_pid, "shim attached");
                }
                ShimEvent::Console(lines) => {
                    let Some(first_seq) = lines.first().map(|l| l.seq) else {
                        return;
                    };
                    let lines: Vec<ConsoleLine> = lines.into_iter().map(console_line).collect();
                    self.observed.console(server_id, &lines);
                    // No subscriber is fine: the shim keeps its log for replay.
                    let _ = self.feed.send(ConsoleFeed::Lines {
                        server_id,
                        first_seq,
                        lines,
                    });
                }
                ShimEvent::Gap { first, last } => {
                    let _ = self.feed.send(ConsoleFeed::Gap {
                        server_id,
                        first,
                        last,
                    });
                }
                ShimEvent::Exited(report) => self.exited(server_id, report).await,
                ShimEvent::Detached { reason } => {
                    tracing::info!(server = %server_id, %reason, "shim detached");
                }
            }
        })
    }

    fn host_warning(&self, server_id: Option<Uuid>, message: String) {
        let outbox = self.state.outbox.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                super::boot::host_warning(&outbox, server_id, message).await;
            });
        } else {
            tracing::warn!(server = ?server_id, "{message}");
        }
    }
}

fn console_line(line: ShimLine) -> ConsoleLine {
    ConsoleLine {
        at: line.at_ms,
        stream: match line.stream {
            Stream::Out => ConsoleStream::Stdout,
            Stream::Err => ConsoleStream::Stderr,
        },
        text: line.text,
    }
}
