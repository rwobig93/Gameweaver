# Woven

Audience: contributors and maintainers.

Woven (`gw-woven`) is the host service. This page maps its modules and explains the service, key storage and hardening decisions. The persistent game process design is [ADR 0003](adr/0003-persistent-game-processes.md); user-facing commands are in [install-woven](../user/install-woven.md).

## Module map

| Path | What lives there |
| --- | --- |
| `src/main.rs`, `src/lib.rs` | entry point; the library holds every module so integration tests can reach them |
| `src/cli.rs` | clap commands (`run`, `service`, `diagnose`, `enroll`, `version`) and `diagnose` |
| `src/paths.rs` | platform layout; every path is absolute and Woven never changes its working directory |
| `src/config.rs` | `woven.toml` loading and validation; read-only at runtime |
| `src/logging.rs` | subscriber set-up (stderr, journald via stdout, Windows daily file) and the `Sensitive<T>` redaction wrapper |
| `src/keystore.rs` | identity files (`client.key`, `client.crt`, `ca.pem`, `server.toml`), staged `.new` files for the swap, and the Windows ACL policy (`windows_acl`) |
| `src/keystore_windows_ffi.rs` | FFI: security descriptor calls (query, apply, current user SID) |
| `src/conn/mod.rs` | `ServerUrl`, `EnrolledServer` (`server.toml`), `Identity` (key, cert, bundle checked together), `ListenerHttp` for the listener's JSON routes, host facts and the version string |
| `src/conn/enroll.rs` | `gw-woven enroll`: token input, key and CSR, pinned exchange, storing the identity |
| `src/conn/tls.rs` | rustls configs: the CA pin verifier for enrollment, the bundle-only session config, PEM and certificate helpers |
| `src/conn/client.rs` | the session supervisor: hello, heartbeats, reconnects, inbound events and the outbound `FrameSender`, `connection.json` status |
| `src/conn/backoff.rs` | 1 s to 60 s exponential backoff with full jitter |
| `src/conn/renew.rs` | certificate renewal with key rotation and the crash-safe key and cert swap |
| `src/service/mod.rs` | `ServiceHost` life cycle, `StatusSink`, the `Woven` service and the `run` command |
| `src/service/systemd.rs` | `Type=notify` readiness and `service start|stop|status` via `systemctl` |
| `src/service/windows.rs` | SCM status reporting, `service install|uninstall|start|stop|status`, ProgramData ACLs |
| `src/service/windows_ffi.rs` | FFI: `define_windows_service!` entry point and control handler registration |
| `src/exec/mod.rs` | `Exec` (wires the executor and the outbox pump to the connection), `ExecConfig`, `CommandError`, the stable failure codes, the `Link` seam |
| `src/exec/executor.rs` | journaling, deduplication, `ack`, routing, per-server order and the execution slots, `cancel` and Steam Guard relay, restart recovery |
| `src/exec/supervisor_tasks.rs` | the `JoinSet` the commands run in, outcome mapping (panics, aborts), the watchdog |
| `src/exec/outbox_pump.rs` | `OutboxWriter` and the pump: ordered delivery, confirmation, `busy` hold and backoff, replay after a server restore |
| `src/exec/handlers.rs` | `Handler`, `CommandContext` and the append-only `HandlerRegistry::builtin` list |
| `config/woven.example.toml` | annotated config reference |
| `packaging/systemd/gameweaver-woven.service` | the systemd unit |

`#[allow(unsafe_code)]` appears only on the two FFI modules. `windows_ffi.rs` contains no hand-written `unsafe` block; the allowance covers the `extern "system"` function and argument parsing the `windows-service` macro expands to.

## Service life cycle

`ServiceHost` runs a `HostedService` on its own Tokio runtime and reports each phase to a `StatusSink`: `StartPending`, `Running`, `StopPending`, then `Stopped`. The same host serves all three modes:

| Mode | Sink | Stop trigger | Logs |
| --- | --- | --- | --- |
| `run --console` | log only | Ctrl+C, SIGTERM | stderr |
| systemd (`run`) | `sd_notify` `READY=1` and `STOPPING=1` | SIGTERM | stdout to journald |
| Windows service (`run`) | SCM status with checkpoints and wait hints | SCM stop or shutdown control | daily file, 14 kept |

