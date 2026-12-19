//! The console of one launch: sequence numbers, the in-memory ring Woven replays from, and
//! the rolling `console.log` in `<server_dir>/.gameweaver`.
//!
//! Every line gets the next sequence number, is appended to `console.log` and kept in a ring
//! of the last `ring_lines` lines. Writers never wait for Woven: the IPC connection reads
//! from the ring (or from the log files when it fell behind the ring) at its own pace.
//!
//! Log format, one line per entry: `<seq>\t<o|e>\t<unix ms>\t<text>\n`, after a header line
//! `#gw-console v1 launch=<launch id>`. When `console.log` would pass `max_file_bytes` it
//! becomes `console.log.1` (older files shift up, the oldest is removed). A new launch rolls
//! the previous launch's file over first, so sequence numbers never repeat within a file.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use gw_common::paths::Confined;
use tokio::sync::watch;
use uuid::Uuid;

use crate::protocol::{ConsoleLine, MAX_LINE_BYTES, Stream, console_line_frame_len};
use crate::spec::LogLimits;

/// Name of the active log file.
pub const LOG_FILE: &str = "console.log";
const HEADER_PREFIX: &str = "#gw-console v1 launch=";
// A log line is at most MAX_LINE_BYTES of text plus its prefix; anything longer was not
// written by the shim.
const MAX_LOG_LINE: u64 = 16 * 1024;

/// Unix milliseconds now.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// What the ring holds after a given sequence number.
#[derive(Debug, PartialEq, Eq)]
pub enum RingBatch {
    /// Lines after the cursor, in order, within the byte budget.
    Lines(Vec<ConsoleLine>),
    /// Nothing newer than the cursor yet.
    UpToDate,
    /// The ring starts after the cursor; older lines are only in the log files.
    Behind {
        /// Sequence number of the oldest line in the ring.
        ring_first: u64,
    },
}

struct LogFile {
    dir: Confined,
    file: Option<File>,
    size: u64,
    limits: LogLimits,
    launch_id: Uuid,
}

impl LogFile {
    fn file_name(index: u32) -> String {
        if index == 0 {
            LOG_FILE.to_owned()
        } else {
            format!("{LOG_FILE}.{index}")
        }
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.file = None;
        let last = self.limits.files.saturating_sub(1);
        let exists = |dir: &Confined, name: &str| matches!(dir.kind(name), Ok(Some(_)));
        if exists(&self.dir, &Self::file_name(last)) {
            self.dir
                .remove(&Self::file_name(last))
                .map_err(io::Error::other)?;
        }
        for index in (0..last).rev() {
            let from = Self::file_name(index);
            if exists(&self.dir, &from) {
                self.dir
                    .rename(&from, &Self::file_name(index + 1))
                    .map_err(io::Error::other)?;
            }
        }
        self.open_fresh()
    }

    fn open_fresh(&mut self) -> io::Result<()> {
        let mut file = self.dir.create(LOG_FILE).map_err(io::Error::other)?;
        let header = format!("{HEADER_PREFIX}{}\n", self.launch_id.hyphenated());
        file.write_all(header.as_bytes())?;
        self.size = header.len() as u64;
        self.file = Some(file);
        Ok(())
    }

    fn append(&mut self, line: &ConsoleLine) -> io::Result<()> {
        let stream = match line.stream {
            Stream::Out => 'o',
            Stream::Err => 'e',
        };
        let entry = format!("{}\t{stream}\t{}\t{}\n", line.seq, line.at_ms, line.text);
        if self.size + entry.len() as u64 > self.limits.max_file_bytes || self.file.is_none() {
            self.rotate()?;
        }
        let Some(file) = self.file.as_mut() else {
            return Err(io::Error::other("console log is not open"));
        };
        file.write_all(entry.as_bytes())?;
        self.size += entry.len() as u64;
        Ok(())
    }
}

struct State {
    ring: VecDeque<ConsoleLine>,
    ring_lines: usize,
    last_seq: u64,
    log: Option<LogFile>,
    log_failed: bool,
}

/// The console of one launch, shared by the stdout and stderr readers and the IPC client.
pub struct Console {
    state: Mutex<State>,
    latest: watch::Sender<u64>,
    launch_id: Uuid,
    files: u32,
    dir: Option<Confined>,
}

impl std::fmt::Debug for Console {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Console")
            .field("launch_id", &self.launch_id)
            .field("last_seq", &*self.latest.borrow())
            .finish_non_exhaustive()
    }
}

impl Console {
    /// Opens the console of `launch_id` in `state_dir` (`<server_dir>/.gameweaver`, created
    /// when missing), rolling the previous launch's log over.
    pub fn open(state_dir: &Path, launch_id: Uuid, limits: LogLimits) -> io::Result<Self> {
        let dir = Confined::create_root(state_dir).map_err(io::Error::other)?;
        let mut log = LogFile {
            dir: Confined::open_root(state_dir).map_err(io::Error::other)?,
            file: None,
            size: 0,
            limits,
            launch_id,
        };
        log.rotate()?;
        Ok(Self::build(launch_id, limits, Some(log), Some(dir)))
    }

