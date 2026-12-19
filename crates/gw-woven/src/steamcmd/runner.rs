//! One `SteamCMD` run: the runscript, the process as the `SteamCMD` account, its output and
//! Steam Guard prompts.
//!
//! The runscript holds the login, so it is written only into the private runscript directory
//! (readable by the `SteamCMD` account, never by the game account) and removed when the run
//! ends, however it ends. Credentials never appear in the argument list or the environment.
//!
//! `SteamCMD` prints prompts without a line break, so the unfinished last line is checked
//! after every read: a Steam Guard prompt pauses the run until a code is relayed (it is
//! written to `SteamCMD`'s stdin and never stored or logged); the interactive `Steam>` prompt
//! means the script did not run and the process is killed.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use gw_protocol::command::Sensitive;
use gw_protocol::steam::{SteamLogin, check_branch, check_password, check_username};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::errors::{LineEvent, SteamError, classify_line, is_guard_prompt, is_interactive_prompt};
use super::layout::SteamLayout;
use crate::runtime::isolation::{IsolationError, IsolationLauncher, RunAs, TaskChild, TaskSpec};

/// How long a run waits for a Steam Guard code; the server drops relayed codes after 5
/// minutes.
pub const GUARD_TIMEOUT: Duration = Duration::from_mins(6);
/// Steam Guard prompts answered in one run before it gives up.
const MAX_GUARD_PROMPTS: u32 = 3;
/// Longest output line kept; longer lines are cut.
const MAX_LINE: usize = 8 * 1024;
/// Progress frames are sent at most this often, unless the phase changes.
const PROGRESS_EVERY: Duration = Duration::from_secs(2);
/// How often a run waiting for a code tells the watchdog it is alive.
const TOUCH_EVERY: Duration = Duration::from_secs(10);

/// What one run installs.
#[derive(Debug, Clone)]
pub struct RunSpec {
    /// The Steam app.
    pub app_id: u32,
    /// The login.
    pub login: SteamLogin,
    /// Beta branch, when not the public one.
    pub branch: Option<String>,
    /// Verify every file (`validate`); the repair action.
    pub validate: bool,
    /// `force_install_dir`: the server's install directory.
    pub install_dir: PathBuf,
}

/// The runscript text for `spec`. Every value is checked so it cannot end its line or its
/// quoted argument.
pub fn render_runscript(spec: &RunSpec) -> Result<Zeroizing<String>, SteamError> {
    let invalid = |what: &str| SteamError::SourceUnavailable(format!("invalid {what}"));
    let dir = spec
        .install_dir
        .to_str()
        .filter(|d| !d.chars().any(|c| c.is_control() || c == '"'))
        .ok_or_else(|| invalid("install directory"))?;
    if spec.app_id == 0 {
        return Err(invalid("app id"));
    }
    let login = match &spec.login {
        SteamLogin::Anonymous => "login anonymous".to_owned(),
        SteamLogin::Account {
            username, password, ..
        } => {
            check_username(username).map_err(|_| invalid("Steam account name"))?;
            check_password(password.expose()).map_err(|_| invalid("Steam password"))?;
            format!("login {username} \"{}\"", password.expose())
        }
    };
    let mut update = format!("app_update {}", spec.app_id);
    if let Some(branch) = &spec.branch {
        check_branch(branch).map_err(|_| invalid("branch"))?;
        update.push_str(" -beta ");
        update.push_str(branch);
    }
    if spec.validate {
        update.push_str(" validate");
    }
    Ok(Zeroizing::new(format!(
        "@ShutdownOnFailedCommand 1\n\
         force_install_dir \"{dir}\"\n\
         {login}\n\
         app_info_update 1\n\
         {update}\n\
         quit\n"
    )))
}

/// A runscript on disk; dropping it removes the file.
#[derive(Debug)]
pub struct Runscript {
    path: PathBuf,
}