A stop has 8 s (`STOP_DEADLINE`) before the host gives up waiting; the reported stop wait hint is 10 s. A failed start or run reports `Stopped` with a service-specific exit code, and the Windows service enables failure actions for non-crash failures, so the 10/30/60 s restarts apply to both.

`run` without `--console` on Windows connects to the SCM; started from a terminal it fails with error 1063 and a hint to use `--console`.

## Key storage

Identity files are written through a temp file and a rename, and checked on the opened handle at every read, so a check and a read cannot see different files.

- Unix: the directory is 0700 and files 0600, both owned by the process user. A symlink, another owner or any group or other permission bit is refused
- Windows: the directory and files carry a protected DACL with full control for SYSTEM, Administrators and the principal (by default the service SID of `NT SERVICE\GameweaverWoven`). Reads refuse reparse points, an unprotected or missing DACL, an owner outside SYSTEM, Administrators, the service SID and the current user, and any allow entry for another SID

SYSTEM is in the Windows ACL beside the service SID and Administrators: SYSTEM can take any file anyway, and the update helper and backup tools run as SYSTEM.

The service SID is computed (`S-1-5-80-` plus the SHA-1 of the upper-cased UTF-16LE service name), so ACLs can name it before the service exists. Known values for `TrustedInstaller` and the ADR 0003 spike service are unit tests.

A run with `--state-dir` writes identity files for the current user instead of the service; it is meant for development.

On Unix, when root writes for the service (`gw-woven enroll` under `sudo`), new files and directories are handed to the `gameweaver-woven` account (looked up in `/etc/passwd`) as they are created, so the service accepts them. Enrollment stops early when that account does not exist.

DPAPI wrapping of the key is not used: the ACL already limits the key to the service, SYSTEM and Administrators, and DPAPI machine scope adds nothing against them.

## Windows service account and data directory

`service install` registers `GameweaverWoven` as `NT SERVICE\GameweaverWoven` with delayed automatic start, service SID type unrestricted, and restart failure actions after 10 s, 30 s and 60 s (reset after a day). Before registering, it secures `%ProgramData%\Gameweaver\Woven`:

