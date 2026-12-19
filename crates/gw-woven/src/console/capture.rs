//! Console capture: turns the shim console feed into `console_mark` and `console_lines`
//! events for the server.
//!
//! The runtime endpoint hands every console line to the [`Supervisor`], which broadcasts it on
//! its console feed; the shim's sequence numbers start at 1 for every launch. Capture:
//!
//! - cleans every line ([`clean_line`]: control characters, escape sequences other than
//!   colours and bidi controls go; the 4 KiB line cap is applied again);
//! - drops lines it already forwarded (a replay repeats them) and, per server, sends a
//!   `console_mark` naming the launch before the first lines after a launch change or a Woven
//!   start, so the server can tell a new launch from a replay;
//! - batches lines per server every [`CaptureConfig::flush_interval`] or
//!   [`CaptureConfig::batch_lines`] lines;
//! - queues batches for the outbox in a bounded queue; when writing falls behind and the queue
//!   is over [`CaptureConfig::max_queued_lines`], the oldest batches are dropped and replaced
//!   by a `console_mark` with the lost range;
//! - after a `Lagged` feed asks each shim to replay from the last line it forwarded.
//!
//! The runtime endpoint stores the console position it delivered, so after a Woven restart
//! each shim replays the lines written while Woven was down. Lines that were delivered and
//! not yet written to the outbox when Woven stops are flushed on [`CaptureTask::finish`].
//! Batches are queued as droppable as metrics: under the outbox cap they go before events.
//!
//! [`Supervisor`]: crate::runtime::supervisor::Supervisor

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use gw_protocol::console::clean_line;
use gw_protocol::envelope::Body;
use gw_protocol::event::{ConsoleLine, Event, SeqRange};
use gw_protocol::limits::{MAX_CONSOLE_BATCH, MAX_CONSOLE_LINE_BYTES, Validate};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::exec::OutboxWriter;
use crate::runtime::ipc_server::IpcHandle;
use crate::runtime::state::Observed;
use crate::runtime::supervisor::ConsoleFeed;
use crate::state::{Outbox, OutboxClass, StateStore, unix_now};

/// Limits of the capture pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureConfig {
    /// Longest a line waits in a server's batch.
    pub flush_interval: Duration,
    /// Most lines in one batch.
    pub batch_lines: usize,
    /// Most text bytes in one batch, so a batch stays well under the frame cap.
    pub batch_bytes: usize,
    /// Most lines waiting for the outbox, over all servers.
    pub max_queued_lines: usize,
    /// Most text bytes waiting for the outbox, over all servers.
    pub max_queued_bytes: usize,
    /// How long after a lag out-of-order output waits for the replay asked for.
    pub replay_wait: Duration,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            flush_interval: Duration::from_millis(250),
            batch_lines: MAX_CONSOLE_BATCH,
            batch_bytes: 256 * 1024,
            max_queued_lines: 5_000,
            max_queued_bytes: 8 * 1024 * 1024,
            replay_wait: Duration::from_secs(5),
        }
    }
}

/// The launch a server's shim runs now, as the runtime observes it.
pub trait LaunchLookup: fmt::Debug + Send + Sync + 'static {
    /// The current launch of `server_id` (a server id or a launch step's channel).
    fn launch_of(&self, server_id: Uuid) -> Option<Uuid>;

    /// The server and step key a launch step's channel belongs to; `None` for a server id
    /// (the primary step).
    fn step_of(&self, _channel: Uuid) -> Option<(Uuid, String)> {
        None
    }
}

impl LaunchLookup for Observed {
    fn launch_of(&self, server_id: Uuid) -> Option<Uuid> {
        self.get(server_id).map(|(launch, _)| launch)
    }

    fn step_of(&self, channel: Uuid) -> Option<(Uuid, String)> {
        Observed::step_of(self, channel)
    }
}

/// Asks a shim to send its console again from a position.
pub trait ReplayLink: fmt::Debug + Send + Sync + 'static {
    /// Every line of `server_id` after `since_seq` again.
    fn replay_since(&self, server_id: Uuid, since_seq: u64) -> BoxFuture<'_, Result<(), String>>;
}

