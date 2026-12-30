# Woven

Audience: contributors and maintainers.

Woven (`gw-woven`) is the host service. This page maps its modules and covers local state, the server connection, the command executor, host metrics and tests. The persistent game process design is [ADR 0003](adr/0003-persistent-game-processes.md); user-facing commands are in [install-woven](../user/install-woven.md).

| Looking for | Page |
| --- | --- |
| Service life cycle, key storage, service accounts, systemd unit, self-update | [woven-service.md](woven-service.md) |
| Shim and runtime IPC, isolation, game accounts, launch and ports, reconciliation, console, metrics and logs | [woven-runtime.md](woven-runtime.md) |
| Config apply, installs, mods, uninstall, backups, schedules, file manager, file safety | [woven-content.md](woven-content.md) |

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
| `src/service/windows.rs` | SCM status reporting, `service install|uninstall|start|stop|status`, ProgramData ACLs, and `service prepare` (game and SteamCMD account folders and DPAPI-stored passwords read from standard input, run by the installer: [windows-packaging.md](windows-packaging.md)) |
| `src/service/windows_ffi.rs` | FFI: `define_windows_service!` entry point and control handler registration |
| `src/exec/mod.rs` | `Exec` (wires the executor and the outbox pump to the connection), `ExecConfig`, `CommandError`, the stable failure codes, the `Link` seam |
| `src/exec/executor.rs` | journaling, deduplication, `ack`, routing, per-server order and the execution slots, `cancel` and Steam Guard relay, restart recovery |
| `src/exec/supervisor_tasks.rs` | the `JoinSet` the commands run in, outcome mapping (panics, aborts), the watchdog |
| `src/exec/outbox_pump.rs` | `OutboxWriter` and the pump: ordered delivery, confirmation, `busy` hold and backoff, replay after a server restore |
| `src/exec/handlers.rs` | `Handler`, `CommandContext` and the append-only `HandlerRegistry::builtin` list |
| `src/exec/handlers/config_apply.rs` | the `config_apply` handler: confined, capped, atomic config writes, hashes and the ownership hand-back hook; see [Config apply](woven-content.md#config-apply) |
| `src/exec/handlers/start_profile.rs` | the profile a start brings (definition, configuration files, launch values), applied together or put back; see [Start with a profile](protocol.md#start-with-a-profile) |
| `src/exec/handlers/lifecycle.rs` | the `server_start`, `server_stop`, `server_restart` and `server_kill` handlers over the `Runtime`, registered by `Woven::connect` |
| `src/exec/handlers/uninstall.rs` | the `server_uninstall` handler: stop, launch file and server directory removal, state cleanup; see [Uninstall](woven-content.md#uninstall) |
| `src/inventory.rs` | the host inventory (OS, CPU, memory, disks, interfaces, Woven build and install kind), `inventory_refresh` handler |
| `src/metrics.rs` | host metric sampling, network rates, 15 s averaging and the reporter that sends inventory on connect and metrics while a session is up |
| `src/runtime/mod.rs` | the `Runtime` trait (attach, start, stop, kill, status, orphans, condition, last lines, changes), its contract and `stop_all`; `runtime/fake.rs` is the test runtime |
| `src/runtime/native.rs` | `NativeRuntime`, the runtime Woven runs, and its seams `ServerHost`, `ShimLink` and `RconStop`; see [Native runtime](woven-runtime.md#native-runtime) |
| `src/runtime/host.rs` | `IsolatedHost`: the `ServerHost` of a real host over the isolation launcher (unit identity, job identity, stop, kill, orphan sweep) |
| `src/runtime/boot.rs` | brings the native runtime up at Woven start: isolation warnings, drift check, runtime directory, endpoint, sink |
| `src/runtime/launch.rs` | the launch plan from a stored definition: argv, interpreter allowlist (`Interpreters`), environment, stop spec, readiness plan, `LaunchValueSource` |
| `src/runtime/readiness.rs` | readiness checks (port, query, console pattern), the stall deadline and the socket-table `PortProbe` |
| `src/runtime/state.rs` | `Observed`: each server's launch phase, condition, console tail and readiness signal, in memory |
| `src/runtime/supervisor.rs` | `Supervisor`, the `ShimEventSink` Woven binds the endpoint with: console tail and feed, exits, host warnings |
| `src/runtime/attach.rs` | re-attach helpers: `Identity`, reading `last-exit.json` of a launch |
| `src/runtime/net_windows_ffi.rs` | FFI: the TCP listener and UDP socket tables for readiness port checks |
| `src/runtime/probe.rs` | `QueryProbe`: runs the definition's query (A2S or Minecraft) against loopback and returns a `ProbeOutcome` for readiness, health and the player count; see [query-probes](query-probes.md) |
| `src/runtime/ipc_server.rs` | `RuntimeIpc`: the local endpoint shims dial, sessions, replay and the console position, `IpcHandle` and the `ShimEventSink` seam; see [Game server shim and runtime IPC](woven-runtime.md#game-server-shim-and-runtime-ipc) |
| `src/runtime/ipc_auth.rs` | the peer check against the `runtime.db` record (Linux unit by cgroup, Windows pid and creation time) and Woven's side of the HMAC handshake |
| `src/runtime/ipc_windows_ffi.rs` | FFI: pipe instances with a security descriptor, the client pid and process creation times |
| `src/runtime/isolation.rs` | `IsolationLauncher` (server launch, short-lived tasks), `IsolationMode`, `RunAs`, the `GameOwnerHandBack` for `config_apply`, drift check and permission repair; see [Game process isolation](woven-runtime.md#game-process-isolation) |
| `src/runtime/isolation_linux.rs` | Linux side: `systemctl` calls, the launch spec and secret files, group ownership, default ACLs, the repair walk and drift checks |
| `src/runtime/isolation_windows.rs` | Windows side: the suspended shim in its named job, task jobs, the stored game password, `prepare_layout` DACLs, ownership checks and repair |
| `src/runtime/isolation_windows_ffi.rs` | FFI: Job Objects, `LogonUserW`, privileges, `CreateProcess(AsUser)W` with a handle list, account SIDs, DPAPI, resetting a DACL to inherited |
| `src/reconcile.rs` | the reconciler: boot re-attach and classification, the 10 s pass, crash-loop policy, host reboot detection, the per-server gate and the `desired_state_sync` handler |
| `src/console/mod.rs` | `Console`: the console pipeline Woven starts with the runtime (capture task, RCON client, `console_input` and `rcon_command` handlers); see [Console and RCON](woven-runtime.md#console-and-rcon) |
| `src/console/capture.rs` | `ConsoleCapture`: cleans, dedupes and batches lines from the supervisor's console feed into `console_mark` and `console_lines` outbox events, bounded, with lost-range marks |
| `src/console/rcon.rs` | `RconClient` (Source RCON, loopback only, bounded framing), `RconTargets` and `LaunchValueTargets` (port and password from the launch values), the `RconStop` implementation |
| `src/exec/handlers/console.rs` | the `console_input` and `rcon_command` handlers over the `StdinLink` and `RconClient` seams |
| `config/woven.example.toml` | annotated config reference |
| `packaging/systemd/gameweaver-woven.service` | the systemd unit |
| `packaging/systemd/gw-game@.service`, `packaging/linux/polkit/50-gameweaver-woven.rules` | the game server template unit and the polkit rule that lets Woven start, stop and kill it |
| `src/steamcmd/mod.rs` | `SteamInstaller`: stop, disk pre-flight, bootstrap, link removal before and after, the run with retries, the build id; see [SteamCMD install](woven-content.md#steamcmd-install) |
| `src/steamcmd/runner.rs`, `errors.rs`, `manifest.rs` | the private runscript, the run over `run_task(RunAs::Steam)` with the Steam Guard pause, the output parser and error codes, `appmanifest_<id>.acf` |
| `src/steamcmd/layout.rs`, `bootstrap.rs` | per-host Steam paths and the `TaskSpec`; the pinned SteamCMD archive download, per-login homes, the Linux 32-bit check |
| `src/steamcmd/relay.rs` | `gw-woven steam-task`, run by `gw-steam@.service` as `gameweaver-steam` (Linux) |
| `src/steamcmd/client.rs` | publishes the Steam client library after a SteamCMD run and copies it into the home folder of a game; see [Steam client library](game-definitions.md#steam-client-library) |
| `src/exec/handlers/install_steam.rs` | handler for `server_install` and `server_update` of Steam games; fetches the `SteamSource` from the server; other commands go to the handler registered before it |
| `packaging/systemd/gw-steam.socket`, `gw-steam@.service`, `packaging/linux/tmpfiles.d/gameweaver-steam.conf` | the SteamCMD socket, the per-connection unit that runs SteamCMD as `gameweaver-steam`, and its directories |
| `src/files/mod.rs`, `src/files/transfer.rs` | file manager operations on a `Confined` root (list, read, checked writes, delete, rename, mkdir), `TrustedOwners`, and the HTTP client of the transfer channel; see [File manager](woven-content.md#file-manager) |
| `src/files/scan.rs` | the install discovery scan behind `discovery_scan` (served by the file handlers); see [Install discovery scan](woven-content.md#install-discovery-scan) |
| `src/exec/handlers/files.rs` | the `file_list`, `file_read`, `file_write`, `file_delete`, `file_rename`, `file_mkdir` and `repair_permissions` handlers |
| `src/state/` | `StateStore` over `woven.db` and `runtime.db`: repositories (`servers.rs`, `outbox.rs`, `journal.rs`, `runtime.rs`, `reconcile.rs`), sealing (`secrets.rs`), the runtime schema lint (`runtime_db.rs`); see [Local state](#local-state) |
| `src/install/` | manual game install, update and rollback (`manual.rs`), resumable download (`download.rs`), first-run discovery, Java and acceptance checks (`requirements.rs`); handler in `src/exec/handlers/install_manual.rs`; see [Manual install](woven-content.md#manual-install) |
| `src/runtime/launch_values.rs`, `src/runtime/port_check.rs`, `src/exec/handlers/ports.rs` | sealed launch values per server, the pre-start port check and the `launch_values_set` and `port_status` handlers; see [Launch values and ports](woven-runtime.md#launch-values-and-ports) |
| `src/runtime/first_start.rs` | the file that the step before the first start makes; see [Step before the first start](woven-runtime.md#step-before-the-first-start) |
| `src/backup/`, `src/exec/handlers/backup.rs` | backup archives (tar and zstd), restore, the `backup-task` child and the four backup handlers; see [Backups](woven-content.md#backups) |
| `src/mods.rs`, `src/exec/handlers/mods.rs` | mod install and uninstall and the per-mod file records in `woven.db`; see [Mods](woven-content.md#mods) |
| `src/update.rs`, `src/exec/handlers/woven_update.rs` | self-update through the update helper: verification, download, drain, `woven.db` snapshot and hand-over, and at boot the helper recovery, the `woven.db` restore and the health confirmation; see [Self-update](woven-service.md#self-update) |
| `src/metrics_server.rs`, `src/exec/handlers/logs.rs` | per-server metrics reporter and the `log_fetch` handler; see [Per-server metrics and logs](woven-runtime.md#per-server-metrics-and-logs) |

`#[allow(unsafe_code)]` appears only on the FFI modules (`keystore_windows_ffi.rs`, `service/windows_ffi.rs`, `runtime/ipc_windows_ffi.rs`, `runtime/isolation_windows_ffi.rs`, `runtime/net_windows_ffi.rs`). `service/windows_ffi.rs` contains no hand-written `unsafe` block; the allowance covers the `extern "system"` function and argument parsing the `windows-service` macro expands to.

## Local state

`src/state/` keeps Woven's durable state in two SQLite files in the state directory, both WAL mode with one writer connection, `synchronous=FULL` and migrations embedded with `sqlx::migrate!`:

| File | Tables | Update rollback |
| --- | --- | --- |
| `woven.db` | `servers` (with `desired_state`), `outbox`, `local_secrets`, `settings`, `server_mods` | snapshotted and restored (call `StateStore::checkpoint_woven` before copying so the copy is one complete file) |
| `runtime.db` | `server_runtime`, `server_step_runtime`, `runtime_secrets`, `command_journal`, `host_boot`, `server_reconcile` | never touched: game servers keep running through a rollback |

Both files are created as owner-only before SQLite opens them and the protection is re-checked on every open (the same Unix mode and Windows ACL rules as the identity files); a file that others can read stops Woven. Secrets are sealed with AES-256-GCM, bound to their table and name, under `identity/local.key`. Woven refuses to start when the key is missing but sealed secrets exist, instead of silently making a new key. It also refuses a file whose recorded migrations differ from the embedded ones, such as the state of 0.1.0, with `StateError::Replaced` and leaves it unchanged. `runtime.db` follows the additive-only schema contract in [ADR 0003](adr/0003-persistent-game-processes.md#runtime-state-schema-contract); a test lints every migration in `migrations/runtime/`.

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

A background loop renews at two thirds of the certificate's lifetime plus an hour (the server refuses earlier with `renewal_not_due`), retrying every 15 minutes while it fails and checking hourly otherwise. Renewal generates a new key. Because the key and the certificate are two files, the swap is staged: the new key is written as `client.key.new` before the request, the new certificate as `client.crt.new` after it, then the CA bundle is replaced and the two are renamed key first. At start-up `renew::recover` keeps whichever pair matches, so a crash at any point leaves a usable identity. One process-wide lock serializes the swap with identity loads.

## Executor

`src/exec/` runs the commands the server leases to Woven and delivers their results. `Exec::start` opens it on the service's `StateStore` and the connection's `FrameSender`; `Exec::run` feeds it the connection's events until Woven stops.

### Receiving a command

1. The command is journaled in `command_journal`. A repeated id is never executed twice: a finished command gets its stored result queued again, an open one gets another `ack`. The exception is a stored `woven_restarted` failure, which means the command never ran to an end; the server only retries such commands for kinds it may run again, so the journal row is reopened and the command runs under the same id
2. `ack` is sent as a reply to the command frame
3. A command naming a server that is not in local state fails with `unknown_server`, except `server_install`, `server_uninstall` (a repeat after the server was forgotten succeeds) and `backup_delete` and `backup_read` (the archives of a deleted server stay on the host until the server deletes them). A kind without a registered handler fails with `unsupported_command`
4. The command is scheduled by kind, mirroring the server's kind policy:

| Kinds | Per-server order | Execution slot |
| --- | --- | --- |
| mutating (install, update, rollback, uninstall, start, stop, restart, config, launch values, backups, file write and delete, `woven_update`) | yes, one at a time in the order received | yes |
| read-only (`file_list`, `file_read`, `log_fetch`, `inventory_refresh`, `desired_state_sync`) | no | yes |
| bypass (`server_kill`, `cancel`, `steam_guard_code`, `console_input`, `rcon_command`) | no | no |

Slots come from a semaphore of `limits.max_parallel_commands` (default 4). Bypass kinds take no slot so a kill or cancel is never stuck behind long work, and a Steam Guard code always reaches an install that holds a slot. Per-server order is a chain: each mutating command waits for the previous one of its server to finish, whatever way it finishes. Every accepted command, waiting or running, is listed in each heartbeat so its lease does not lapse while Woven holds it.

### Handler map

Every command kind and where Woven handles it. Kinds marked "none" have no registered handler, so the executor answers them with `unsupported_command`.

<!-- sync:woven-handlers -->

| Kind | Handled by |
| --- | --- |
| `server_install`, `server_update` | `src/exec/handlers/install_manual.rs` for a manual plan, otherwise `src/exec/handlers/install_steam.rs` |
| `server_rollback` | `src/exec/handlers/install_manual.rs` |
| `server_uninstall` | `src/exec/handlers/uninstall.rs`, registered by `Woven::connect`; see [Uninstall](woven-content.md#uninstall) |
| `server_start`, `server_stop`, `server_restart`, `server_kill` | `src/exec/handlers/lifecycle.rs` |
| `config_apply` | `src/exec/handlers.rs` registers the `config_apply` module |
| `launch_values_set`, `port_status` | `src/exec/handlers.rs` registers the `ports` module |
| `inventory_refresh` | `src/exec/handlers.rs` registers `inventory::RefreshHandler` |
| `console_input`, `rcon_command` | `src/exec/handlers/console.rs` |
| `backup_create`, `backup_restore`, `backup_delete`, `backup_read` | `src/exec/handlers/backup.rs` |
| `file_list`, `file_read`, `file_write`, `file_delete`, `file_rename`, `file_mkdir`, `repair_permissions`, `discovery_scan` | `src/exec/handlers/files.rs` |
| `log_fetch` | `src/exec/handlers/logs.rs` |
| `mod_install`, `mod_uninstall` | `src/exec/handlers/mods.rs` |
| `desired_state_sync` | `Reconciler::install` in `src/reconcile.rs` |
| `cancel` | the executor (`src/exec/executor.rs`), no registered handler |
| `steam_guard_code` | the executor, which relays the code to the waiting install; no registered handler |
| `woven_update` | `src/exec/handlers/woven_update.rs`, registered by `Woven::connect`; the executor keeps it across a restart and the server settles it from the next `hello` |

<!-- /sync:woven-handlers -->

### Handlers and supervision

A handler (`Handler` or `HandlerRegistry::register_fn`) receives the typed `CommandKind` and a `CommandContext`, and returns `Ok(Option<ResultData>)` or a `CommandError { code, message }`. Register handlers by adding one line to `HandlerRegistry::builtin` in `src/exec/handlers.rs`.

- `ctx.progress(phase, percent, message)` queues a `progress` frame and resets the watchdog; `ctx.touch()` resets it without telling the server
- `ctx.canceled()` fires on `cancel`, on a stall and when Woven stops; handlers return `CommandError::canceled()` then
- `ctx.steam_guard_code()` waits for a code relayed by a `steam_guard_code` command naming this command

Each command runs in a task of one `JoinSet`, so every path ends in exactly one result:

| What happened | Result |
| --- | --- |
| The handler returned data | `succeeded` |
| The handler returned an error | `failed` with its code (an invalid code becomes `handler_error`; messages are cut to 4 KiB) |
| The handler returned `canceled` after a `cancel` | `canceled` |
| The task panicked | `failed` `woven_task_crashed` (the panic payload is not logged) |
| No progress for longer than the command's lease | `failed` `command_stalled`; the handler is canceled, then aborted after the grace |
| A canceled handler did not return within the grace (10 s) | aborted; `canceled` |
| The result breaks a protocol limit | `failed` `invalid_result` |

`cancel {command_id}` stops its target and waits for it to end, so the target's `canceled` result is queued before the cancel's own `succeeded`. A target that is unknown or already finished is ignored and the cancel still succeeds.

Every result is journaled first, then queued in the outbox. On start, `Executor::recover` answers every journal row left open by the last run with `failed` `woven_restarted`, except `woven_update`, which the server settles from the next `hello`; it also queues any unacknowledged journal result missing from the outbox (a crash between the two writes, or a `woven.db` restored by an update rollback). On stop, running tasks are aborted without a result, so the next start reports them. Game servers are not affected: only command tasks end.

### Outbox delivery

The pump sends outbox rows in id order while a session is up, paced by the connection, with at most 256 frames waiting for an answer (`ExecConfig::max_in_flight`). The server answers `result`, `progress` and `event` frames with a `receipt` naming their envelope ids once it has stored them or deliberately ignored them (see [protocol](protocol.md#delivery)). Only then is the row deleted and, for a result, the journal entry marked acknowledged. Rows are deleted in id order: a receipted row behind one still waiting stays until that one is receipted, so a resend never replays an older state event after a newer one.

A session that ends, a `busy`, or a row that waits 30 seconds for its receipt (`ExecConfig::resend_after`) sends every row not yet deleted again. A receipt that arrives for a frame of an earlier session is ignored.

Delivery is therefore at least once. Repeats are safe because the server ignores a result for a finished command and progress for a command that is no longer active. Before a result row is sent it is checked against the journal: a result the journal no longer stands behind (the command was reopened and runs again) is dropped.

- `busy` holds every row and retries after the longer of `retry_after_secs` and a backoff that doubles from 1 s to 60 s; the backoff resets once rows are receipted. Nothing is dropped while held; only the outbox cap drops metrics, then events, never results
- A `welcome` with `db_restored_since_last_session` marks every retained journal result (7 days) as unacknowledged again and queues the ones not already in the outbox, so the server can settle commands whose results it lost
- `Exec::outbox()` returns the `OutboxWriter` other modules use to queue events and metrics

## Inventory and metrics

`inventory::InventoryCollector` reads the host with sysinfo (blocking, run in `spawn_blocking`) and `inventory::report` queues it as an `inventory` event. It leaves out MAC addresses, serial numbers and pseudo file systems, caps disks and interfaces, and records the Woven build: the target triple exported by `build.rs` (`GW_TARGET`) and the install kind read from the first readable `install-kind` file (`/opt/gameweaver`, `/usr/lib/gameweaver`, or next to the Windows binary; at most 64 bytes, a regular file), `unmanaged` when none is. GPUs are not reported because sysinfo does not cover them. `inventory::set_standing_warnings` is called once by `runtime/boot.rs` with the isolation warning (`isolation_none`) and the drift findings (`ownership_drift`); every inventory carries them (at most 32, control characters removed, 512 bytes each). Game server sizes are reported as 0 for now.

`metrics::run` is started by the service next to the executor. It watches the connection state: when a session starts it reports the inventory, then every 5 s it samples CPU, memory and non-loopback network counters and every third sample it queues a `host_metrics` event (CPU and rates averaged, memory the latest, plus disks, uptime and the load average on Unix). It samples nothing while disconnected, so the outbox holds no stale readings. `RateTracker` turns cumulative interface counters into bytes per second: a new interface contributes nothing until seen twice and a counter that went down (interface restart) counts its new value instead of wrapping. `inventory_refresh` is answered by `inventory::RefreshHandler`, registered in `HandlerRegistry::builtin()`; handlers reach the outbox through `CommandContext::outbox()`.

On the server, `woven/telemetry.rs` subscribes to `inventory` and `host_metrics` frames and to presence. `hello` details and the latest inventory are written to the `hosts` row (`woven_version`, `os`, `arch`, `failed_versions`, `inventory_json`, `install_kind`, `target`). The latest sample stays in memory and goes out on `host:{id}` as `host_metrics`. Samples are averaged per host and minute and written to `host_metrics_1m` when the minute ends (a quiet host is flushed every 15 s); `hosts.metrics_retention` deletes rows past `metrics.host_retention_days`. `woven/update_target.rs` holds the `UpdateTargets` provider in `WovenState`; the default compares the host with the server version and `WovenState::set_update_targets` replaces it.

`tests/it/telemetry.rs` runs Woven against the real server: the inventory and metrics arrive, the install kind comes from the marker file, and `inventory_refresh` makes Woven report again. `gw-server/tests/it/hosts.rs` covers the API, rollups and retention with a fake Woven.

## Tests

`cargo test -p gw-woven` covers config validation, the state stores (a real process abort mid-transaction and after commit, outbox order and cap, sealed secrets absent from the files, replacing `woven.db` with an older copy, the runtime schema lint and N-1 reader, file protection on both OSes), config validation, both path layouts, redaction, the keystore on each OS (Unix modes and symlinks, Windows DACLs for the current user and the service SID, refusal of a widened or inherited DACL) and the service host (start and stop without a service manager, a stop deadline, a failed start, and refusal of a world-readable key on Unix). `tests/it/server_trust.rs` checks that Woven refuses a rogue TLS server whose certificates do not chain to the pinned CA, at enrollment and on later sessions, and sends it nothing. Registering the real Windows service needs elevation and is checked by hand with `gw-woven service install`, `start`, `stop` and `uninstall`.

`tests/it/conn.rs` runs Woven against a real in-process server listener on each database backend the harness provides, reusing the server test support (`gw-server/tests/support`, `gw-db/tests/support/harness.rs`): enrollment with the right pin, a wrong pin that fails before any request reaches the server, the used-token and `--force` paths, `welcome` and heartbeats, a command in and a result out, growing backoff ceilings while the server is down and the reconnect when it returns, renewal with a new key followed by a reconnect, `update_required` and a mid-session revocation that stops the task. The Linux ownership hand-over under root is not covered by automated tests.

`src/exec/tests.rs` drives the executor and pump through a recording `Link`: a panicking handler, per-server order with parallel servers, duplicate ids, results queued offline and delivered in order, the `busy` hold and backoff, replay after a server restore, restart recovery (never for `woven_update`) and the retry that runs again, a stale restart result that is not sent, unknown servers and unsupported kinds, `cancel` (cooperative and aborted), the watchdog, Steam Guard relay and oversized results. `tests/it/exec.rs` runs the executor against the real server and its `CommandService`, sharing the listener helpers in `tests/support/`: a queued command succeeds through the registry, a result produced while Woven is disconnected arrives exactly once after the reconnect, and a command interrupted by a Woven restart is retried by the server and runs.

- Tests: `src/exec/tests.rs` holds each command until the test releases it instead of sleeping, so the serial and parallel checks do not depend on timing.

Back to the [developer guide](README.md).

To check a file truly owned by another account on Windows, run as an Administrator: create a file in a temp dir, `icacls <file> /setowner <other user>`, then confirm that `open_read_untrusted` with the current user's SID fails with `untrusted_file`.

### Shim tests

`cargo nextest run -p gw-shim` runs the unit tests and the integration test binary; its `shim::` module (`tests/it/shim.rs`) starts the real `gw-shim` and `gw-shim-test-game` binaries against an in-process `RuntimeIpc` over a real `runtime.db`: the game surviving an IPC server restart with missed lines replayed in order and no stdin end-of-file, `last-exit.json` written while Woven is down, graceful, timed-out and kill stops, a shutdown signal running each stop spec once, spawn failures, a spec for another server, a shim upgrade while a game runs from the old copy, and (Windows) the nested job killing the game tree when the shim dies. On Linux the in-process tests run the shim outside systemd, so the peer check uses a fixed unit name.

`cargo test -p gw-woven runtime::ipc` covers the endpoint itself: the Windows pipe DACL as read back, a squatted pipe name, unknown and stale launches, a wrong proof (and the shim refusing a server that cannot prove the secret), wrong pids, units and creation times, an unsafe socket directory, oversized frames before and after the handshake, the warning limit and a shim one protocol version behind.

`tests/it/systemd.rs` needs root and systemd and is ignored by default. It installs the test-only unit `packaging/testing/gw-game-test@.service` and checks, under a real unit, survival across an IPC server restart, `systemctl stop` running the stop spec once with reason `shutdown`, and the game tree dying with the shim. Run it on Ubuntu 24.04 (needs `jq`):

```bash
exe=$(cargo test -p gw-shim --test it --no-run --message-format=json | jq -r 'select(.target.name == "it" and .executable != null) | .executable')
sudo GW_SHIM_SYSTEMD_TEST=1 "$exe" --ignored --test-threads=1 systemd::
```

`tests/it/restart.rs` checks the shim surviving a real Woven process restart: step 1 starts the shim and exits without stopping it, step 2 runs in a new process, re-attaches within the 2000 ms threshold, checks the replay and stops the game. Run the test binary directly, not through `cargo test`, because on Windows cargo runs tests in a job that kills the shim when cargo exits:

```bash
exe=$(cargo test -p gw-shim --test it --no-run --message-format=json | jq -r 'select(.target.name == "it" and .executable != null) | .executable')
dir=$(mktemp -d)
GW_SHIM_RESTART_DIR="$dir" "$exe" --ignored --exact restart::restart_step_1_launch_then_exit
GW_SHIM_RESTART_DIR="$dir" "$exe" --ignored --exact restart::restart_step_2_attach_and_stop
```

The same binary's `pipe_acl_hold` (Windows) holds a runtime pipe whose DACL names `GW_SHIM_GAME_SID` as the game account, so an Administrator can run `gw-shim-test-game --probe-pipe <name>` as that account (opens) and as another account (refused with error 5).