impl Runscript {
    /// Writes `body` as `<dir>/<name>` with a new file only (never through a link): mode 0640
    /// on Unix, where the directory's set-group-id bit gives it the `SteamCMD` group; the
    /// directory's inherited entries on Windows.
    pub fn write(dir: &Path, name: &str, body: &str) -> Result<Self, SteamError> {
        let path = dir.join(name);
        let io_err = |e: io::Error| SteamError::Io(format!("write the runscript: {e}"));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o640);
        let mut file = options.open(&path).map_err(io_err)?;
        let script = Self { path };
        // Woven's umask (0077) would hide the file from the `SteamCMD` group.
        #[cfg(unix)]
        file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o640))
            .map_err(io_err)?;
        file.write_all(body.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(io_err)?;
        Ok(script)
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Runscript {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::error!(%error, path = %self.path.display(), "cannot delete a SteamCMD runscript");
            }
        }
    }
}

/// Starts `SteamCMD` as its account. The production launcher is [`IsolatedSteam`]; tests
/// record the task instead.
pub trait SteamLauncher: Send + Sync {
    /// Starts `spec` as the `SteamCMD` account.
    fn spawn(&self, spec: TaskSpec) -> BoxFuture<'_, Result<TaskChild, IsolationError>>;
}

/// Runs `SteamCMD` through [`IsolationLauncher::run_task`] as [`RunAs::Steam`].
#[derive(Debug, Clone)]
pub struct IsolatedSteam(pub IsolationLauncher);

impl SteamLauncher for IsolatedSteam {
    fn spawn(&self, spec: TaskSpec) -> BoxFuture<'_, Result<TaskChild, IsolationError>> {
        Box::pin(self.0.run_task(spec, RunAs::Steam))
    }
}

/// What a run reports to its command and asks of it.
pub trait RunEvents: Send + Sync {
    /// Report a phase (`downloading`, `verifying`, `awaiting_steam_guard`, ...).
    fn progress<'a>(
        &'a self,
        phase: &'a str,
        percent: Option<u8>,
        message: &'a str,
    ) -> BoxFuture<'a, ()>;
    /// The next relayed Steam Guard code; `None` once the command is cancelled.
    fn guard_code(&self) -> BoxFuture<'_, Option<Sensitive<String>>>;
    /// Resolves when the command is cancelled.
    fn cancelled(&self) -> BoxFuture<'_, ()>;
    /// Tells the watchdog the run is alive.
    fn touch(&self);
}

/// How a successful run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunReport {
    /// `SteamCMD` printed `Success! App ... fully installed.`
    pub success_line: bool,
}

/// Runs `SteamCMD` once per call.
#[derive(Clone)]
pub struct Runner {
    layout: SteamLayout,
    launcher: Arc<dyn SteamLauncher>,
    guard_timeout: Duration,
}

impl std::fmt::Debug for Runner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

impl Runner {
    /// A runner over `layout` starting processes with `launcher`.
    pub fn new(layout: SteamLayout, launcher: Arc<dyn SteamLauncher>) -> Self {
        Self {
            layout,
            launcher,
            guard_timeout: GUARD_TIMEOUT,
        }
    }

    /// Wait at most `timeout` for a Steam Guard code.
    #[must_use]
    pub const fn with_guard_timeout(mut self, timeout: Duration) -> Self {
        self.guard_timeout = timeout;
        self
    }

    /// The layout.
    pub const fn layout(&self) -> &SteamLayout {
        &self.layout
    }

    /// Runs `SteamCMD` for `spec` and waits for it. The runscript is removed before this
    /// returns.
    pub async fn run(
        &self,
        spec: &RunSpec,
        events: &dyn RunEvents,
    ) -> Result<RunReport, SteamError> {
        let body = render_runscript(spec)?;
        self.run_script(body, &spec.login, spec.app_id, &spec.install_dir, events)
            .await
    }

    /// Runs `SteamCMD` with the already rendered runscript `body` for `login`, with
    /// `install_dir` as its install directory, and waits for it. `app_id` names the app in
    /// messages. The runscript is removed before this returns. The caller renders `body` with
    /// the same care as [`render_runscript`]: no value may end its line or quoted argument.
    pub async fn run_script(
        &self,
        body: Zeroizing<String>,
        login: &SteamLogin,
        app_id: u32,
        install_dir: &Path,
        events: &dyn RunEvents,
    ) -> Result<RunReport, SteamError> {
        let name = format!("{}.txt", Uuid::new_v4().as_hyphenated());
        let script = Runscript::write(&self.layout.runscripts, &name, &body)?;
        drop(body);
        let home = login.home_name();
        let task = self.layout.task_spec(&home, script.path(), install_dir);
        let child = self.launcher.spawn(task).await.map_err(|e| match e {
            IsolationError::Unsupported(m) | IsolationError::AccountMissing { detail: m, .. } => {
                SteamError::Unavailable(m)
            }
            other => SteamError::Unavailable(other.to_string()),
        })?;
        let outcome = self.supervise(child, app_id, login, events).await;
        drop(script);
        outcome
    }