impl ReplayLink for IpcHandle {
    fn replay_since(&self, server_id: Uuid, since_seq: u64) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            Self::replay_since(self, server_id, since_seq)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

/// Where capture writes its events.
pub trait CaptureSink: Send + Sync + 'static {
    /// Queue `event` for the server.
    fn write(&self, event: Event) -> BoxFuture<'_, Result<(), String>>;
}

/// The outbox: the state store before the executor runs, then its writer, which also wakes
/// the pump.
enum OutboxSink {
    Store(Outbox),
    Writer(OutboxWriter),
}

/// Capture's sink in Woven: the outbox, attached to the executor's writer once it runs.
pub struct OutboxTarget {
    sink: Mutex<OutboxSink>,
}

impl fmt::Debug for OutboxTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboxTarget").finish_non_exhaustive()
    }
}

impl OutboxTarget {
    /// Writes into `state`'s outbox until [`OutboxTarget::attach`].
    pub fn new(state: &StateStore) -> Self {
        Self {
            sink: Mutex::new(OutboxSink::Store(state.outbox.clone())),
        }
    }

    /// Write through the executor's writer from now on.
    pub fn attach(&self, writer: OutboxWriter) {
        *locked(&self.sink) = OutboxSink::Writer(writer);
    }
}

impl CaptureSink for OutboxTarget {
    fn write(&self, event: Event) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let body = Body::Event(event);
            let writer = match &*locked(&self.sink) {
                OutboxSink::Writer(writer) => Ok(writer.clone()),
                OutboxSink::Store(outbox) => Err(outbox.clone()),
            };
            match writer {
                Ok(writer) => writer
                    .push(OutboxClass::Metric, &body)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                Err(outbox) => {
                    let json = serde_json::to_string(&body).map_err(|e| e.to_string())?;
                    outbox
                        .push(OutboxClass::Metric, &json, unix_now())
                        .await
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }
            }
        })
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One queued event.
#[derive(Debug)]
enum Item {
    Mark {
        server_id: Uuid,
        launch_id: Uuid,
        lost: Option<SeqRange>,
    },
    Lines {
        server_id: Uuid,
        launch_id: Uuid,
        from_seq: u64,
        lines: Vec<ConsoleLine>,
        bytes: usize,
    },
}