    /// A console with no log files, for tests of the ring alone.
    pub fn in_memory(launch_id: Uuid, limits: LogLimits) -> Self {
        Self::build(launch_id, limits, None, None)
    }

    fn build(
        launch_id: Uuid,
        limits: LogLimits,
        log: Option<LogFile>,
        dir: Option<Confined>,
    ) -> Self {
        let (latest, _) = watch::channel(0);
        Self {
            state: Mutex::new(State {
                ring: VecDeque::with_capacity(limits.ring_lines.min(1024)),
                ring_lines: limits.ring_lines,
                last_seq: 0,
                log,
                log_failed: false,
            }),
            latest,
            launch_id,
            files: limits.files,
            dir,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while holding the lock leaves consistent data (each push is complete or
        // not started), so a poisoned lock is still usable.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records one line of output and returns its sequence number. `text` is cut to
    /// [`MAX_LINE_BYTES`] on a character boundary.
    pub fn push(&self, stream: Stream, mut text: String) -> u64 {
        truncate_at_boundary(&mut text, MAX_LINE_BYTES);
        let mut state = self.lock();
        state.last_seq += 1;
        let line = ConsoleLine {
            seq: state.last_seq,
            stream,
            at_ms: now_ms(),
            text,
        };
        if let Some(log) = state.log.as_mut() {
            if let Err(error) = log.append(&line) {
                if !state.log_failed {
                    tracing::warn!(%error, "cannot write the console log; keeping lines in memory");
                }
                state.log_failed = true;
            } else {
                state.log_failed = false;
            }
        }
        if state.ring.len() >= state.ring_lines {
            state.ring.pop_front();
        }
        let seq = line.seq;
        state.ring.push_back(line);
        drop(state);
        self.latest.send_replace(seq);
        seq
    }

    /// The last sequence number handed out.
    pub fn last_seq(&self) -> u64 {
        self.lock().last_seq
    }

    /// Wakes up whenever a line is pushed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.latest.subscribe()
    }

    /// Lines after `after` from the ring, filling at most `budget` bytes of frame (always at
    /// least one line when there is one).
    pub fn ring_after(&self, after: u64, budget: usize) -> RingBatch {
        let state = self.lock();
        let Some(first) = state.ring.front().map(|l| l.seq) else {
            return RingBatch::UpToDate;
        };
        if after >= state.last_seq {
            return RingBatch::UpToDate;
        }
        if after + 1 < first {
            return RingBatch::Behind { ring_first: first };
        }
        let skip = usize::try_from(after + 1 - first).unwrap_or(usize::MAX);
        let mut lines = Vec::new();
        let mut used = 0;
        for line in state.ring.iter().skip(skip) {
            let size = console_line_frame_len(line);
            if !lines.is_empty() && used + size > budget {
                break;
            }
            used += size;
            lines.push(line.clone());
        }
        RingBatch::Lines(lines)
    }

    /// A reader over the log files of this launch for lines after `after` and before
    /// `before`, for replay that reaches further back than the ring. `None` without log files.
    pub fn disk_replay(&self, after: u64, before: u64) -> Option<DiskReplay> {
        let dir = self.dir.as_ref()?;
        let mut files = Vec::new();
        for index in (0..self.files).rev() {
            let name = LogFile::file_name(index);
            if let Ok(file) = dir.open_read(&name) {
                files.push(file);
            }
        }
        Some(DiskReplay {
            files: files.into(),
            current: None,
            launch: format!("{HEADER_PREFIX}{}", self.launch_id.hyphenated()),
            after,
            before,
        })
    }
}

/// Reads lines of one launch from the rolled log files, oldest first.
#[derive(Debug)]
pub struct DiskReplay {
    files: VecDeque<File>,
    current: Option<BufReader<File>>,
    launch: String,
    after: u64,
    before: u64,
}

impl DiskReplay {
    /// The next lines, filling at most `budget` bytes of frame; empty when done.
    pub fn next_batch(&mut self, budget: usize) -> Vec<ConsoleLine> {
        let mut lines = Vec::new();
        let mut used = 0;
        loop {
            if self.current.is_none() {
                let Some(file) = self.files.pop_front() else {
                    return lines;
                };
                let mut reader = BufReader::new(file);
                match read_log_line(&mut reader) {
                    Some(header) if header == self.launch => self.current = Some(reader),
                    _ => continue,
                }
            }
            let Some(reader) = self.current.as_mut() else {
                continue;
            };
            let Some(raw) = read_log_line(reader) else {
                self.current = None;
                continue;
            };
            let Some(line) = parse_log_line(&raw) else {
                continue;
            };
            if line.seq >= self.before {
                self.files.clear();
                self.current = None;
                return lines;
            }
            if line.seq <= self.after {
                continue;
            }
            let size = console_line_frame_len(&line);
            used += size;
            self.after = line.seq;
            lines.push(line);
            if used >= budget {
                return lines;
            }
        }
    }
}

fn read_log_line(reader: &mut BufReader<File>) -> Option<String> {
    let mut raw = Vec::new();
    let read = reader
        .by_ref()
        .take(MAX_LOG_LINE)
        .read_until(b'\n', &mut raw)
        .ok()?;
    // A missing newline is a partial or foreign line: stop reading this file.
    if read == 0 || raw.last() != Some(&b'\n') {
        return None;
    }
    raw.pop();
    Some(String::from_utf8_lossy(&raw).into_owned())
}

fn parse_log_line(raw: &str) -> Option<ConsoleLine> {
    let mut parts = raw.splitn(4, '\t');
    let seq = parts.next()?.parse().ok()?;
    let stream = match parts.next()? {
        "o" => Stream::Out,
        "e" => Stream::Err,
        _ => return None,
    };
    let at_ms = parts.next()?.parse().ok()?;
    let mut text = parts.next()?.to_owned();
    truncate_at_boundary(&mut text, MAX_LINE_BYTES);
    Some(ConsoleLine {
        seq,
        stream,
        at_ms,
        text,
    })
}

/// Cuts `text` to at most `max` bytes without splitting a character.
pub fn truncate_at_boundary(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(ring: usize) -> LogLimits {
        LogLimits {
            max_file_bytes: 64 * 1024,
            files: 3,
            ring_lines: ring,
        }
    }

    fn texts(lines: &[ConsoleLine]) -> Vec<(u64, String)> {
        lines.iter().map(|l| (l.seq, l.text.clone())).collect()
    }

    #[test]
    fn ring_replays_in_order_within_budget_and_reports_when_behind() {
        let console = Console::in_memory(Uuid::new_v4(), limits(100));
        for i in 1..=150 {
            assert_eq!(console.push(Stream::Out, format!("line {i}")), i);
        }
        assert_eq!(
            console.ring_after(10, 1 << 20),
            RingBatch::Behind { ring_first: 51 }
        );
        let RingBatch::Lines(lines) = console.ring_after(50, 1 << 20) else {
            panic!("expected lines");
        };
        assert_eq!(lines.len(), 100);
        assert_eq!(lines[0].seq, 51);
        assert!(lines.windows(2).all(|w| w[1].seq == w[0].seq + 1));
        let RingBatch::Lines(small) = console.ring_after(140, 200) else {
            panic!("expected lines");
        };
        assert_eq!(texts(&small)[0], (141, "line 141".to_owned()));
        assert!(small.len() < 10);
        assert_eq!(console.ring_after(150, 1 << 20), RingBatch::UpToDate);
    }

    #[test]
    fn long_lines_are_cut_on_a_character_boundary() {
        let console = Console::in_memory(Uuid::new_v4(), limits(100));
        console.push(Stream::Err, "é".repeat(MAX_LINE_BYTES));
        let RingBatch::Lines(lines) = console.ring_after(0, 1 << 20) else {
            panic!("expected lines");
        };
        assert_eq!(lines[0].text.len(), MAX_LINE_BYTES);
        assert_eq!(lines[0].stream, Stream::Err);
    }

    #[test]
    fn log_rolls_over_and_disk_replay_reads_only_this_launch() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("server").join(".gameweaver");
        let previous = Uuid::new_v4();
        {
            let console = Console::open(&state, previous, limits(100)).unwrap();
            for i in 1..=10 {
                console.push(Stream::Out, format!("old {i}"));
            }
        }
        let launch = Uuid::new_v4();
        let console = Console::open(&state, launch, limits(100)).unwrap();
        let first = std::fs::read_to_string(state.join("console.log.1")).unwrap();
        assert!(first.starts_with(&format!("#gw-console v1 launch={previous}")));

        // 64 KiB files hold about 850 of these lines each, so 4000 lines roll over several times.
        for i in 1..=4000 {
            console.push(Stream::Out, format!("new line {i:05} {}", "x".repeat(40)));
        }
        assert!(state.join("console.log.1").is_file());
        let current = std::fs::read_to_string(state.join("console.log")).unwrap();
        assert!(current.starts_with(&format!("#gw-console v1 launch={launch}\n")));
        assert!(current.ends_with('\n'));

        let mut replay = console.disk_replay(0, 3901).unwrap();
        let mut seen = Vec::new();
        loop {
            let batch = replay.next_batch(8 * 1024);
            if batch.is_empty() {
                break;
            }
            seen.extend(batch);
        }
        assert!(
            seen.iter().all(|l| l.text.starts_with("new line")),
            "old launch leaked"
        );
        assert!(seen.windows(2).all(|w| w[1].seq == w[0].seq + 1));
        assert_eq!(seen.last().unwrap().seq, 3900);
        // Files hold at most 3 x 64 KiB, so the first lines of the launch rolled off disk.
        assert!(seen.first().unwrap().seq > 1);
    }
}
