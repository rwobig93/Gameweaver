//! Game server consoles on the server: the live stream, recent history, console input and
//! RCON.
//!
//! - Woven sends `console_mark` and `console_lines` events ([`start`]). Only events from the
//!   server's own host are taken. Lines are cleaned again ([`clean_line`]), lines already seen
//!   for the same launch are dropped (a replay after a Woven restart repeats them), and every
//!   line gets a number that keeps growing across launches. The last [`BUFFER_LINES`] lines per
//!   server stay in memory ([`ConsoleStore`]) and every new line is published on the topic
//!   `console:{id}`, which needs `server.console.read`.
//! - Clients that missed events resume through the event bus (`since_seq` and `epoch` on
//!   subscribe) or fetch the buffer from a line number ([`ConsoleStore::snapshot`]); lost lines
//!   show up as gaps.
//! - Console input ([`send_input`]) and RCON commands ([`run_rcon`]) need
//!   `server.console.write`, a running server on an online host, and are audited with
//!   secret-looking values redacted ([`redact`]); the summary names the first word only.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::http::StatusCode;
use gw_db::repo::commands::CommandRow;
use gw_db::repo::game_servers::GameServerRow;
use gw_protocol::browser::EventPayload;
use gw_protocol::command::{CommandKind, Sensitive};
use gw_protocol::console::{clean_line, is_bidi_control};
use gw_protocol::envelope::Body;
use gw_protocol::event::{ConsoleLine, Event, ResultData, SeqRange};
use gw_protocol::limits::MAX_CONSOLE_LINE_BYTES;
use serde_json::json;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::service::ServerService;
use crate::app::AppState;
use crate::audit::AuditEvent;
use crate::audit::summary::{command_word, label};
use crate::error::ApiError;
use crate::events::{EventBus, Topic};
use crate::rbac::Authz;
use crate::rbac::manage::audit_actor;
use crate::woven::commands::{
    CommandActor, DispatchRefusal, HookFuture, NewCommand, PreDispatchAuthorize, stored_kind,
};
use crate::woven::hub::{Inbound, InboundKind};

/// Console lines kept in memory per server.
pub const BUFFER_LINES: usize = 2_000;
/// Longest console input or RCON command, in bytes.
pub const MAX_INPUT_BYTES: usize = 1024;
/// How long an RCON request waits for the game's reply; Woven gives up after 10 seconds.
pub const RCON_WAIT: Duration = Duration::from_secs(20);
/// Text bytes per published event, so a serialized event stays under the bus payload cap
/// even when escaping triples the size.
const EVENT_TEXT_BYTES: usize = 8 * 1024;
/// Replacement for a redacted value in audit records.
const REDACTED: &str = "[redacted]";
/// Name parts that mark a value as secret in console input.
const SECRET_NAMES: &[&str] = &[
    "pass",
    "pwd",
    "secret",
    "token",
    "apikey",
    "api_key",
    "auth",
    "credential",
];

/// One line of the buffer as the API returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BufferedLine {
    /// Line number on the server.
    pub seq: u64,
    /// The line.
    pub line: ConsoleLine,
}

/// Lines lost after line `after_seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferedGap {
    /// Number of the last line before the gap.
    pub after_seq: u64,
    /// Lost lines, when known.
    pub lost: Option<u64>,
}

/// The buffer from a line number on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Lines after the requested number, oldest first.
    pub lines: Vec<BufferedLine>,
    /// Gaps after the requested number, oldest first.
    pub gaps: Vec<BufferedGap>,
    /// Number of the newest line, 0 when there is none.
    pub last_seq: u64,
    /// Lines after the requested number were already dropped from the buffer.
    pub truncated: bool,
    /// The topic's latest event sequence number when the snapshot was taken; subscribe with
    /// it as `since_seq` to continue without a hole.
    pub topic_seq: u64,
}

#[derive(Debug, Clone)]
enum Entry {
    Line(BufferedLine),
    Gap(BufferedGap),
}