    async fn supervise(
        &self,
        mut child: TaskChild,
        app_id: u32,
        login: &SteamLogin,
        events: &dyn RunEvents,
    ) -> Result<RunReport, SteamError> {
        let (tx, mut rx) = mpsc::channel::<(usize, Vec<u8>)>(16);
        let mut readers = Vec::new();
        for (index, stream) in [child.stdout.take(), child.stderr.take()]
            .into_iter()
            .enumerate()
        {
            if let Some(mut stream) = stream {
                let tx = tx.clone();
                readers.push(tokio::spawn(async move {
                    let mut chunk = vec![0_u8; 8192];
                    loop {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if tx.send((index, chunk[..n].to_vec())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }));
            }
        }
        drop(tx);
        let mut stdin = child.stdin.take();
        let mut buffers = [LineBuffer::default(), LineBuffer::default()];
        let mut state = RunState::default();
        let result = loop {
            let chunk = tokio::select! {
                biased;
                () = events.cancelled() => break Err(SteamError::Cancelled),
                chunk = rx.recv() => chunk,
            };
            let Some((index, bytes)) = chunk else {
                break Ok(());
            };
            events.touch();
            let Some(buffer) = buffers.get_mut(index) else {
                continue;
            };
            for line in buffer.push(&bytes) {
                state.line(&line, app_id, events).await;
            }
            if index != 0 {
                continue;
            }
            let partial = buffer.partial();
            if is_guard_prompt(&partial) {
                buffer.clear_partial();
                if let Err(error) = self
                    .answer_guard(&mut state, stdin.as_mut(), login, events)
                    .await
                {
                    break Err(error);
                }
            } else if is_interactive_prompt(&partial) {
                buffer.clear_partial();
                break Err(state.failure.take().unwrap_or_else(|| {
                    SteamError::ScriptFailed(
                        "SteamCMD stopped at its interactive prompt".to_owned(),
                    )
                }));
            }
        };
        if let Err(error) = result {
            let _ = child.kill();
            for reader in &readers {
                reader.abort();
            }
            return Err(error);
        }
        drop(stdin);
        let exit = child
            .wait()
            .await
            .map_err(|e| SteamError::Io(format!("wait for SteamCMD: {e}")))?;
        for line in buffers.iter_mut().filter_map(LineBuffer::finish) {
            state.line(&line, app_id, events).await;
        }
        if let Some(failure) = state.failure {
            return Err(failure);
        }
        if !exit.success() {
            return Err(SteamError::Exited(match (exit.code, exit.signal) {
                (Some(code), _) => format!("exit code {code}"),
                (None, Some(signal)) => format!("signal {signal}"),
                (None, None) => "an unknown status".to_owned(),
            }));
        }
        Ok(RunReport {
            success_line: state.success,
        })
    }

    async fn answer_guard(
        &self,
        state: &mut RunState,
        stdin: Option<&mut crate::runtime::isolation::TaskWriter>,
        login: &SteamLogin,
        events: &dyn RunEvents,
    ) -> Result<(), SteamError> {
        let SteamLogin::Account { guard_mode, .. } = login else {
            return Err(SteamError::LoginFailed(
                "Steam asked for a Steam Guard code for an anonymous login".to_owned(),
            ));
        };
        state.prompts += 1;
        if state.prompts > MAX_GUARD_PROMPTS {
            return Err(SteamError::GuardInvalid);
        }
        let Some(stdin) = stdin else {
            return Err(SteamError::Io("SteamCMD has no stdin".to_owned()));
        };
        let message = match guard_mode {
            gw_protocol::steam::GuardMode::Email => {
                "Steam sent a Steam Guard code to the account's email address"
            }
            _ => "enter the code from the Steam mobile authenticator",
        };
        events.progress("awaiting_steam_guard", None, message).await;
        let code = {
            let mut code = std::pin::pin!(events.guard_code());
            let mut deadline = std::pin::pin!(tokio::time::sleep(self.guard_timeout));
            let mut tick = tokio::time::interval(TOUCH_EVERY);
            loop {
                tokio::select! {
                    code = &mut code => break code.ok_or(SteamError::Cancelled)?,
                    () = &mut deadline => {
                        return Err(SteamError::GuardTimeout(self.guard_timeout.as_secs()));
                    }
                    _ = tick.tick() => events.touch(),
                }
            }
        };
        let mut line = Zeroizing::new(code.expose().trim().to_owned());
        drop(code);
        if line.is_empty() || line.len() > 32 || line.chars().any(char::is_control) {
            return Err(SteamError::GuardInvalid);
        }
        line.push('\n');
        stdin
            .write_all(line.as_bytes())
            .await
            .and(stdin.flush().await)
            .map_err(|e| SteamError::Io(format!("send the code to SteamCMD: {e}")))?;
        events
            .progress("logging_in", None, "Steam Guard code sent")
            .await;
        Ok(())
    }
}

#[derive(Debug, Default)]
struct RunState {
    failure: Option<SteamError>,
    success: bool,
    prompts: u32,
    last_phase: Option<String>,
    last_percent: Option<u8>,
    last_sent: Option<Instant>,
}

impl RunState {
    async fn line(&mut self, line: &str, app_id: u32, events: &dyn RunEvents) {
        match classify_line(line, app_id) {
            LineEvent::Progress(progress) => {
                let phase = phase_name(&progress.phase);
                let changed = self.last_phase.as_deref() != Some(phase);
                let due = self
                    .last_sent
                    .is_none_or(|at| at.elapsed() >= PROGRESS_EVERY);
                if changed || (due && self.last_percent != Some(progress.percent)) {
                    self.last_phase = Some(phase.to_owned());
                    self.last_percent = Some(progress.percent);
                    self.last_sent = Some(Instant::now());
                    events
                        .progress(phase, Some(progress.percent), &progress.phase)
                        .await;
                }
            }
            LineEvent::Success => self.success = true,
            LineEvent::Error(error) => {
                tracing::debug!(code = error.code(), "SteamCMD reported an error");
                if self.failure.is_none() {
                    self.failure = Some(error);
                }
            }
            LineEvent::ConfirmInApp => {
                events
                    .progress(
                        "awaiting_steam_guard",
                        None,
                        "confirm the login in the Steam mobile app",
                    )
                    .await;
            }
            LineEvent::Other => {}
        }
    }
}

// The progress phase sent to the server for a `SteamCMD` update phase.
fn phase_name(steam_phase: &str) -> &'static str {
    let phase = steam_phase.to_ascii_lowercase();
    if phase.starts_with("download") {
        "downloading"
    } else if phase.starts_with("verif") {
        "verifying"
    } else if phase.starts_with("prealloc") {
        "preallocating"
    } else if phase.starts_with("commit") {
        "committing"
    } else {
        "installing"
    }
}

/// Splits a byte stream into lines (`\n`, `\r\n` or a lone `\r`), keeping the unfinished
/// last line for prompt checks. Lines are cut at [`MAX_LINE`] bytes.
#[derive(Debug, Default)]
struct LineBuffer {
    partial: Vec<u8>,
}

impl LineBuffer {
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            if byte == b'\n' || byte == b'\r' {
                if !self.partial.is_empty() {
                    lines.push(String::from_utf8_lossy(&self.partial).into_owned());
                    self.partial.clear();
                }
            } else if self.partial.len() < MAX_LINE {
                self.partial.push(byte);
            }
        }
        lines
    }

    fn partial(&self) -> String {
        String::from_utf8_lossy(&self.partial).into_owned()
    }

    fn clear_partial(&mut self) {
        self.partial.clear();
    }

    fn finish(&mut self) -> Option<String> {
        (!self.partial.is_empty()).then(|| {
            let line = String::from_utf8_lossy(&self.partial).into_owned();
            self.partial.clear();
            line
        })
    }
}

#[cfg(test)]
#[path = "runner/tests.rs"]
mod tests;