impl Item {
    /// The event for the server; output of a launch step's channel names its server and step.
    fn into_event(self, launches: &dyn LaunchLookup) -> Event {
        let target = |channel: Uuid| match launches.step_of(channel) {
            Some((server_id, step)) => (server_id, Some(step)),
            None => (channel, None),
        };
        match self {
            Self::Mark {
                server_id,
                launch_id,
                lost,
            } => {
                let (server_id, step) = target(server_id);
                Event::ConsoleMark {
                    server_id,
                    launch_id,
                    lost,
                    step,
                }
            }
            Self::Lines {
                server_id,
                from_seq,
                lines,
                ..
            } => {
                let (server_id, step) = target(server_id);
                Event::ConsoleLines {
                    server_id,
                    from_seq,
                    lines,
                    step,
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct Queue {
    items: VecDeque<Item>,
    lines: usize,
    bytes: usize,
    closed: bool,
    dropped_lines: u64,
}

impl Queue {
    fn push(&mut self, item: Item, config: &CaptureConfig) {
        if let Item::Lines { lines, bytes, .. } = &item {
            self.lines += lines.len();
            self.bytes += bytes;
        }
        self.items.push_back(item);
        while self.lines > config.max_queued_lines || self.bytes > config.max_queued_bytes {
            if !self.drop_oldest_batch() {
                break;
            }
        }
    }

    /// Replaces the oldest batch with a mark of what it held; `false` when none is left.
    fn drop_oldest_batch(&mut self) -> bool {
        let Some(at) = self
            .items
            .iter()
            .position(|i| matches!(i, Item::Lines { .. }))
        else {
            return false;
        };
        let Some(Item::Lines {
            server_id,
            launch_id,
            from_seq,
            lines,
            bytes,
        }) = self.items.remove(at)
        else {
            return false;
        };
        self.lines -= lines.len();
        self.bytes -= bytes;
        self.dropped_lines += lines.len() as u64;
        let to_seq = from_seq + lines.len() as u64 - 1;
        // Merge with a mark of the lines dropped just before, so a long overload yields one.
        if let Some(Item::Mark {
            server_id: s,
            launch_id: l,
            lost: Some(range),
        }) = at.checked_sub(1).and_then(|i| self.items.get_mut(i))
            && *s == server_id
            && *l == launch_id
            && range.to_seq + 1 == from_seq
        {
            range.to_seq = to_seq;
            return true;
        }
        self.items.insert(
            at,
            Item::Mark {
                server_id,
                launch_id,
                lost: Some(SeqRange { from_seq, to_seq }),
            },
        );
        true
    }

    fn pop(&mut self) -> Option<Item> {
        let item = self.items.pop_front()?;
        if let Item::Lines { lines, bytes, .. } = &item {
            self.lines -= lines.len();
            self.bytes -= bytes;
        }
        Some(item)
    }
}

/// Per-server position and the batch being filled.
#[derive(Debug)]
struct Stream {
    launch_id: Uuid,
    last_seq: u64,
    pending: Vec<ConsoleLine>,
    pending_from: u64,
    pending_bytes: usize,
    /// A replay was asked for after a lag: until it arrives (or this passes), lines that do
    /// not follow on are skipped instead of counted as lost, because the replay repeats them.
    awaiting_replay: Option<Instant>,
}

impl Stream {
    const fn new(launch_id: Uuid) -> Self {
        Self {
            launch_id,
            last_seq: 0,
            pending: Vec::new(),
            pending_from: 0,
            pending_bytes: 0,
            awaiting_replay: None,
        }
    }

    /// Whether output starting at `first_seq` is to be skipped while a replay is awaited.
    fn skip_for_replay(&mut self, first_seq: u64) -> bool {
        let Some(until) = self.awaiting_replay else {
            return false;
        };
        if first_seq <= self.last_seq + 1 || Instant::now() >= until {
            self.awaiting_replay = None;
            return false;
        }
        true
    }
}

struct Inner {
    sink: Arc<dyn CaptureSink>,
    replay: Arc<dyn ReplayLink>,
    launches: Arc<dyn LaunchLookup>,
    state: Option<StateStore>,
    config: CaptureConfig,
    queue: Mutex<Queue>,
    queued: Notify,
}

/// The capture pipeline; cheap to clone.
#[derive(Clone)]
pub struct ConsoleCapture {
    inner: Arc<Inner>,
}

impl fmt::Debug for ConsoleCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConsoleCapture")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

/// Counters of the capture queue, for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureStats {
    /// Lines waiting for the outbox.
    pub queued_lines: usize,
    /// Text bytes waiting for the outbox.
    pub queued_bytes: usize,
    /// Lines dropped because writing fell behind.
    pub dropped_lines: u64,
}

impl ConsoleCapture {
    /// A pipeline writing to `sink`, replaying through `replay` and reading launches from
    /// `launches`. With `state`, a lagging feed also replays servers it has not seen yet.
    pub fn new(
        sink: Arc<dyn CaptureSink>,
        replay: Arc<dyn ReplayLink>,
        launches: Arc<dyn LaunchLookup>,
        state: Option<StateStore>,
        config: CaptureConfig,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                sink,
                replay,
                launches,
                state,
                config,
                queue: Mutex::new(Queue::default()),
                queued: Notify::new(),
            }),
        }
    }

    /// The queue's counters now.
    pub fn stats(&self) -> CaptureStats {
        let queue = locked(&self.inner.queue);
        CaptureStats {
            queued_lines: queue.lines,
            queued_bytes: queue.bytes,
            dropped_lines: queue.dropped_lines,
        }
    }

    /// Starts reading `feed`. Subscribe to the feed before shims can attach, so no replayed
    /// line is broadcast before capture listens.
    pub fn spawn(&self, feed: broadcast::Receiver<ConsoleFeed>) -> CaptureTask {
        let stop = CancellationToken::new();
        let collector = Collector {
            inner: Arc::clone(&self.inner),
            streams: HashMap::new(),
        };
        let collect = tokio::spawn(collector.run(feed, stop.clone()));
        let write = tokio::spawn(write_loop(Arc::clone(&self.inner)));
        CaptureTask {
            stop,
            collect,
            write,
        }
    }
}

/// The running pipeline.
#[derive(Debug)]
pub struct CaptureTask {
    stop: CancellationToken,
    collect: JoinHandle<()>,
    write: JoinHandle<()>,
}

impl CaptureTask {
    /// Takes what the feed still holds, flushes every batch and waits until the queue is
    /// written. Call after the runtime endpoint stopped, so the last lines are in the feed.
    pub async fn finish(self) {
        self.stop.cancel();
        let _ = self.collect.await;
        let _ = self.write.await;
    }