impl Entry {
    const fn is_line(&self) -> bool {
        matches!(self, Self::Line(_))
    }
}

#[derive(Debug, Default)]
struct ServerConsole {
    /// Launch the host's sequence numbers belong to; `None` until a mark arrives.
    launch: Option<Uuid>,
    /// Highest host sequence number taken for `launch`.
    host_seq: u64,
    /// Number of the newest line.
    last: u64,
    entries: VecDeque<Entry>,
    lines: usize,
}

impl ServerConsole {
    fn push(&mut self, entry: Entry) {
        if entry.is_line() {
            self.lines += 1;
        }
        self.entries.push_back(entry);
        while self.lines > BUFFER_LINES || self.entries.len() > BUFFER_LINES * 2 {
            match self.entries.pop_front() {
                Some(Entry::Line(_)) => self.lines -= 1,
                Some(Entry::Gap(_)) => {}
                None => break,
            }
        }
    }

    fn gap(&mut self, lost: Option<u64>) -> EventPayload {
        let gap = BufferedGap {
            after_seq: self.last,
            lost,
        };
        self.push(Entry::Gap(gap));
        EventPayload::ConsoleGap {
            after_seq: gap.after_seq,
            lost,
        }
    }

    fn mark(&mut self, launch: Uuid, lost: Option<SeqRange>) -> Vec<EventPayload> {
        if self.launch != Some(launch) {
            // A server restart forgets the launch; lines taken before this mark came from the
            // same Woven session, so their position stays.
            if self.launch.is_some() {
                self.host_seq = 0;
            }
            self.launch = Some(launch);
        }
        let Some(range) = lost else {
            return Vec::new();
        };
        let from = range.from_seq.max(self.host_seq + 1);
        if from > range.to_seq {
            return Vec::new();
        }
        self.host_seq = range.to_seq;
        vec![self.gap(Some(range.to_seq - from + 1))]
    }

    fn lines(&mut self, from_seq: u64, lines: Vec<ConsoleLine>) -> Vec<EventPayload> {
        let mut out = Vec::new();
        let mut batch: Vec<ConsoleLine> = Vec::new();
        let mut batch_first = 0;
        let mut batch_bytes = 0;
        for (offset, line) in (0_u64..).zip(lines) {
            let seq = from_seq.saturating_add(offset);
            if seq <= self.host_seq {
                continue;
            }
            if self.host_seq > 0 && seq > self.host_seq + 1 {
                flush(&mut out, &mut batch, batch_first);
                batch_bytes = 0;
                out.push(self.gap(Some(seq - self.host_seq - 1)));
            }
            self.host_seq = seq;
            let text = clean_line(&line.text, MAX_CONSOLE_LINE_BYTES);
            if batch_bytes + text.len() > EVENT_TEXT_BYTES && !batch.is_empty() {
                flush(&mut out, &mut batch, batch_first);
                batch_bytes = 0;
            }
            self.last += 1;
            if batch.is_empty() {
                batch_first = self.last;
            }
            batch_bytes += text.len();
            let line = ConsoleLine { text, ..line };
            self.push(Entry::Line(BufferedLine {
                seq: self.last,
                line: line.clone(),
            }));
            batch.push(line);
        }
        flush(&mut out, &mut batch, batch_first);
        out
    }
}

fn flush(out: &mut Vec<EventPayload>, batch: &mut Vec<ConsoleLine>, first_seq: u64) {
    if !batch.is_empty() {
        out.push(EventPayload::ConsoleLines {
            first_seq,
            lines: std::mem::take(batch),
        });
    }
}

/// Recent console output of every server, in memory: one buffer per server and launch step,
/// keyed by the console topic's id (`{server_id}` for the primary step,
/// `{server_id}:{step}` for the others).
#[derive(Debug, Default)]
pub struct ConsoleStore {
    servers: Mutex<HashMap<String, ServerConsole>>,
}