| Path | Owner | Woven service SID | Others |
| --- | --- | --- | --- |
| `Woven\` and `woven.toml` | Administrators | read and execute | SYSTEM and Administrators full control; nothing inherited |
| `Woven\state\`, `Woven\logs\` | Administrators | modify, without changing permissions | as above |
| `Woven\state\identity\` | the writer | full control | as above |

Any user can create folders under `%ProgramData%`, so an existing `Gameweaver` or `Woven` folder must be owned by SYSTEM, Administrators or `TrustedInstaller`; otherwise the install stops instead of trusting a folder another user could still change. The privileges ADR 0003 grants to the service account for launching game processes are added by the installer, not by `service install`.

## systemd unit

`packaging/systemd/gameweaver-woven.service` is `Type=notify` and runs as `gameweaver-woven` with `StateDirectory=gameweaver-woven` (0700), `UMask=0077`, `LimitCORE=0` and `Restart=on-failure`, plus the hardening list from the security research.

Deliberately left out:

- `ProtectProc=invisible` and `ProcSubset=pid`: they hide game processes and the host `/proc` files Woven reports on
- `PrivateUsers=`: it breaks the system D-Bus credentials Woven uses to manage `gw-game@` units
- `ConfigurationDirectory=`: on systemd 255 it chowns `/etc/gameweaver-woven` to the service user and mounts it writable inside `ProtectSystem=strict`, so Woven could rewrite its own server URL and CA pin. The package creates the directory instead (root, 0755; `woven.toml` root:gameweaver-woven, 0640)
- `SystemCallFilter=~@resources`: backups lower their own CPU and IO priority

Directives for launching game processes (system D-Bus access, the runtime IPC directory) are added with the game process isolation work; see ADR 0003.

### Validation on Ubuntu 24.04

Run in a privileged Ubuntu 24.04 container with systemd 255.4-1ubuntu8.19 as PID 1:

| Check | Result |
| --- | --- |
| `systemd-analyze verify` | passes |
| `systemd-analyze security` exposure | 1.5 OK |
| Start | `Type=notify` reaches active (running) as `gameweaver-woven` |
| Process limits | core file size 0, no effective capabilities, `NoNewPrivs` 1, seccomp filter on |
| Writes | `/etc/gameweaver-woven` and `/opt/gameweaver/bin` read-only, state dir writable |
| Stop | 72 ms |
| `kill -9` of the main process | restarted by `Restart=on-failure` |
| `client.key` at mode 0644 | start fails: "its mode is 0644 ... Woven refuses to use it"; passes at 0600 |

The remaining exposure comes from settings Woven needs: network access, AF_UNIX for D-Bus, the full process tree and host `/proc`, and `@resources` system calls.

## Local state

`src/state/` keeps Woven's durable state in two SQLite files in the state directory, both WAL mode with one writer connection, `synchronous=FULL` and migrations embedded with `sqlx::migrate!`:

| File | Tables | Update rollback |
| --- | --- | --- |
| `woven.db` | `servers`, `outbox`, `local_secrets`, `settings` | snapshotted and restored (call `StateStore::checkpoint_woven` before copying so the copy is one complete file) |
| `runtime.db` | `server_runtime`, `runtime_secrets`, `command_journal`, `host_boot` | never touched: game servers keep running through a rollback |

Both files are created as owner-only before SQLite opens them and the protection is re-checked on every open (the same Unix mode and Windows ACL rules as the identity files); a file that others can read stops Woven. Secrets are sealed with AES-256-GCM, bound to their table and name, under `identity/local.key`. Woven refuses to start when the key is missing but sealed secrets exist, instead of silently making a new key. `runtime.db` follows the additive-only schema contract in [ADR 0003](adr/0003-persistent-game-processes.md#runtime-state-schema-contract); a test lints every migration in `migrations/runtime/`.

- `ServerRecord::definition` parses the stored definition; the executor re-validates it on load, and a stored definition that is not a JSON object is refused
- The outbox is delivered in id order, which survives restarts, and holds at most 10 000 rows: it drops the oldest metrics, then events, never command results
- `CommandJournal::begin` makes a command id apply once; unacknowledged results are replayed after a reconnect to a restored server database
- Outbox rows hold the message body (`{"type", "data"}`); the connection wraps each send in a fresh envelope
- Back up the state directory with `identity/local.key`; the databases are not readable without it

## Connection

`src/conn/` turns a one-time token into a host identity and keeps one session open to the Woven listener. The wire types (`EnrollRequest`, `RenewRequest`, their responses, the listener paths and close codes) live in `gw_protocol::listener`, shared with the server.

### Enrollment and trust

- `gw-woven enroll` generates a P-256 key and a CSR with a placeholder CN; the server sets the real subject. The token is read from `--token`, `--token-file` or standard input, held in zeroized memory, never logged and never stored
- The first TLS handshake uses `PinnedCaVerifier`: the server's chain must carry a CA certificate whose `SubjectPublicKeyInfo` SHA-256 equals `--ca-sha256`, and the leaf must verify against that CA alone. The pin is checked before the HTTP request, so a wrong pin never sends the token
- After enrollment the stored `ca.pem` is the only trust root; system roots are never loaded. `server.toml` records the server URL, the pin and the host id; it, not `woven.toml`, decides where Woven connects
- Enrollment and renewal check the returned certificate against the private key and the returned bundle before anything is stored

### Session

- `client::start` runs a supervisor task: TLS 1.3 with the client certificate, `wss://<server>/woven/v1/ws`, `hello` with the version (`CARGO_PKG_VERSION` plus `+<sha>` when `GW_GIT_SHA` is set at build time), OS, architecture and capabilities, then waits 10 s for `welcome`
- Heartbeats go out every `min(welcome.heartbeat_secs, heartbeat_secs)` seconds with the running command ids, each with a WebSocket ping. Any frame from the server counts as life; three silent intervals drop the session
- Reconnects use `Backoff`: the ceiling doubles from 1 s to 60 s and each delay is drawn uniformly below it (full jitter), so hosts do not reconnect in step after a server restart. A session that lasted 5 minutes resets it
- `reject { update_required }` waits an hour between attempts; `reject { revoked }`, at hello or mid-session, ends the task with `ConnectionEnd::Revoked` and Woven stops connecting until it is enrolled again
- Outbound frames are paced to 100 per second, under the server's 200 per second limit, so an outbox replay after a reconnect is not cut off
- The supervisor writes its state to `connection.json` in the state directory for `diagnose`; `diagnose` checks the identity with its own TLS handshake and an HTTP request, never a second session, which would replace the service's