    /// Runs `ipc` to its end, then finishes capture: the endpoint's last deliveries are
    /// written before Woven closes its state.
    pub fn after(self, ipc: JoinHandle<()>) -> JoinHandle<()> {
        tokio::spawn(async move {
            let _ = ipc.await;
            self.finish().await;
        })
    }
}

struct Collector {
    inner: Arc<Inner>,
    streams: HashMap<Uuid, Stream>,
}

impl Collector {
    async fn run(mut self, mut feed: broadcast::Receiver<ConsoleFeed>, stop: CancellationToken) {
        use broadcast::error::{RecvError, TryRecvError};
        let mut tick = tokio::time::interval(self.inner.config.flush_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                received = feed.recv() => match received {
                    Ok(item) => self.on_feed(item),
                    Err(RecvError::Lagged(missed)) => self.on_lagged(missed).await,
                    Err(RecvError::Closed) => break,
                },
                _ = tick.tick() => self.flush_all(),
            }
        }
        loop {
            match feed.try_recv() {
                Ok(item) => self.on_feed(item),
                Err(TryRecvError::Lagged(_)) => {}
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        self.flush_all();
        locked(&self.inner.queue).closed = true;
        self.inner.queued.notify_one();
    }

    fn on_feed(&mut self, item: ConsoleFeed) {
        match item {
            ConsoleFeed::Lines {
                server_id,
                first_seq,
                lines,
            } => self.on_lines(server_id, first_seq, lines),
            ConsoleFeed::Gap {
                server_id,
                first,
                last,
            } => self.on_gap(server_id, first, last),
        }
    }

    /// The stream of `server_id` for its current launch; a new launch flushes the old one and
    /// queues a mark for the new one.
    fn stream(&mut self, server_id: Uuid) -> &mut Stream {
        let launch_id = self
            .inner
            .launches
            .launch_of(server_id)
            .unwrap_or_else(Uuid::nil);
        let current = self.streams.get(&server_id).map(|s| s.launch_id);
        if current != Some(launch_id) {
            if current.is_some() {
                self.flush(server_id);
            }
            self.streams.insert(server_id, Stream::new(launch_id));
            self.enqueue(Item::Mark {
                server_id,
                launch_id,
                lost: None,
            });
        }
        self.streams
            .entry(server_id)
            .or_insert_with(|| Stream::new(launch_id))
    }

    fn on_lines(&mut self, server_id: Uuid, first_seq: u64, lines: Vec<ConsoleLine>) {
        let config = self.inner.config;
        if self.stream(server_id).skip_for_replay(first_seq) {
            return;
        }
        for (this, line) in (first_seq..).zip(lines) {
            let Some(stream) = self.streams.get_mut(&server_id) else {
                return;
            };
            if this <= stream.last_seq {
                continue;
            }
            if stream.last_seq > 0 && this > stream.last_seq + 1 {
                let (launch_id, from_seq) = (stream.launch_id, stream.last_seq + 1);
                self.flush(server_id);
                self.enqueue(Item::Mark {
                    server_id,
                    launch_id,
                    lost: Some(SeqRange {
                        from_seq,
                        to_seq: this - 1,
                    }),
                });
            }
            let text = clean_line(&line.text, MAX_CONSOLE_LINE_BYTES);
            let Some(stream) = self.streams.get_mut(&server_id) else {
                return;
            };
            if stream.pending.is_empty() {
                stream.pending_from = this;
            }
            stream.pending_bytes += text.len();
            stream.pending.push(ConsoleLine { text, ..line });
            stream.last_seq = this;
            if stream.pending.len() >= config.batch_lines
                || stream.pending_bytes >= config.batch_bytes
            {
                self.flush(server_id);
            }
        }
    }

    fn on_gap(&mut self, server_id: Uuid, first: u64, last: u64) {
        let stream = self.stream(server_id);
        let launch_id = stream.launch_id;
        if last <= stream.last_seq || first == 0 || last < first || stream.skip_for_replay(first) {
            return;
        }
        let from_seq = first.max(stream.last_seq + 1);
        stream.last_seq = last;
        self.flush(server_id);
        self.enqueue(Item::Mark {
            server_id,
            launch_id,
            lost: Some(SeqRange {
                from_seq,
                to_seq: last,
            }),
        });
    }

    /// Lines were missed: ask every shim to replay from what was forwarded. Servers capture has
    /// not heard from replay from the start; the server drops what it already has.
    async fn on_lagged(&mut self, missed: u64) {
        tracing::warn!(
            missed,
            "console capture fell behind; asking shims to replay"
        );
        self.flush_all();
        let mut positions: Vec<(Uuid, u64)> = self
            .streams
            .iter()
            .map(|(id, s)| (*id, s.last_seq))
            .collect();
        if let Some(state) = &self.inner.state {
            match state.servers.list().await {
                Ok(servers) => {
                    for server in servers {
                        if let Ok(id) = Uuid::parse_str(&server.server_id)
                            && !self.streams.contains_key(&id)
                        {
                            positions.push((id, 0));
                        }
                    }
                }
                Err(error) => tracing::warn!(%error, "cannot list servers to replay their console"),
            }
        }
        let until = Instant::now() + self.inner.config.replay_wait;
        for (server_id, since) in positions {
            match self.inner.replay.replay_since(server_id, since).await {
                Ok(()) => self.stream(server_id).awaiting_replay = Some(until),
                Err(error) => tracing::debug!(server = %server_id, %error, "no console replay"),
            }
        }
    }

    fn flush(&mut self, server_id: Uuid) {
        let Some(stream) = self.streams.get_mut(&server_id) else {
            return;
        };
        if stream.pending.is_empty() {
            return;
        }
        let item = Item::Lines {
            server_id,
            launch_id: stream.launch_id,
            from_seq: stream.pending_from,
            lines: std::mem::take(&mut stream.pending),
            bytes: std::mem::take(&mut stream.pending_bytes),
        };
        self.enqueue(item);
    }

    fn flush_all(&mut self) {
        let ids: Vec<Uuid> = self.streams.keys().copied().collect();
        for id in ids {
            self.flush(id);
        }
    }

    fn enqueue(&self, item: Item) {
        locked(&self.inner.queue).push(item, &self.inner.config);
        self.inner.queued.notify_one();
    }
}

async fn write_loop(inner: Arc<Inner>) {
    loop {
        let item = {
            let mut queue = locked(&inner.queue);
            match queue.pop() {
                Some(item) => Some(item),
                None if queue.closed => return,
                None => None,
            }
        };
        let Some(item) = item else {
            inner.queued.notified().await;
            continue;
        };
        let event = item.into_event(inner.launches.as_ref());
        if let Err(error) = event.validate() {
            tracing::warn!(%error, "dropping an invalid console event");
            continue;
        }
        if let Err(error) = inner.sink.write(event).await {
            tracing::warn!(%error, "cannot queue console output for the server");
        }
    }
}

#[cfg(test)]
#[path = "capture/tests.rs"]
mod tests;