/// The console topic of `server_id`'s launch step `step` (`None` for the primary).
fn console_topic(server_id: &str, step: Option<&str>) -> Topic {
    step.map_or_else(
        || Topic::console(server_id),
        |step| Topic::console_step(server_id, step),
    )
}

fn buffer_key(server_id: &str, step: Option<&str>) -> String {
    step.map_or_else(
        || server_id.to_owned(),
        |step| format!("{server_id}:{step}"),
    )
}

impl ConsoleStore {
    fn servers(&self) -> MutexGuard<'_, HashMap<String, ServerConsole>> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes one console event of `server_id` and publishes what it adds on `bus`, on the
    /// topic of the event's launch step.
    pub fn apply(&self, bus: &EventBus, server_id: &str, event: &Event) {
        let step = match event {
            Event::ConsoleMark { step, .. } | Event::ConsoleLines { step, .. } => step.as_deref(),
            _ => None,
        };
        if step.is_some_and(|s| !gw_protocol::launch::is_step_key(s)) {
            return;
        }
        let mut servers = self.servers();
        let console = servers.entry(buffer_key(server_id, step)).or_default();
        let payloads = match event {
            Event::ConsoleMark {
                launch_id, lost, ..
            } => console.mark(*launch_id, *lost),
            Event::ConsoleLines {
                from_seq, lines, ..
            } => console.lines(*from_seq, lines.clone()),
            _ => Vec::new(),
        };
        // Published while the buffer is locked, so a snapshot and the topic agree.
        let topic = console_topic(server_id, step);
        for payload in payloads {
            if let Err(error) = bus.publish(&topic, payload) {
                tracing::warn!(%error, server = %server_id, "cannot publish console output");
            }
        }
    }

    /// The buffer of `server_id` after line `since` (everything without it).
    pub fn snapshot(&self, bus: &EventBus, server_id: &str, since: Option<u64>) -> Snapshot {
        self.step_snapshot(bus, server_id, None, since)
    }

    /// The buffer of `server_id`'s launch step `step` (`None` for the primary) after line
    /// `since`.
    pub fn step_snapshot(
        &self,
        bus: &EventBus,
        server_id: &str,
        step: Option<&str>,
        since: Option<u64>,
    ) -> Snapshot {
        let servers = self.servers();
        let topic_seq = bus
            .subscribe(&console_topic(server_id, step), None)
            .map_or(0, |s| s.seq);
        let Some(console) = servers.get(&buffer_key(server_id, step)) else {
            return Snapshot {
                topic_seq,
                truncated: since.is_some_and(|s| s > 0),
                ..Snapshot::default()
            };
        };
        let since = since.unwrap_or(0);
        let oldest = console.entries.iter().find_map(|e| match e {
            Entry::Line(line) => Some(line.seq),
            Entry::Gap(_) => None,
        });
        let mut snapshot = Snapshot {
            last_seq: console.last,
            truncated: since < console.last && oldest.is_none_or(|o| o > since + 1),
            topic_seq,
            ..Snapshot::default()
        };
        for entry in &console.entries {
            match entry {
                Entry::Line(line) if line.seq > since => snapshot.lines.push(line.clone()),
                Entry::Gap(gap) if gap.after_seq >= since => snapshot.gaps.push(*gap),
                _ => {}
            }
        }
        snapshot
    }

    /// Forgets `server_id` and its launch steps, for a removed server.
    pub fn forget(&self, server_id: &str) {
        let prefix = format!("{server_id}:");
        self.servers()
            .retain(|key, _| key != server_id && !key.starts_with(&prefix));
    }
}

/// Takes console events from Woven until `shutdown`.
pub fn start(service: Arc<ServerService>, shutdown: CancellationToken) -> JoinHandle<()> {
    let mut frames = service
        .woven
        .hub()
        .subscribe_inbound(InboundKind::ConsoleLines);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                frame = frames.recv() => {
                    let Some(frame) = frame else { break };
                    on_frame(&service, &frame).await;
                }
            }
        }
    })
}

