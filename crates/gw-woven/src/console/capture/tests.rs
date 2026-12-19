//! The capture pipeline with a recording sink, a scripted launch lookup and replay link.

use gw_protocol::event::ConsoleStream;
use tokio::sync::Semaphore;

use super::*;

/// Records events; with a gate, each write waits for a permit.
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<Event>>,
    gate: Option<Arc<Semaphore>>,
}

impl CaptureSink for Recorder {
    fn write(&self, event: Event) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            if let Some(gate) = &self.gate {
                gate.acquire().await.map_err(|e| e.to_string())?.forget();
            }
            locked(&self.events).push(event);
            Ok(())
        })
    }
}

#[derive(Debug, Default)]
struct Launches(Mutex<HashMap<Uuid, Uuid>>);

impl LaunchLookup for Launches {
    fn launch_of(&self, server_id: Uuid) -> Option<Uuid> {
        locked(&self.0).get(&server_id).copied()
    }
}

#[derive(Debug, Default)]
struct Replays(Mutex<Vec<(Uuid, u64)>>);

impl ReplayLink for Replays {
    fn replay_since(&self, server_id: Uuid, since_seq: u64) -> BoxFuture<'_, Result<(), String>> {
        locked(&self.0).push((server_id, since_seq));
        Box::pin(std::future::ready(Ok(())))
    }
}

struct Rig {
    sink: Arc<Recorder>,
    launches: Arc<Launches>,
    replays: Arc<Replays>,
    capture: ConsoleCapture,
    feed: broadcast::Sender<ConsoleFeed>,
    task: Option<CaptureTask>,
}

fn fast() -> CaptureConfig {
    CaptureConfig {
        flush_interval: Duration::from_millis(10),
        ..CaptureConfig::default()
    }
}

impl Rig {
    fn new(config: CaptureConfig, gate: Option<Arc<Semaphore>>, feed_capacity: usize) -> Self {
        let sink = Arc::new(Recorder {
            gate,
            ..Recorder::default()
        });
        let launches = Arc::new(Launches::default());
        let replays = Arc::new(Replays::default());
        let capture = ConsoleCapture::new(
            Arc::clone(&sink) as Arc<dyn CaptureSink>,
            Arc::clone(&replays) as Arc<dyn ReplayLink>,
            Arc::clone(&launches) as Arc<dyn LaunchLookup>,
            None,
            config,
        );
        let (feed, receiver) = broadcast::channel(feed_capacity);
        let task = Some(capture.spawn(receiver));
        Self {
            sink,
            launches,
            replays,
            capture,
            feed,
            task,
        }
    }

    fn launch(&self, server: Uuid, launch: Uuid) {
        locked(&self.launches.0).insert(server, launch);
    }

    fn lines(&self, server: Uuid, first_seq: u64, texts: &[&str]) {
        let lines = texts
            .iter()
            .map(|t| ConsoleLine {
                at: 1,
                stream: ConsoleStream::Stdout,
                text: (*t).to_owned(),
            })
            .collect();
        self.feed
            .send(ConsoleFeed::Lines {
                server_id: server,
                first_seq,
                lines,
            })
            .unwrap();
    }

    async fn finish(&mut self) -> Vec<Event> {
        if let Some(task) = self.task.take() {
            task.finish().await;
        }
        locked(&self.sink.events).clone()
    }

    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
}

/// Every line forwarded, as (seq, text), in event order.
fn forwarded(events: &[Event], server: Uuid) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    for event in events {
        if let Event::ConsoleLines {
            server_id,
            from_seq,
            lines,
            ..
        } = event
            && *server_id == server
        {
            for (i, line) in lines.iter().enumerate() {
                out.push((from_seq + i as u64, line.text.clone()));
            }
        }
    }
    out
}

