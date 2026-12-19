//! The game's standard streams.
//!
//! Output is split into lines of at most [`MAX_LINE_BYTES`] (a longer run without a newline
//! becomes several lines) and pushed to the [`Console`]. Input lines from Woven go through a
//! bounded queue to a writer that holds the game's stdin open for the shim's whole lifetime,
//! so the game never reads end-of-file while Woven is down.

use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::console_log::Console;
use crate::protocol::{MAX_LINE_BYTES, Stream, valid_stdin_line};

/// Lines waiting for the game to read its stdin.
pub const STDIN_QUEUE: usize = 64;

/// Reads `source` until end-of-file and pushes every line to `console`.
pub async fn pump_output<R: AsyncRead + Unpin>(source: R, stream: Stream, console: Arc<Console>) {
    let mut reader = BufReader::with_capacity(16 * 1024, source);
    let mut pending: Vec<u8> = Vec::with_capacity(MAX_LINE_BYTES);
    loop {
        let buf = match reader.fill_buf().await {
            Ok(buf) => buf,
            Err(error) => {
                tracing::debug!(%error, ?stream, "game output closed with an error");
                break;
            }
        };
        if buf.is_empty() {
            break;
        }
        let room = MAX_LINE_BYTES - pending.len();
        let window = &buf[..buf.len().min(room)];
        if let Some(pos) = window.iter().position(|b| *b == b'\n') {
            pending.extend_from_slice(&window[..pos]);
            reader.consume(pos + 1);
            emit(&console, stream, &mut pending);
        } else {
            let taken = window.len();
            pending.extend_from_slice(window);
            reader.consume(taken);
            if pending.len() >= MAX_LINE_BYTES {
                emit(&console, stream, &mut pending);
            }
        }
    }
    if !pending.is_empty() {
        emit(&console, stream, &mut pending);
    }
}

fn emit(console: &Console, stream: Stream, pending: &mut Vec<u8>) {
    if pending.last() == Some(&b'\r') {
        pending.pop();
    }
    let text = String::from_utf8_lossy(pending).into_owned();
    pending.clear();
    console.push(stream, text);
}

/// Sends lines to the game's stdin; cheap to clone.
#[derive(Debug, Clone)]
pub struct StdinSender {
    tx: mpsc::Sender<String>,
}

/// Why a stdin line was not queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StdinError {
    /// The line has a line break or NUL, or is too long.
    #[error("the line is not a single stdin line")]
    Invalid,
    /// The game is not reading its stdin fast enough; the line was dropped.
    #[error("the game's stdin queue is full")]
    Full,
    /// The game's stdin is closed.
    #[error("the game's stdin is closed")]
    Closed,
}

impl StdinSender {
    /// Queues `line` without waiting.
    pub fn send(&self, line: &str) -> Result<(), StdinError> {
        if !valid_stdin_line(line) {
            return Err(StdinError::Invalid);
        }
        self.tx.try_send(line.to_owned()).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => StdinError::Full,
            mpsc::error::TrySendError::Closed(_) => StdinError::Closed,
        })
    }
}

/// Starts the stdin writer for `stdin`. The writer keeps `stdin` open until every sender is
/// dropped, which the supervisor only does when the shim exits.
pub fn stdin_writer<W>(stdin: W) -> (StdinSender, tokio::task::JoinHandle<()>)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (tx, mut rx) = mpsc::channel::<String>(STDIN_QUEUE);
    let task = tokio::spawn(async move {
        let mut stdin = stdin;
        let mut broken = false;
        while let Some(line) = rx.recv().await {
            if broken {
                continue;
            }
            let mut bytes = line.into_bytes();
            bytes.push(b'\n');
            if let Err(error) = async {
                stdin.write_all(&bytes).await?;
                stdin.flush().await
            }
            .await
            {
                tracing::debug!(%error, "the game closed its stdin");
                broken = true;
            }
        }
        drop(stdin);
    });
    (StdinSender { tx }, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console_log::RingBatch;
    use crate::spec::LogLimits;

    fn lines(console: &Console) -> Vec<String> {
        match console.ring_after(0, 1 << 22) {
            RingBatch::Lines(lines) => lines.into_iter().map(|l| l.text).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn output_is_split_at_newlines_and_at_the_line_cap() {
        let console = Arc::new(Console::in_memory(
            uuid::Uuid::new_v4(),
            LogLimits::default(),
        ));
        let mut input = b"first\r\nsecond\n".to_vec();
        input.extend(vec![b'x'; MAX_LINE_BYTES + 10]);
        input.extend_from_slice(b"\nlast without newline");
        pump_output(input.as_slice(), Stream::Out, Arc::clone(&console)).await;
        let got = lines(&console);
        assert_eq!(got[0], "first");
        assert_eq!(got[1], "second");
        assert_eq!(got[2].len(), MAX_LINE_BYTES);
        assert_eq!(got[3], "x".repeat(10));
        assert_eq!(got[4], "last without newline");
        assert_eq!(got.len(), 5);
    }

    #[tokio::test]
    async fn stdin_lines_are_validated_and_written_with_a_newline() {
        let (client, mut server) = tokio::io::duplex(1024);
        let (sender, task) = stdin_writer(client);
        assert_eq!(sender.send("a\nb"), Err(StdinError::Invalid));
        sender.send("say hello").unwrap();
        drop(sender);
        task.await.unwrap();
        let mut out = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut server, &mut out)
            .await
            .unwrap();
        assert_eq!(out, "say hello\n");
    }

    #[tokio::test]
    async fn a_full_queue_drops_instead_of_blocking() {
        // A writer whose reader never reads: the pipe buffer fills, then the queue.
        let (client, _server) = tokio::io::duplex(8);
        let (sender, _task) = stdin_writer(client);
        let mut full = false;
        for _ in 0..(STDIN_QUEUE * 4) {
            if sender.send("0123456789") == Err(StdinError::Full) {
                full = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(full);
    }
}