async fn on_frame(service: &ServerService, inbound: &Inbound) {
    let Body::Event(event) = &inbound.envelope.body else {
        return;
    };
    let server_id = match event {
        Event::ConsoleLines { server_id, .. } | Event::ConsoleMark { server_id, .. } => {
            server_id.to_string()
        }
        _ => return,
    };
    match service
        .woven
        .commands()
        .server_on_host(&server_id, &inbound.host_id)
        .await
    {
        Ok(true) => service.console.apply(&service.events, &server_id, event),
        Ok(false) => {
            tracing::warn!(host = %inbound.host_id, "dropping console output for a server not assigned to the host");
        }
        Err(error) => {
            inbound.withhold();
            tracing::warn!(%error, host = %inbound.host_id, "cannot check the host of console output");
        }
    }
}

/// `text` with values that look secret replaced, for audit records: the value after a word
/// such as `password`, `rcon_password` or `token`, and the value of `name=value` or
/// `name:value` when the name looks secret.
pub fn redact(text: &str) -> String {
    let secret = |word: &str| {
        let word = word.to_ascii_lowercase();
        SECRET_NAMES.iter().any(|name| word.contains(name))
    };
    let mut out = Vec::new();
    let mut hide_next = false;
    for token in text.split(' ') {
        if token.is_empty() {
            out.push(String::new());
            continue;
        }
        if hide_next {
            out.push(REDACTED.to_owned());
            hide_next = false;
            continue;
        }
        if let Some(split) = token.find(['=', ':']) {
            let (name, value) = token.split_at(split);
            if secret(name) && value.len() > 1 {
                out.push(format!("{name}{}{REDACTED}", &value[..1]));
                continue;
            }
        }
        if secret(token) {
            hide_next = true;
        }
        out.push(token.to_owned());
    }
    out.join(" ")
}

fn command_summary(command: &str, channel: &str, server: &str) -> String {
    let server = label(server);
    match command_word(command) {
        Some(word) => format!("sent `{word}` to the {channel} of server {server}"),
        None => format!("sent a command to the {channel} of server {server}"),
    }
}

/// Checks console input or an RCON command: 1 to [`MAX_INPUT_BYTES`] bytes, one line, no
/// control or bidi characters (tab allowed).
pub fn check_input(field: &str, text: &str) -> Result<(), ApiError> {
    if text.trim().is_empty() {
        return Err(ApiError::Validation(format!("`{field}` is empty")));
    }
    if text.len() > MAX_INPUT_BYTES {
        return Err(ApiError::Validation(format!(
            "`{field}` is longer than {MAX_INPUT_BYTES} bytes"
        )));
    }
    if text.contains(['\n', '\r']) {
        return Err(ApiError::Validation(format!(
            "`{field}` must be a single line"
        )));
    }
    if text
        .chars()
        .any(|c| (c.is_control() && c != '\t') || is_bidi_control(c))
    {
        return Err(ApiError::Validation(format!(
            "`{field}` must not contain control characters"
        )));
    }
    Ok(())
}

fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

/// Refuses input for a server that cannot take it now: being deleted, its host offline, or
/// not running.
fn check_reachable(service: &ServerService, row: &GameServerRow) -> Result<Uuid, ApiError> {
    if row.delete_requested_at.is_some() {
        return Err(coded(
            StatusCode::CONFLICT,
            "server_deleting",
            "the server is being deleted",
        ));
    }
    if !service.woven.hub().is_online(&row.host_id) {
        return Err(coded(
            StatusCode::CONFLICT,
            "host_offline",
            "the server's host is not connected",
        ));
    }
    if !matches!(row.actual_state.as_str(), "running" | "starting") {
        return Err(coded(
            StatusCode::CONFLICT,
            "server_not_running",
            "the server is not running",
        ));
    }
    Uuid::parse_str(&row.id).map_err(ApiError::internal)
}

