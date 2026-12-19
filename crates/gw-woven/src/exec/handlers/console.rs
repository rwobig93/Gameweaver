//! `console_input` and `rcon_command`.
//!
//! Console input goes to the game's stdin through its shim, or to the stdin of the launch step
//! it names (`step`); a step is reached only when Woven recorded a launch of it for that
//! server. RCON commands go to the game's RCON port on loopback with the password from the
//! server's launch values. Both kinds bypass the per-server order and the execution slots.
//! Neither the line nor the command is ever logged or put into an error message: either may
//! hold a password.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use gw_protocol::command::CommandKind;
use gw_protocol::console::is_bidi_control;
use gw_protocol::event::ResultData;
use uuid::Uuid;

use super::{Handler, HandlerRegistry, HandlerResult};
use crate::console::rcon::RconClient;
use crate::console::{StdinError, StdinLink};
use crate::exec::{CommandContext, CommandError, codes};
use crate::state::StateStore;

/// The game is not running under Woven, so it has no console to write to.
pub const SERVER_NOT_RUNNING: &str = "server_not_running";
/// The launch step named by `step` has no launch Woven recorded for the server.
pub const STEP_NOT_RUNNING: &str = "step_not_running";
/// The game does not read its console input.
pub const CONSOLE_BUSY: &str = "console_busy";
/// The line or command cannot be sent.
pub const INVALID_INPUT: &str = "invalid_input";

/// Registers `console_input` over `stdin` and `rcon_command` over `rcon`.
pub fn register(registry: &mut HandlerRegistry, stdin: Arc<dyn StdinLink>, rcon: Arc<RconClient>) {
    registry.register("console_input", Arc::new(ConsoleInput { stdin }));
    registry.register("rcon_command", Arc::new(RconCommand { rcon }));
}

struct ConsoleInput {
    stdin: Arc<dyn StdinLink>,
}

impl Handler for ConsoleInput {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let stdin = Arc::clone(&self.stdin);
        Box::pin(async move {
            let CommandKind::ConsoleInput {
                server_id,
                line,
                step,
            } = kind
            else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not a console input",
                ));
            };
            let target = match step {
                None => server_id,
                Some(key) => step_target(ctx.state(), server_id, &key).await?,
            };
            tokio::select! {
                result = send_input(stdin.as_ref(), target, line.expose()) => result,
                () = ctx.cancelled() => Err(CommandError::cancelled()),
            }
        })
    }
}

/// The runtime channel of launch step `key` of `server_id`, the identity its shim attaches
/// with, when Woven recorded a launch of that step for that server. The primary step has no
/// step record, so naming it fails like any step that is not running.
pub async fn step_target(
    state: &StateStore,
    server_id: Uuid,
    key: &str,
) -> Result<Uuid, CommandError> {
    let channel = gw_protocol::launch::step_channel(server_id, key);
    let record = state
        .runtime
        .get_channel(&channel.to_string())
        .await
        .map_err(|e| CommandError::state(&e))?;
    let server = server_id.to_string();
    match record {
        Some(record)
            if record.server_id == server && record.step.as_ref().is_some_and(|s| s.key == key) =>
        {
            Ok(channel)
        }
        _ => Err(CommandError::new(
            STEP_NOT_RUNNING,
            "the launch step is not running",
        )),
    }
}

/// Writes `line` to the game's stdin. A line break is refused by the protocol already; other
/// control characters and bidi controls are refused here.
pub async fn send_input(stdin: &dyn StdinLink, server_id: Uuid, line: &str) -> HandlerResult {
    if line
        .chars()
        .any(|c| (c.is_control() && c != '\t') || is_bidi_control(c))
    {
        return Err(CommandError::new(
            INVALID_INPUT,
            "console input must not contain control characters",
        ));
    }
    stdin
        .send_stdin(server_id, line)
        .await
        .map_err(|error| match error {
            StdinError::NotRunning => CommandError::new(SERVER_NOT_RUNNING, error.to_string()),
            StdinError::Busy => CommandError::new(CONSOLE_BUSY, error.to_string()),
            StdinError::Invalid(reason) => CommandError::new(INVALID_INPUT, reason),
        })?;
    Ok(None)
}

struct RconCommand {
    rcon: Arc<RconClient>,
}

impl Handler for RconCommand {
    fn run(&self, ctx: CommandContext, kind: CommandKind) -> BoxFuture<'static, HandlerResult> {
        let rcon = Arc::clone(&self.rcon);
        Box::pin(async move {
            let CommandKind::RconCommand { server_id, command } = kind else {
                return Err(CommandError::new(
                    codes::UNSUPPORTED_COMMAND,
                    "not an RCON command",
                ));
            };
            tokio::select! {
                result = run_rcon(&rcon, server_id, command.expose()) => result,
                () = ctx.cancelled() => Err(CommandError::cancelled()),
            }
        })
    }
}