### Interface for the rest of Woven

`client::start(keystore, config, stop)` returns a `ConnectionHandle`:

- `events` - `SessionEvent::Connected(SessionInfo)` when a session starts (replay held results then), `Frame { session, envelope }` for each validated `command` or `busy` frame, `Disconnected { session, reason }` when it ends. The queue holds 256 events; a full queue slows reading from the socket rather than dropping frames
- `sender` - `FrameSender::send(body)` and `send_reply(correlation_id, body)` for `ack`, `progress`, `result` and `event`. They resolve to a `Delivery { session, frame_id }` once the frame is written to the socket, or `SendError::NotConnected` / `SessionEnded`; there is no buffering across sessions, so an unacknowledged frame stays in the outbox. `set_running` sets the ids the next heartbeat lists; `reconnect` drops the session at once (used after renewal)
- `state` - a `watch` of `ConnState`
- `task` - resolves to `ConnectionEnd::Stopped` or `ConnectionEnd::Revoked`

### Renewal

A background loop renews at two thirds of the certificate's lifetime plus an hour (the server refuses earlier with `renewal_not_due`), retrying every 15 minutes while it fails and checking hourly otherwise. Renewal generates a new key. Because the key and the certificate are two files, the swap is staged: the new key is written as `client.key.new` before the request, the new certificate as `client.crt.new` after it, then the CA bundle is replaced and the two are renamed key first. At start-up `renew::recover` keeps whichever pair matches, so a crash at any point leaves a usable identity. One process-wide lock serialises the swap with identity loads.

## Executor

`src/exec/` runs the commands the server leases to Woven and delivers their results. `Exec::start` opens it on the service's `StateStore` and the connection's `FrameSender`; `Exec::run` feeds it the connection's events until Woven stops.

### Receiving a command

1. The command is journaled in `command_journal`. A repeated id is never executed twice: a finished command gets its stored result queued again, an open one gets another `ack`. The exception is a stored `woven_restarted` failure, which means the command never ran to an end; the server only retries such commands for kinds it may run again, so the journal row is reopened and the command runs under the same id
2. `ack` is sent as a reply to the command frame
3. A command naming a server that is not in local state fails with `unknown_server`, except `server_install`. A kind without a registered handler fails with `unsupported_command`
4. The command is scheduled by kind, mirroring the server's kind policy:

| Kinds | Per-server order | Execution slot |
| --- | --- | --- |
| mutating (install, update, uninstall, start, stop, restart, config, backups, file write and delete, `woven_update`) | yes, one at a time in the order received | yes |
| read-only (`file_list`, `file_read`, `log_fetch`, `inventory_refresh`, `desired_state_sync`) | no | yes |
| bypass (`server_kill`, `cancel`, `steam_guard_code`, `console_input`, `rcon_command`) | no | no |

Slots come from a semaphore of `limits.max_parallel_commands` (default 4). Bypass kinds take no slot so a kill or cancel is never stuck behind long work, and a Steam Guard code always reaches an install that holds a slot. Per-server order is a chain: each mutating command waits for the previous one of its server to finish, whatever way it finishes. Every accepted command, waiting or running, is listed in each heartbeat so its lease does not lapse while Woven holds it.

### Handlers and supervision

A handler (`Handler` or `HandlerRegistry::register_fn`) receives the typed `CommandKind` and a `CommandContext`, and returns `Ok(Option<ResultData>)` or a `CommandError { code, message }`. Register handlers by adding one line to `HandlerRegistry::builtin` in `src/exec/handlers.rs`.

- `ctx.progress(phase, percent, message)` queues a `progress` frame and resets the watchdog; `ctx.touch()` resets it without telling the server
- `ctx.cancelled()` fires on `cancel`, on a stall and when Woven stops; handlers return `CommandError::cancelled()` then
- `ctx.steam_guard_code()` waits for a code relayed by a `steam_guard_code` command naming this command

Each command runs in a task of one `JoinSet`, so every path ends in exactly one result:

| What happened | Result |
| --- | --- |
| The handler returned data | `succeeded` |
| The handler returned an error | `failed` with its code (an invalid code becomes `handler_error`; messages are cut to 4 KiB) |
| The handler returned `cancelled` after a `cancel` | `cancelled` |
| The task panicked | `failed` `woven_task_crashed` (the panic payload is not logged) |
| No progress for longer than the command's lease | `failed` `command_stalled`; the handler is cancelled, then aborted after the grace |
| A cancelled handler did not return within the grace (10 s) | aborted; `cancelled` |
| The result breaks a protocol limit | `failed` `invalid_result` |

`cancel {command_id}` stops its target and waits for it to end, so the target's `cancelled` result is queued before the cancel's own `succeeded`. A target that is unknown or already finished is ignored and the cancel still succeeds.

Every result is journaled first, then queued in the outbox. On start, `Executor::recover` answers every journal row left open by the last run with `failed` `woven_restarted`, except `woven_update`, which the server settles from the next `hello`; it also queues any unacknowledged journal result missing from the outbox (a crash between the two writes, or a `woven.db` restored by an update rollback). On stop, running tasks are aborted without a result, so the next start reports them. Game servers are not affected: only command tasks end.

### Outbox delivery

The pump sends outbox rows in id order while a session is up, paced by the connection. The protocol has no receipt for `result`, `progress` or `event` frames, so a row is deleted, and a result marked acknowledged in the journal, once it was written to the socket and its session stayed up for 15 seconds (`ExecConfig::confirm_after`) without a `busy`. The server closes a session whose frame handler stalls for 10 seconds, so a frame written longer ago on a session that is still open has reached its handler. A session that ends, or a `busy`, sends every unconfirmed row again.

Delivery is therefore at least once. Repeats are safe because the server ignores a result for a finished command and progress for a command that is no longer active. Before a result row is sent it is checked against the journal: a result the journal no longer stands behind (the command was reopened and runs again) is dropped.

- `busy` holds every row and retries after the longer of `retry_after_secs` and a backoff that doubles from 1 s to 60 s; the backoff resets once rows are confirmed. Nothing is dropped while held; only the outbox cap drops metrics, then events, never results
- A `welcome` with `db_restored_since_last_session` marks every retained journal result (7 days) as unacknowledged again and queues the ones not already in the outbox, so the server can settle commands whose results it lost
- `Exec::outbox()` returns the `OutboxWriter` other modules use to queue events and metrics

## Tests

`cargo test -p gw-woven` covers config validation, the state stores (a real process abort mid-transaction and after commit, outbox order and cap, sealed secrets absent from the files, replacing `woven.db` with an older copy, the runtime schema lint and N-1 reader, file protection on both OSes), config validation, both path layouts, redaction, the keystore on each OS (Unix modes and symlinks, Windows DACLs for the current user and the service SID, refusal of a widened or inherited DACL) and the service host (start and stop without a service manager, a stop deadline, a failed start, and refusal of a world-readable key on Unix). Registering the real Windows service needs elevation and is checked by hand with `gw-woven service install`, `start`, `stop` and `uninstall`.

`tests/conn.rs` runs Woven against a real in-process server listener on each database backend the harness provides, reusing the server test support (`gw-server/tests/support`, `gw-db/tests/harness.rs`): enrollment with the right pin, a wrong pin that fails before any request reaches the server, the used-token and `--force` paths, `welcome` and heartbeats, a command in and a result out, growing backoff ceilings while the server is down and the reconnect when it returns, renewal with a new key followed by a reconnect, `update_required` and a mid-session revocation that stops the task. The Linux ownership hand-over under root is not covered by automated tests.

`src/exec/tests.rs` drives the executor and pump through a recording `Link`: a panicking handler, per-server order with parallel servers, duplicate ids, results queued offline and delivered in order, the `busy` hold and backoff, replay after a server restore, restart recovery (never for `woven_update`) and the retry that runs again, a stale restart result that is not sent, unknown servers and unsupported kinds, `cancel` (cooperative and aborted), the watchdog, Steam Guard relay and oversized results. `tests/exec.rs` runs the executor against the real server and its `CommandService`, sharing the listener helpers in `tests/support/`: a queued command succeeds through the registry, a result produced while Woven is disconnected arrives exactly once after the reconnect, and a command interrupted by a Woven restart is retried by the server and runs.

Back to the [developer guide](README.md).