/// Whether the live session of `host_id` announced input to launch steps.
fn host_has_console_steps(service: &ServerService, host_id: &str) -> bool {
    service.woven.hub().presence(host_id).is_some_and(|p| {
        p.hello
            .capabilities
            .iter()
            .any(|c| c == gw_protocol::envelope::capability::CONSOLE_STEPS)
    })
}

fn audit(
    state: &AppState,
    authz: &Authz,
    row: &GameServerRow,
    action: &'static str,
    summary: String,
    changes: serde_json::Value,
    ip: IpAddr,
) {
    state.auth.audit(
        AuditEvent::new(action, audit_actor(authz))
            .target("server", &row.id)
            .ip(ip)
            .summary(summary)
            .changes(changes),
    );
}

/// Queues `line` for the game's console input; returns the activity. The caller checked
/// `server.console.write` on `row`.
pub async fn send_input(
    state: &AppState,
    service: &ServerService,
    authz: &Authz,
    row: &GameServerRow,
    line: &str,
    ip: IpAddr,
) -> Result<CommandRow, ApiError> {
    send_step_input(state, service, authz, row, None, line, ip).await
}

/// [`send_input`] to launch step `step` ([`console_step`]; `None` for the primary step).
/// Input for another step needs a Woven that announces
/// [`gw_protocol::envelope::capability::CONSOLE_STEPS`]: an older one would ignore `step` and
/// write the line to the primary.
pub async fn send_step_input(
    state: &AppState,
    service: &ServerService,
    authz: &Authz,
    row: &GameServerRow,
    step: Option<&str>,
    line: &str,
    ip: IpAddr,
) -> Result<CommandRow, ApiError> {
    check_input("line", line)?;
    let server_id = check_reachable(service, row)?;
    if step.is_some() && !host_has_console_steps(service, &row.host_id) {
        return Err(coded(
            StatusCode::CONFLICT,
            "unsupported_on_host",
            "the server's host runs a Woven that cannot send input to a launch step; update it",
        ));
    }
    let new = NewCommand::new(
        row.host_id.clone(),
        CommandKind::ConsoleInput {
            server_id,
            line: Sensitive::new(line.to_owned()),
            step: step.map(str::to_owned),
        },
        CommandActor::of(authz),
    );
    let command = service.commands().enqueue(new).await?;
    let changes = match step {
        Some(step) => json!({ "line": redact(line), "step": step }),
        None => json!({ "line": redact(line) }),
    };
    let summary = command_summary(line, "console", &row.name);
    audit(
        state,
        authz,
        row,
        "server.console_input",
        summary,
        changes,
        ip,
    );
    Ok(command)
}

/// The launch step `step` names among `row`'s launch steps for its host's OS: `None` for
/// the primary step (or no `step`), the key of another step. A step the server does not run
/// is 404, like a server the caller cannot see.
pub async fn console_step(
    service: &ServerService,
    row: &GameServerRow,
    step: Option<&str>,
) -> Result<Option<String>, ApiError> {
    let Some(step) = step else {
        return Ok(None);
    };
    let unknown = || {
        coded(
            StatusCode::NOT_FOUND,
            "step_not_found",
            "the server has no such launch step",
        )
    };
    if !gw_protocol::launch::is_step_key(step) {
        return Err(unknown());
    }
    let host = service.host(&row.host_id).await?;
    let os = super::config::host_os(&host.os).ok_or_else(|| {
        coded(
            StatusCode::CONFLICT,
            "host_os_unknown",
            "the host has not reported its operating system yet; wait until it connects",
        )
    })?;
    let definition = service
        .effective_config(row)
        .await?
        .resolved
        .to_definition();
    let order = gw_gamedef::launch_order(&definition, os);
    let primary =
        gw_gamedef::launch::primary_position(order.iter().map(|s| s.primary == Some(true)));
    match order.iter().position(|s| s.key == step) {
        Some(position) if Some(position) == primary => Ok(None),
        Some(_) => Ok(Some(step.to_owned())),
        None => Err(unknown()),
    }
}