/// Runs `command` over RCON and returns the reply.
pub async fn run_rcon(rcon: &RconClient, server_id: Uuid, command: &str) -> HandlerResult {
    let reply = rcon
        .execute(server_id, command)
        .await
        .map_err(|error| CommandError::new(error.code(), error.to_string()))?;
    Ok(Some(ResultData::RconReply {
        text: reply.text,
        truncated: reply.truncated,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Debug, Default)]
    struct Recorder {
        lines: Mutex<Vec<(Uuid, String)>>,
        answer: Option<StdinError>,
    }

    impl StdinLink for Recorder {
        fn send_stdin<'a>(
            &'a self,
            server_id: Uuid,
            line: &'a str,
        ) -> BoxFuture<'a, Result<(), StdinError>> {
            self.lines
                .lock()
                .unwrap()
                .push((server_id, line.to_owned()));
            Box::pin(std::future::ready(self.answer.clone().map_or(Ok(()), Err)))
        }
    }

    #[tokio::test]
    async fn input_reaches_the_shim_and_controls_are_refused() {
        let stdin = Recorder::default();
        let server = Uuid::new_v4();
        assert_eq!(send_input(&stdin, server, "say hi\tthere").await, Ok(None));
        for bad in ["bell\u{7}", "esc\u{1B}[2J", "bidi\u{202E}", "nul\0"] {
            let error = send_input(&stdin, server, bad).await.unwrap_err();
            assert_eq!(error.code, INVALID_INPUT);
            assert!(!error.message.contains(bad));
        }
        assert_eq!(
            *stdin.lines.lock().unwrap(),
            [(server, "say hi\tthere".to_owned())]
        );
    }

    #[tokio::test]
    async fn shim_errors_map_to_stable_codes() {
        for (answer, code) in [
            (StdinError::NotRunning, SERVER_NOT_RUNNING),
            (StdinError::Busy, CONSOLE_BUSY),
            (StdinError::Invalid("too long"), INVALID_INPUT),
        ] {
            let stdin = Recorder {
                answer: Some(answer),
                ..Recorder::default()
            };
            let error = send_input(&stdin, Uuid::new_v4(), "status")
                .await
                .unwrap_err();
            assert_eq!(error.code, code);
        }
    }

    #[tokio::test]
    async fn step_input_reaches_only_a_recorded_step_of_the_named_server() {
        use crate::keystore::Principal;
        use crate::state::{RuntimeKind, RuntimeRecord, StepRef};

        let dir = tempfile::tempdir().unwrap();
        let state = StateStore::open(dir.path(), Principal::CurrentUser)
            .await
            .unwrap();
        let (server, other) = (Uuid::new_v4(), Uuid::new_v4());
        let refused = |result: Result<Uuid, CommandError>| {
            assert_eq!(result.unwrap_err().code, STEP_NOT_RUNNING);
        };
        refused(step_target(&state, server, "db").await);

        let channel = gw_protocol::launch::step_channel(server, "db");
        let mut primary = RuntimeRecord::new(
            server.to_string(),
            Uuid::new_v4().to_string(),
            RuntimeKind::Systemd,
            1,
        );
        state
            .runtime
            .register_launch(&primary, b"0123456789abcdef0123456789abcdef")
            .await
            .unwrap();
        primary.step = Some(StepRef {
            key: "db".to_owned(),
            index: 1,
            channel_id: channel.to_string(),
        });
        state
            .runtime
            .register_launch(&primary, b"fedcba9876543210fedcba9876543210")
            .await
            .unwrap();

        assert_eq!(step_target(&state, server, "db").await.unwrap(), channel);
        // A step the server does not run, the primary (which has no step record) and another
        // server naming the same key all stay unreachable.
        refused(step_target(&state, server, "proxy").await);
        refused(step_target(&state, server, "game").await);
        refused(step_target(&state, other, "db").await);

        // A record filed under the right channel but for another server or key is not the
        // step asked for.
        let stray = Uuid::new_v4();
        let mut foreign = RuntimeRecord::new(
            other.to_string(),
            Uuid::new_v4().to_string(),
            RuntimeKind::Systemd,
            1,
        );
        foreign.step = Some(StepRef {
            key: "web".to_owned(),
            index: 1,
            channel_id: gw_protocol::launch::step_channel(stray, "proxy").to_string(),
        });
        state
            .runtime
            .register_launch(&foreign, b"00112233445566778899aabbccddeeff")
            .await
            .unwrap();
        refused(step_target(&state, stray, "proxy").await);
    }
}