fn marks(events: &[Event]) -> Vec<(Uuid, Option<SeqRange>)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ConsoleMark {
                launch_id, lost, ..
            } => Some((*launch_id, *lost)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn lines_are_cleaned_deduplicated_and_marked_per_launch() {
    let mut rig = Rig::new(fast(), None, 64);
    let (server, first, second) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    rig.launch(server, first);
    rig.lines(
        server,
        1,
        &["one\u{7}", "two\u{202E}x", "\u{1B}[31mred\u{1B}[0m"],
    );
    rig.settle().await;
    // A replay repeats lines 2 and 3; only 4 is new.
    rig.lines(server, 2, &["two", "red", "four"]);
    rig.settle().await;
    rig.launch(server, second);
    rig.lines(server, 1, &["new launch"]);
    let events = rig.finish().await;

    assert!(matches!(
        events.first(),
        Some(Event::ConsoleMark { launch_id, lost: None, .. }) if *launch_id == first
    ));
    assert_eq!(marks(&events), [(first, None), (second, None)]);
    assert_eq!(
        forwarded(&events, server),
        [
            (1, "one".to_owned()),
            (2, "twox".to_owned()),
            (3, "\u{1B}[31mred\u{1B}[0m".to_owned()),
            (4, "four".to_owned()),
            (1, "new launch".to_owned()),
        ]
    );
    let second_mark = events
        .iter()
        .position(|e| matches!(e, Event::ConsoleMark { launch_id, .. } if *launch_id == second))
        .unwrap();
    assert!(matches!(
        &events[second_mark + 1],
        Event::ConsoleLines { from_seq: 1, .. }
    ));
}

#[tokio::test]
async fn a_gap_from_the_shim_becomes_a_lost_mark_in_order() {
    let mut rig = Rig::new(fast(), None, 64);
    let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
    rig.launch(server, launch);
    rig.lines(server, 1, &["a", "b"]);
    rig.feed
        .send(ConsoleFeed::Gap {
            server_id: server,
            first: 3,
            last: 9,
        })
        .unwrap();
    rig.lines(server, 10, &["j"]);
    let events = rig.finish().await;
    let kinds: Vec<String> = events
        .iter()
        .map(|e| match e {
            Event::ConsoleMark { lost: None, .. } => "mark".to_owned(),
            Event::ConsoleMark {
                lost: Some(range), ..
            } => format!("lost {}-{}", range.from_seq, range.to_seq),
            Event::ConsoleLines {
                from_seq, lines, ..
            } => format!("lines {from_seq}+{}", lines.len()),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["mark", "lines 1+2", "lost 3-9", "lines 10+1"]);
}

#[tokio::test]
async fn a_burst_stays_within_the_queue_cap_and_reports_what_was_dropped() {
    let gate = Arc::new(Semaphore::new(0));
    let config = CaptureConfig {
        max_queued_lines: 1_000,
        ..fast()
    };
    let mut rig = Rig::new(config, Some(Arc::clone(&gate)), 4096);
    let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
    rig.launch(server, launch);
    let text = "x".repeat(100);
    let mut seq = 1;
    let mut peak = 0;
    while seq <= 10_000 {
        let batch: Vec<&str> = (0..250).map(|_| text.as_str()).collect();
        rig.lines(server, seq, &batch);
        seq += 250;
        tokio::time::sleep(Duration::from_millis(1)).await;
        peak = peak.max(rig.capture.stats().queued_lines);
    }
    rig.settle().await;
    peak = peak.max(rig.capture.stats().queued_lines);
    assert!(peak <= 1_000, "queue grew to {peak} lines");
    let stats = rig.capture.stats();
    assert!(stats.dropped_lines >= 9_000, "{stats:?}");

    gate.add_permits(100_000);
    let events = rig.finish().await;
    let lines = forwarded(&events, server);
    let lost: u64 = marks(&events)
        .iter()
        .filter_map(|(_, lost)| lost.map(|r| r.to_seq - r.from_seq + 1))
        .sum();
    assert!(lost > 0, "no gap mark");
    assert_eq!(lines.len() as u64 + lost, 10_000);
    assert!(lines.windows(2).all(|w| w[0].0 < w[1].0), "out of order");
    // Lost ranges and lines cover 1..=10000 in order, each number once.
    let mut covered = Vec::new();
    for event in &events {
        match event {
            Event::ConsoleMark {
                lost: Some(range), ..
            } => covered.extend(range.from_seq..=range.to_seq),
            Event::ConsoleLines {
                from_seq, lines, ..
            } => {
                covered.extend(*from_seq..from_seq + lines.len() as u64);
            }
            _ => {}
        }
    }
    assert_eq!(covered, (1..=10_000).collect::<Vec<u64>>());
}

#[tokio::test]
async fn after_a_lag_shims_replay_from_the_forwarded_position() {
    let mut rig = Rig::new(fast(), None, 4);
    let (server, launch) = (Uuid::new_v4(), Uuid::new_v4());
    rig.launch(server, launch);
    rig.lines(server, 1, &["1", "2", "3"]);
    rig.settle().await;
    // Twenty batches without yielding overrun the feed of four.
    for n in 4..24 {
        let text = n.to_string();
        rig.lines(server, n, &[text.as_str()]);
    }
    rig.settle().await;
    assert_eq!(*locked(&rig.replays.0), [(server, 3)]);
    // The replay the shim sends: everything after 3, in order.
    let replayed: Vec<String> = (4..24).map(|n| n.to_string()).collect();
    let refs: Vec<&str> = replayed.iter().map(String::as_str).collect();
    rig.lines(server, 4, &refs);
    let events = rig.finish().await;
    let seqs: Vec<u64> = forwarded(&events, server).iter().map(|(s, _)| *s).collect();
    assert_eq!(seqs, (1..24).collect::<Vec<u64>>());
    assert_eq!(marks(&events), [(launch, None)]);
}

#[tokio::test]
async fn finishing_flushes_the_open_batch() {
    let config = CaptureConfig {
        flush_interval: Duration::from_secs(3600),
        ..CaptureConfig::default()
    };
    let mut rig = Rig::new(config, None, 64);
    let server = Uuid::new_v4();
    rig.lines(server, 7, &["late"]);
    let events = rig.finish().await;
    assert_eq!(forwarded(&events, server), [(7, "late".to_owned())]);
    assert_eq!(marks(&events), [(Uuid::nil(), None)]);
}