/// The console topic of `server_id`'s launch step `step` (`None` for the primary).
pub fn step_topic(server_id: &str, step: Option<&str>) -> Topic {
    console_topic(server_id, step)
}

/// The game's reply to an RCON command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RconOutcome {
    /// The activity that carried the command.
    pub activity_id: String,
    /// The reply, cleaned of control characters.
    pub text: String,
    /// The reply was cut.
    pub truncated: bool,
}

/// Runs `command` over the server's RCON and waits for the reply. The caller checked
/// `server.console.write` on `row`.
pub async fn run_rcon(
    state: &AppState,
    service: &ServerService,
    authz: &Authz,
    row: &GameServerRow,
    command: &str,
    ip: IpAddr,
) -> Result<RconOutcome, ApiError> {
    check_input("command", command)?;
    let server_id = check_reachable(service, row)?;
    let commands = service.commands();
    let mut finished = commands.subscribe_finished();
    let queued = commands
        .enqueue(NewCommand::new(
            row.host_id.clone(),
            CommandKind::RconCommand {
                server_id,
                command: Sensitive::new(command.to_owned()),
            },
            CommandActor::of(authz),
        ))
        .await?;
    let changes = json!({ "command": redact(command) });
    let summary = command_summary(command, "RCON", &row.name);
    audit(
        state,
        authz,
        row,
        "server.rcon_command",
        summary,
        changes,
        ip,
    );
    let waited = tokio::time::timeout(RCON_WAIT, async {
        loop {
            match finished.recv().await {
                Ok(done) if done.command_id == queued.id => return Some(done),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    })
    .await;
    let Ok(Some(done)) = waited else {
        return Err(coded(
            StatusCode::GATEWAY_TIMEOUT,
            "rcon_timeout",
            format!("no reply yet; see activity {}", queued.id),
        ));
    };
    if let Some(ResultData::RconReply { text, truncated }) = &done.data {
        return Ok(RconOutcome {
            activity_id: queued.id,
            text: text.clone(),
            truncated: *truncated,
        });
    }
    let stored = commands.get(&queued.id).await.map_err(ApiError::internal)?;
    let (code, message) = stored
        .and_then(|r| r.error_code.zip(r.message))
        .unwrap_or_else(|| (done.state.to_owned(), "the command did not run".to_owned()));
    Err(coded(StatusCode::BAD_GATEWAY, rcon_code(&code), message))
}

/// The API code of a failed RCON command; unknown codes become `rcon_failed`.
fn rcon_code(code: &str) -> &'static str {
    match code {
        "rcon_not_configured" => "rcon_not_configured",
        "rcon_unreachable" => "rcon_unreachable",
        "rcon_auth_failed" => "rcon_auth_failed",
        "rcon_timeout" => "rcon_timeout",
        "rcon_protocol" => "rcon_protocol",
        "unknown_server" => "unknown_server",
        "canceled" => "canceled",
        _ => "rcon_failed",
    }
}

#[cfg(test)]
mod tests {
    use gw_protocol::event::ConsoleStream;

    use super::*;

    fn line(text: &str) -> ConsoleLine {
        ConsoleLine {
            at: 1,
            stream: ConsoleStream::Stdout,
            text: text.to_owned(),
        }
    }

    fn lines(texts: &[&str]) -> Vec<ConsoleLine> {
        texts.iter().map(|t| line(t)).collect()
    }

    #[test]
    fn secrets_in_console_input_are_redacted() {
        for (input, expected) in [
            ("say hello world", "say hello world"),
            ("rcon_password hunter", "rcon_password [redacted]"),
            ("sv_password=abc def", "sv_password=[redacted] def"),
            ("-ServerPassword:xyz", "-ServerPassword:[redacted]"),
            ("set token abc", "set token [redacted]"),
            ("op  player", "op  player"),
            ("password", "password"),
        ] {
            assert_eq!(redact(input), expected, "{input}");
        }
    }

    #[test]
    fn input_must_be_one_clean_line_within_the_cap() {
        assert!(check_input("line", "say hi\tthere").is_ok());
        for bad in [
            "",
            "   ",
            "a\nb",
            "a\rb",
            "bell\u{7}",
            "bidi\u{202E}",
            &"x".repeat(MAX_INPUT_BYTES + 1),
        ] {
            assert!(check_input("line", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn replays_are_dropped_and_numbers_grow_across_launches() {
        let mut console = ServerConsole::default();
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(console.mark(first, None), []);
        console.lines(1, lines(&["a", "b", "c"]));
        // A Woven restart: the same launch again, then a replay from 2.
        console.mark(first, None);
        let out = console.lines(2, lines(&["b", "c", "d"]));
        assert_eq!(
            out,
            [EventPayload::ConsoleLines {
                first_seq: 4,
                lines: lines(&["d"])
            }]
        );
        // A new launch restarts the host's numbers; the server's keep growing.
        console.mark(second, None);
        let out = console.lines(1, lines(&["e"]));
        assert_eq!(
            out,
            [EventPayload::ConsoleLines {
                first_seq: 5,
                lines: lines(&["e"])
            }]
        );
    }

    #[test]
    fn lost_ranges_and_holes_become_gaps_once() {
        let mut console = ServerConsole::default();
        let launch = Uuid::new_v4();
        console.mark(launch, None);
        console.lines(1, lines(&["a"]));
        let gap = console.mark(
            launch,
            Some(SeqRange {
                from_seq: 2,
                to_seq: 4,
            }),
        );
        assert_eq!(
            gap,
            [EventPayload::ConsoleGap {
                after_seq: 1,
                lost: Some(3)
            }]
        );
        // The same range again (a replay) adds nothing.
        let again = SeqRange {
            from_seq: 2,
            to_seq: 4,
        };
        assert_eq!(console.mark(launch, Some(again)), []);
        // A hole in the numbers (outbox overflow on the host) is a gap too.
        let out = console.lines(8, lines(&["h"]));
        assert_eq!(
            out,
            [
                EventPayload::ConsoleGap {
                    after_seq: 1,
                    lost: Some(3)
                },
                EventPayload::ConsoleLines {
                    first_seq: 2,
                    lines: lines(&["h"])
                }
            ]
        );
    }

    #[test]
    fn the_buffer_is_capped_and_snapshots_resume_from_a_number() {
        let bus = EventBus::new();
        let store = ConsoleStore::default();
        let id = "server-1";
        let launch = Uuid::new_v4();
        let mut live = bus.subscribe(&Topic::console(id), None).unwrap().events;
        store.apply(
            &bus,
            id,
            &Event::ConsoleMark {
                server_id: Uuid::nil(),
                launch_id: launch,
                lost: None,
                step: None,
            },
        );
        let burst: Vec<ConsoleLine> = (0..10_000)
            .map(|n| line(&format!("line {n}\u{202E}")))
            .collect();
        for (n, chunk) in burst.chunks(256).enumerate() {
            store.apply(
                &bus,
                id,
                &Event::ConsoleLines {
                    server_id: Uuid::nil(),
                    from_seq: 1 + (n * 256) as u64,
                    lines: chunk.to_vec(),
                    step: None,
                },
            );
        }
        {
            let servers = store.servers();
            let console = servers.get(id).unwrap();
            assert_eq!(console.lines, BUFFER_LINES);
            assert_eq!(console.entries.len(), BUFFER_LINES);
        }
        let all = store.snapshot(&bus, id, None);
        assert_eq!(all.lines.len(), BUFFER_LINES);
        assert_eq!(all.last_seq, 10_000);
        assert!(all.truncated);
        assert_eq!(all.lines[0].line.text, "line 8000");
        let recent = store.snapshot(&bus, id, Some(9_990));
        assert!(!recent.truncated);
        assert_eq!(
            recent.lines.iter().map(|l| l.seq).collect::<Vec<_>>(),
            (9_991..=10_000).collect::<Vec<_>>()
        );
        assert_eq!(store.snapshot(&bus, id, Some(10_000)).lines.len(), 0);
        // Every published event is within the bus payload cap and in order.
        let mut next = 1;
        while let Ok(event) = live.try_recv() {
            if let EventPayload::ConsoleLines { first_seq, lines } = &event.payload {
                assert_eq!(*first_seq, next);
                next += lines.len() as u64;
            }
        }
        assert!(next > 1);
        assert_eq!(
            recent.topic_seq,
            bus.subscribe(&Topic::console(id), None).unwrap().seq
        );
    }

    #[test]
    fn launch_step_output_has_its_own_buffer_and_topic() {
        let bus = EventBus::new();
        let store = ConsoleStore::default();
        let id = "server-2";
        let mut game = bus.subscribe(&Topic::console(id), None).unwrap().events;
        let mut db = bus
            .subscribe(&Topic::console_step(id, "db"), None)
            .unwrap()
            .events;
        let event = |step: Option<&str>, text: &str| Event::ConsoleLines {
            server_id: Uuid::nil(),
            from_seq: 1,
            lines: lines(&[text]),
            step: step.map(str::to_owned),
        };
        store.apply(&bus, id, &event(None, "game says"));
        store.apply(&bus, id, &event(Some("db"), "db says"));
        // A key that is not a launch step key is dropped.
        store.apply(&bus, id, &event(Some("../x"), "nope"));
        let text = |s: &Snapshot| {
            s.lines
                .iter()
                .map(|l| l.line.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(text(&store.snapshot(&bus, id, None)), ["game says"]);
        assert_eq!(
            text(&store.step_snapshot(&bus, id, Some("db"), None)),
            ["db says"]
        );
        assert_eq!(
            store.step_snapshot(&bus, id, Some("other"), None).last_seq,
            0
        );
        assert!(matches!(
            game.try_recv().unwrap().payload,
            EventPayload::ConsoleLines { .. }
        ));
        assert!(game.try_recv().is_err());
        assert!(matches!(
            db.try_recv().unwrap().payload,
            EventPayload::ConsoleLines { .. }
        ));
        assert!(db.try_recv().is_err());
        store.forget(id);
        assert!(store.servers().is_empty());
    }
}

/// Re-checks at dispatch that the host's live session still announces step input. A Woven
/// that rolled back between the enqueue and the dispatch would ignore `step` and write the
/// line to the primary, so the command fails instead of being sent.
#[derive(Debug)]
pub struct StepInputGate {
    service: Arc<ServerService>,
}

impl StepInputGate {
    /// A gate over the hosts of `service`.
    pub fn new(service: Arc<ServerService>) -> Self {
        Self { service }
    }
}

impl PreDispatchAuthorize for StepInputGate {
    fn authorize<'a>(
        &'a self,
        command: &'a CommandRow,
    ) -> HookFuture<'a, Result<(), DispatchRefusal>> {
        Box::pin(async move {
            let Some(CommandKind::ConsoleInput { step: Some(_), .. }) = stored_kind(command) else {
                return Ok(());
            };
            // A host without a session is not sent anything; the check runs again then.
            let announced = self
                .service
                .woven
                .hub()
                .presence(&command.host_id)
                .is_none_or(|p| {
                    p.hello
                        .capabilities
                        .iter()
                        .any(|c| c == gw_protocol::envelope::capability::CONSOLE_STEPS)
                });
            if announced {
                Ok(())
            } else {
                Err(DispatchRefusal {
                    code: "unsupported_on_host".to_owned(),
                    message: "the server's host runs a Woven that cannot send input to a launch step; update it".to_owned(),
                })
            }
        })
    }
}

/// Registers the dispatch check for console input.
pub fn register(service: &Arc<ServerService>) {
    service.woven.commands().hooks().register_pre_dispatch(
        "console_input",
        Arc::new(StepInputGate::new(Arc::clone(service))),
    );
}
