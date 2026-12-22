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
| `src/service/windows.rs` | SCM status reporting, `service install|uninstall|start|stop|status`, ProgramData ACLs, and `service prepare` (game and SteamCMD account folders and DPAPI-stored passwords read from standard input, run by the installer: [windows-packaging.md](windows-packaging.md)) |
| `src/service/windows_ffi.rs` | FFI: `define_windows_service!` entry point and control handler registration |
| `src/exec/mod.rs` | `Exec` (wires the executor and the outbox pump to the connection), `ExecConfig`, `CommandError`, the stable failure codes, the `Link` seam |
| `src/exec/executor.rs` | journaling, deduplication, `ack`, routing, per-server order and the execution slots, `cancel` and Steam Guard relay, restart recovery |
| `src/exec/supervisor_tasks.rs` | the `JoinSet` the commands run in, outcome mapping (panics, aborts), the watchdog |
| `src/exec/outbox_pump.rs` | `OutboxWriter` and the pump: ordered delivery, confirmation, `busy` hold and backoff, replay after a server restore |
| `src/exec/handlers.rs` | `Handler`, `CommandContext` and the append-only `HandlerRegistry::builtin` list |
| `src/exec/handlers/config_apply.rs` | the `config_apply` handler: confined, capped, atomic config writes, hashes and the ownership hand-back hook; see [Config apply](#config-apply) |
| `src/exec/handlers/lifecycle.rs` | the `server_start`, `server_stop`, `server_restart` and `server_kill` handlers over the `Runtime`, registered by `Woven::connect` |
| `src/exec/handlers/uninstall.rs` | the `server_uninstall` handler: stop, launch file and server directory removal, state cleanup; see [Uninstall](#uninstall) |
| `src/inventory.rs` | the host inventory (OS, CPU, memory, disks, interfaces, Woven build and install kind), `inventory_refresh` handler |
| `src/metrics.rs` | host metric sampling, network rates, 15 s averaging and the reporter that sends inventory on connect and metrics while a session is up |
| `src/runtime/mod.rs` | the `Runtime` trait (attach, start, stop, kill, status, orphans, condition, last lines, changes), its contract and `stop_all`; `runtime/fake.rs` is the test runtime |
| `src/runtime/native.rs` | `NativeRuntime`, the runtime Woven runs, and its seams `ServerHost`, `ShimLink` and `RconStop`; see [Native runtime](#native-runtime) |
| `src/runtime/host.rs` | `IsolatedHost`: the `ServerHost` of a real host over the isolation launcher (unit identity, job identity, stop, kill, orphan sweep) |
| `src/runtime/boot.rs` | brings the native runtime up at Woven start: isolation warnings, drift check, runtime directory, endpoint, sink |
| `src/runtime/launch.rs` | the launch plan from a stored definition: argv, interpreter allowlist (`Interpreters`), environment, stop spec, readiness plan, `LaunchValueSource` |
| `src/runtime/readiness.rs` | readiness checks (port, query, console pattern), the stall deadline and the socket-table `PortProbe` |
| `src/runtime/state.rs` | `Observed`: each server's launch phase, condition, console tail and readiness signal, in memory |
| `src/runtime/supervisor.rs` | `Supervisor`, the `ShimEventSink` Woven binds the endpoint with: console tail and feed, exits, host warnings |
| `src/runtime/attach.rs` | re-attach helpers: `Identity`, reading `last-exit.json` of a launch |
| `src/runtime/net_windows_ffi.rs` | FFI: the TCP listener and UDP socket tables for readiness port checks |
| `src/runtime/probe.rs` | `QueryProbe`: runs the definition's query (A2S or Minecraft) against loopback and returns a `ProbeOutcome` for readiness, health and the player count; see [query-probes](query-probes.md) |
| `src/runtime/ipc_server.rs` | `RuntimeIpc`: the local endpoint shims dial, sessions, replay and the console position, `IpcHandle` and the `ShimEventSink` seam; see [Game server shim and runtime IPC](#game-server-shim-and-runtime-ipc) |
| `src/runtime/ipc_auth.rs` | the peer check against the `runtime.db` record (Linux unit by cgroup, Windows pid and creation time) and Woven's side of the HMAC handshake |
| `src/runtime/ipc_windows_ffi.rs` | FFI: pipe instances with a security descriptor, the client pid and process creation times |
| `src/runtime/isolation.rs` | `IsolationLauncher` (server launch, short-lived tasks), `IsolationMode`, `RunAs`, the `GameOwnerHandBack` for `config_apply`, drift check and permission repair; see [Game process isolation](#game-process-isolation) |
| `src/runtime/isolation_linux.rs` | Linux side: `systemctl` calls, the launch spec and secret files, group ownership, default ACLs, the repair walk and drift checks |
| `src/runtime/isolation_windows.rs` | Windows side: the suspended shim in its named job, task jobs, the stored game password, `prepare_layout` DACLs, ownership checks and repair |
| `src/runtime/isolation_windows_ffi.rs` | FFI: Job Objects, `LogonUserW`, privileges, `CreateProcess(AsUser)W` with a handle list, account SIDs, DPAPI, resetting a DACL to inherited |
| `src/reconcile.rs` | the reconciler: boot re-attach and classification, the 10 s pass, crash-loop policy, host reboot detection, the per-server gate and the `desired_state_sync` handler |
| `src/console/mod.rs` | `Console`: the console pipeline Woven starts with the runtime (capture task, RCON client, `console_input` and `rcon_command` handlers); see [Console and RCON](#console-and-rcon) |
| `src/console/capture.rs` | `ConsoleCapture`: cleans, dedupes and batches lines from the supervisor's console feed into `console_mark` and `console_lines` outbox events, bounded, with lost-range marks |
| `src/console/rcon.rs` | `RconClient` (Source RCON, loopback only, bounded framing), `RconTargets` and `LaunchValueTargets` (port and password from the launch values), the `RconStop` implementation |
| `src/exec/handlers/console.rs` | the `console_input` and `rcon_command` handlers over the `StdinLink` and `RconClient` seams |
| `config/woven.example.toml` | annotated config reference |
| `packaging/systemd/gameweaver-woven.service` | the systemd unit |
| `packaging/systemd/gw-game@.service`, `packaging/linux/polkit/50-gameweaver-woven.rules` | the game server template unit and the polkit rule that lets Woven start, stop and kill it |
| `src/steamcmd/mod.rs` | `SteamInstaller`: stop, disk pre-flight, bootstrap, link removal before and after, the run with retries, the build id; see [SteamCMD install](#steamcmd-install) |
| `src/steamcmd/runner.rs`, `errors.rs`, `manifest.rs` | the private runscript, the run over `run_task(RunAs::Steam)` with the Steam Guard pause, the output parser and error codes, `appmanifest_<id>.acf` |
| `src/steamcmd/layout.rs`, `bootstrap.rs` | per-host Steam paths and the `TaskSpec`; the pinned SteamCMD archive download, per-login homes, the Linux 32-bit check |
| `src/steamcmd/relay.rs` | `gw-woven steam-task`, run by `gw-steam@.service` as `gameweaver-steam` (Linux) |
| `src/exec/handlers/install_steam.rs` | handler for `server_install` and `server_update` of Steam games; fetches the `SteamSource` from the server; other commands go to the handler registered before it |
| `packaging/systemd/gw-steam.socket`, `gw-steam@.service`, `packaging/linux/tmpfiles.d/gameweaver-steam.conf` | the SteamCMD socket, the per-connection unit that runs SteamCMD as `gameweaver-steam`, and its directories |
| `src/files/mod.rs`, `src/files/transfer.rs` | file manager operations on a `Confined` root (list, read, checked writes, delete, rename, mkdir), `TrustedOwners`, and the HTTP client of the transfer channel; see [File manager](#file-manager) |
| `src/files/scan.rs` | the install discovery scan behind `discovery_scan` (served by the file handlers); see [Install discovery scan](#install-discovery-scan) |
| `src/exec/handlers/files.rs` | the `file_list`, `file_read`, `file_write`, `file_delete`, `file_rename`, `file_mkdir` and `repair_permissions` handlers |
| `src/state/` | `StateStore` over `woven.db` and `runtime.db`: repositories (`servers.rs`, `outbox.rs`, `journal.rs`, `runtime.rs`, `reconcile.rs`), sealing (`secrets.rs`), the runtime schema lint (`runtime_db.rs`); see [Local state](#local-state) |
| `src/install/` | manual game install, update and rollback (`manual.rs`), resumable download (`download.rs`), first-run discovery, Java and acceptance checks (`requirements.rs`); handler in `src/exec/handlers/install_manual.rs`; see [Manual install](#manual-install) |
| `src/runtime/launch_values.rs`, `src/runtime/port_check.rs`, `src/exec/handlers/ports.rs` | sealed launch values per server, the pre-start port check and the `launch_values_set` and `port_status` handlers; see [Launch values and ports](#launch-values-and-ports) |
| `src/backup/`, `src/exec/handlers/backup.rs` | backup archives (tar and zstd), restore, the `backup-task` child and the four backup handlers; see [Backups](#backups) |
| `src/mods.rs`, `src/exec/handlers/mods.rs` | mod install and uninstall and the per-mod file records in `woven.db`; see [Mods](#mods) |
| `src/update.rs`, `src/exec/handlers/woven_update.rs` | self-update through the update helper: verification, download, drain, `woven.db` snapshot and hand-over, and at boot the helper recovery, the `woven.db` restore and the health confirmation; see [Self-update](#self-update) |
| `src/metrics_server.rs`, `src/exec/handlers/logs.rs` | per-server metrics reporter and the `log_fetch` handler; see [Per-server metrics and logs](#per-server-metrics-and-logs) |

`#[allow(unsafe_code)]` appears only on the FFI modules (`keystore_windows_ffi.rs`, `service/windows_ffi.rs`, `runtime/ipc_windows_ffi.rs`, `runtime/isolation_windows_ffi.rs`, `runtime/net_windows_ffi.rs`). `service/windows_ffi.rs` contains no hand-written `unsafe` block; the allowance covers the `extern "system"` function and argument parsing the `windows-service` macro expands to.

## Service life cycle

`ServiceHost` runs a `HostedService` on its own Tokio runtime and reports each phase to a `StatusSink`: `StartPending`, `Running`, `StopPending`, then `Stopped`. The same host serves all three modes:

| Mode | Sink | Stop trigger | Logs |
| --- | --- | --- | --- |
| `run --console` | log only | Ctrl+C, SIGTERM | stderr |
| systemd (`run`) | `sd_notify` `READY=1` and `STOPPING=1` | SIGTERM | stdout to journald |
| Windows service (`run`) | SCM status with checkpoints and wait hints | SCM stop or pre-shutdown control | daily file, 14 kept |

A stop has 8 s (`STOP_DEADLINE`) before the host gives up waiting; the reported stop wait hint is 10 s. A plain stop never stops game servers.

Windows host shutdown ([ADR 0002](adr/0002-game-process-isolation.md#windows-host-shutdown)): the service accepts `STOP` and `PRESHUTDOWN` (which excludes the plain shutdown notice), and `service install` sets the pre-shutdown timeout to 180 s. On pre-shutdown Woven stops the reconciler, then stops every running game server through the runtime in parallel, each with its definition's graceful timeout, within 160 s, and only then reports `Stopped`. Meanwhile the host repeats `StopPending` every 5 s and allows 170 s (`HOST_SHUTDOWN_DEADLINE`). Services installed before this change keep the 10 s default until reinstalled. On Linux systemd stops the `gw-game@` units itself at shutdown. A failed start or run reports `Stopped` with a service-specific exit code, and the Windows service enables failure actions for non-crash failures, so the 10/30/60 s restarts apply to both.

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

For game processes the unit adds `SupplementaryGroups=gameweaver-game` (shared server files and the IPC socket group) and `RuntimeDirectory=gameweaver-woven` with mode 0750 and `RuntimeDirectoryPreserve=yes`, so running shims keep their socket while Woven restarts. Woven starts game units through polkit, not through any directive here; see [Game process isolation](#game-process-isolation).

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
| `woven.db` | `servers` (with `desired_state`), `outbox`, `local_secrets`, `settings`, `server_mods` | snapshotted and restored (call `StateStore::checkpoint_woven` before copying so the copy is one complete file) |
| `runtime.db` | `server_runtime`, `server_step_runtime`, `runtime_secrets`, `command_journal`, `host_boot`, `server_reconcile` | never touched: game servers keep running through a rollback |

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
| `server_uninstall` | `src/exec/handlers/uninstall.rs`, registered by `Woven::connect`; see [Uninstall](#uninstall) |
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

The pump sends outbox rows in id order while a session is up, paced by the connection, with at most 256 frames waiting for an answer (`ExecConfig::max_in_flight`). The server answers `result`, `progress` and `event` frames with a `receipt` naming their envelope ids once it has stored them or deliberately ignored them (see [protocol](protocol.md#delivery)). Only then is the row deleted and, for a result, the journal entry marked acknowledged. Rows are deleted in id order: a receipted row behind one still waiting stays until that one is receipted, so a resend never replays an older state event after a newer one.

A session that ends, a `busy`, or a row that waits 30 seconds for its receipt (`ExecConfig::resend_after`) sends every row not yet deleted again. A receipt that arrives for a frame of an earlier session is ignored.

Delivery is therefore at least once. Repeats are safe because the server ignores a result for a finished command and progress for a command that is no longer active. Before a result row is sent it is checked against the journal: a result the journal no longer stands behind (the command was reopened and runs again) is dropped.

- `busy` holds every row and retries after the longer of `retry_after_secs` and a backoff that doubles from 1 s to 60 s; the backoff resets once rows are receipted. Nothing is dropped while held; only the outbox cap drops metrics, then events, never results
- A `welcome` with `db_restored_since_last_session` marks every retained journal result (7 days) as unacknowledged again and queues the ones not already in the outbox, so the server can settle commands whose results it lost
- `Exec::outbox()` returns the `OutboxWriter` other modules use to queue events and metrics

## Config apply

`src/exec/handlers/config_apply.rs` handles `config_apply`. Each `ConfigFile` of the command is a path inside the server's install directory plus either whole `content` or an `edit` (`ConfigEdit`): a format (`ini`, `json`, `xml`, `raw`, `deleted`), a mode (`merge`, `overwrite`), the rendered `items`, an optional `max_bytes`, `restart_required` and the `resource` name. Items are merged by the [format engine](game-definitions.md#config-file-formats) in `gw-gamedef`; the handler only does the file work:

1. The path passes `validate_relative` and every access goes through the server's `Confined` root, so `..`, absolute, drive and stream paths and links that leave the root fail with `invalid_path` or `io` before anything is written. An existing file that is a link, directory or special file is refused (`link_refused`, `is_directory`, `not_a_file`)
2. The existing file is read with a cap (`edit.max_bytes`, default 1 MiB, never above 4 MiB) and must be UTF-8 for a merge (`config_not_utf8`); a result above the cap fails with `file_too_large`. A merge that cannot be done (broken existing file, conflict, bad locator or value) fails with `config_invalid` and leaves the file untouched
3. A file whose bytes would not change is not written. Otherwise parents are created and the file is written with `atomic::write`, then the ownership hook runs
4. `deleted` removes the file (a link is removed as a link); a missing file is not an error

The result is `ResultData::ConfigApplied`: per file the path, resource, SHA-256 (none for a deleted file) and whether it changed; `config_hash`, a SHA-256 over the `path NUL digest LF` lines sorted by path; and `restart_required` when a changed file's edit asked for one. A `Full` scope also stores `config_hash` in `servers.config_hash`; a single-resource scope does not, because it covers only part of the configuration. Applying while the server runs is allowed; Woven never restarts it.

An atomic write keeps the mode bits of the file it replaces, but the new file belongs to the account Woven runs as. `ConfigApply::with_hand_back` takes an `OwnershipHandBack`; `HandlerRegistry::builtin` registers `GameOwnerHandBack::detect()`, which makes the written file (and directories created for it) usable by the game account without changing its owner: on Linux group `gameweaver-game` with group read-write, on Windows a check for the inherited game entry. Without a game account (`isolation = "none"`) it does nothing, like `KeepOwner`.

Tests in `src/exec/handlers/config_apply/tests.rs` write into a temp root and cover merge and rewrite idempotence, escaping paths (also a symlink out of the root on Unix), delete, the size cap, unmergeable files, overwrite, the restart flag, the hand-back hook and the aggregate hash.

## Inventory and metrics

`inventory::InventoryCollector` reads the host with sysinfo (blocking, run in `spawn_blocking`) and `inventory::report` queues it as an `inventory` event. It leaves out MAC addresses, serial numbers and pseudo file systems, caps disks and interfaces, and records the Woven build: the target triple exported by `build.rs` (`GW_TARGET`) and the install kind read from the first readable `install-kind` file (`/opt/gameweaver`, `/usr/lib/gameweaver`, or next to the Windows binary; at most 64 bytes, a regular file), `unmanaged` when none is. GPUs are not reported because sysinfo does not cover them. `inventory::set_standing_warnings` is called once by `runtime/boot.rs` with the isolation warning (`isolation_none`) and the drift findings (`ownership_drift`); every inventory carries them (at most 32, control characters removed, 512 bytes each). Game server sizes are reported as 0 for now.

`metrics::run` is started by the service next to the executor. It watches the connection state: when a session starts it reports the inventory, then every 5 s it samples CPU, memory and non-loopback network counters and every third sample it queues a `host_metrics` event (CPU and rates averaged, memory the latest, plus disks, uptime and the load average on Unix). It samples nothing while disconnected, so the outbox holds no stale readings. `RateTracker` turns cumulative interface counters into bytes per second: a new interface contributes nothing until seen twice and a counter that went down (interface restart) counts its new value instead of wrapping. `inventory_refresh` is answered by `inventory::RefreshHandler`, registered in `HandlerRegistry::builtin()`; handlers reach the outbox through `CommandContext::outbox()`.

On the server, `woven/telemetry.rs` subscribes to `inventory` and `host_metrics` frames and to presence. `hello` details and the latest inventory are written to the `hosts` row (`woven_version`, `os`, `arch`, `failed_versions`, `inventory_json`, `install_kind`, `target`). The latest sample stays in memory and goes out on `host:{id}` as `host_metrics`. Samples are averaged per host and minute and written to `host_metrics_1m` when the minute ends (a quiet host is flushed every 15 s); `hosts.metrics_retention` deletes rows past `metrics.host_retention_days`. `woven/update_target.rs` holds the `UpdateTargets` provider in `WovenState`; the default compares the host with the server version and `WovenState::set_update_targets` replaces it.

`tests/it/telemetry.rs` runs Woven against the real server: the inventory and metrics arrive, the install kind comes from the marker file, and `inventory_refresh` makes Woven report again. `gw-server/tests/it/hosts.rs` covers the API, rollups and retention with a fake Woven.

## Reconciliation

`src/reconcile.rs` keeps each game server's actual state at its desired state. `src/runtime/mod.rs` is the seam it drives: the `Runtime` trait (`attach_all`, `start`, `stop`, `kill`, `status`, `orphans`, plus `condition`, `last_lines` and `changes`) and the contract every implementation keeps, written on the module. `NativeRuntime` implements it; `runtime/fake.rs` is the in-memory runtime the tests use. `run` builds the native runtime at start (`Woven::with_native_runtime`); when it cannot (no game account, endpoint squatted) Woven logs a host warning and runs without one, leaving game servers alone. Tests set a runtime with `Woven::with_runtime`.

Boot order in `Woven::serve`, before any server connection:

1. `Reconciler::boot` stores the host boot id in `host_boot` (Linux `/proc/sys/kernel/random/boot_id`, elsewhere `boot_time:<secs>` from the boot time, matched within 60 s) and compares it with the previous one
2. `attach_all` adopts servers that kept running (reported once with reason `reattached`) and reports the ones that ended while Woven was down or whose identity no longer matches (never signalled). `orphans` are logged as host warnings and never killed
3. A server that ended while Woven was down is a host reboot when the boot id changed (no crash count, no crash event; a server that should run is started like any other, under the crash-loop policy), otherwise a crash unless the exit followed a stop request
4. One pass runs, then the loop runs every 10 s and when woken, with or without a connection

Each pass, per server in `woven.db` (servers in `not_installed`, `installing` or `updating` are skipped):

| Desired | Actual | Action |
| --- | --- | --- |
| running | stopped, or crashed | start when the backoff allows; a new crash is counted first |
| running | starting, running, stopping | none |
| stopped | running | none; reported once as drift after 30 s |
| stopped | stopped or crashed | none |

- Crash-loop policy (`RestartPolicy`): 5 restarts per 10-minute window, waiting 5 s, 15 s, 45 s, 2 min and 5 min; the next crash stops restarts, a host reboot does not lift that, and only a user start, restart, stop or kill command or a changed desired state does (it clears the stop, the backoff, the crash counter and the window, so the server gets the full 5 restarts again). Reboots, Woven restarts and unchanged syncs never reset it. A failed start counts like a crash. Counters, the next start time and the stop live in `runtime.db` `server_reconcile`, kept across launches and Woven restarts
- `ServerGate` is one lock per server. `Reconciler::install` wraps the handlers of every kind the executor serialises per server so they hold the lock while they run, and the reconciler skips a locked server. The wrappers of `server_start`, `server_restart`, `server_stop` and the unlocked `server_kill` also record the user's intent (desired state and resetting the crash-loop limit) before the handler runs
- `desired_state_sync` stores `desired_state` for servers in local state and ignores the rest; a sync older than one already applied (by `generation`, within 10 minutes) is ignored, because two syncs can run at once
- `server_state` events go out on transitions only (the stored `actual_state` is the baseline) with the reason in `detail`: `user`, `reconcile`, `crash`, `boot`, `host_reboot` or `reattached`. A runtime condition is sent as the `detail` of the unchanged state, once when it appears (`stalled` while starting, `unresponsive` while running) and once when it clears. Every report carries `config_hash` when one is stored; a crash also carries `console_tail`, the last 50 console lines. Before the executor starts they are written to the outbox directly; afterwards through `Exec::outbox()`
- The loop also runs whenever the runtime's `changes()` counter moves (a server became ready, stalled, crashed or stopped), so reports do not wait for the next 10 s pass

A restart interrupted by a Woven restart is answered `woven_restarted` by the executor and `server_restart` is not retried, so the reconciler alone brings the game back, once.

`src/reconcile/tests.rs` covers boot without a connection, adoption without a start or stop, crash restarts through the whole policy, failed starts, the gate and a running command, a sync applied within one loop through the executor, stale syncs, the loop while offline, a host reboot that starts wanted servers, the restart limit holding through a reboot until a user start, the full restart allowance after a user start, a same-boot crash, mismatches and orphans, and the interrupted restart. On the server, `servers/desired_state.rs` (`DesiredStates`, `WovenState::desired_states`) queues `desired_state_sync` commands on connect and on `changed` while the host is online, from a `DesiredStateSource` the game server feature registers; `gw-server/tests/it/servers_desired_state.rs` drives it with a fake Woven.

## Game server shim and runtime IPC

Each game server runs under its own `gw-shim` process ([ADR 0003](adr/0003-persistent-game-processes.md)), so a Woven restart or update never touches a running game. The shim owns the game's stdin, stdout and stderr, keeps the console log and reports to Woven over a local endpoint; Woven only ever talks to the shim.

`crates/gw-shim`:

| Path | What lives there |
| --- | --- |
| `src/protocol.rs` | the IPC messages, length-prefixed JSON framing (64 KiB cap), protocol versions, HMAC proofs and secrets; shared with Woven (Woven depends on the crate without its default `shim` feature) |
| `src/spec.rs` | `LaunchSpec`, the launch file Woven writes: program and argv, cwd, server dir, environment allowlist, stop spec, log limits, IPC endpoint; strict parsing and validation |
| `src/last_exit.rs` | `server_dir/.gameweaver/last-exit.json`: code, signal, time, reason and last sequence number of the launch |
| `src/placement.rs` | the packaged shim path on Linux and the versioned copies under `runtime\shim\<version>` on Windows (`VersionedShims::ensure` and `prune`) |
| `src/supervisor.rs` | the shim's main loop: start the game, route output, stdin and stop requests, write `last-exit.json`, report the exit |
| `src/console_log.rs` | sequence numbers, the in-memory ring and the rolling `console.log` |
| `src/stdio.rs`, `src/stop.rs` | output line framing and the stdin writer; the stop state machine and the stop spec |
| `src/ipc_client.rs` | dialling Woven with backoff, the handshake, replay and exit reporting |
| `src/secret.rs`, `src/platform.rs`, `src/ffi_windows.rs` | the per-launch secret source, process groups and signals, and the Windows FFI (nested kill job, `CTRL_BREAK_EVENT`, inherited handles, pipe client) |
| `src/bin/test_game.rs` | `gw-shim-test-game`, the echo game the tests drive (feature `test-game`, never packaged) |

### Launch contract

`gw-shim --server <id>[-s<n>] --spec <path> [--secret-handle <n>] [--job-handle <n>]`

- `--server` is the instance: the server id for a server's primary launch step, `<id>-s<n>` (n = 1 to 3, lowercase, nothing else accepted; `spec::parse_instance`) for its other launch steps. A step's spec carries `step` (`index`, `key`, `channel_id`); the shim attaches to Woven, records its exit and keeps its console log under the channel id and `server_dir/.gameweaver/s<n>/` instead of the server id and `.gameweaver/`

- The spec file is written by Woven and read-only to the game account. The shim refuses a spec over 1 MiB, with unknown fields, a relative program, cwd or server dir, a server id or step index other than `--server`, a step whose channel id is nil or the server id, or a stop spec that does not fit its method (a `stdin` stop needs a command, a `signal` stop must not have one; the graceful timeout is 1 to 3600 s)
- The game gets a clean environment: only the variables named in `inherit_env` plus the spec's `env`. On Windows include `SystemRoot`. RCON stops are not run by the shim: map them to the `signal` method and let Woven send the RCON command first
- The per-launch secret (32 random bytes) never appears in argv or the environment. On Linux it is the systemd credential `ipc-secret` (`LoadCredential=`, read from `$CREDENTIALS_DIRECTORY`). On Windows it is the read end of an anonymous pipe the shim inherits (`--secret-handle`; `ffi_windows::inheritable_secret_pipe` creates it), which the shim reads to the end and closes
- `--job-handle` (Windows) is Woven's query handle to the per-server job. The shim clears its inherit flag so the game never inherits it, then puts itself and the game in a nested job with `KILL_ON_JOB_CLOSE`
- Windows child processes inherit every inheritable handle of their parent, not just their stdio. Woven must start the shim with an explicit handle list (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`) holding only the secret pipe, the job handle and the shim's stdio, and the shim clears the inherit flag on its own standard handles before it starts the game
- On Windows the shim needs a console: start it with `CREATE_NO_WINDOW`, never `DETACHED_PROCESS`. Without one, `CTRL_BREAK_EVENT` cannot reach the game and the shim gets no shutdown event
- Exit codes: 0 when the game's exit was recorded, 2 when the game could not be started (recorded as `spawn_failed`), 1 for a setup error (bad arguments, spec or secret)

### Console and stdin

The game runs in its own process group with piped stdio. Output is split into lines of at most 4 KiB, numbered with a sequence that starts at 1 for each launch, appended to `server_dir/.gameweaver/console.log` (rolling, 10 MiB x 3 by default, each file starting with a `#gw-console v1 launch=<id>` header) and kept in a ring of 5 000 lines. The shim keeps the game's stdin open for its whole life, so the game never sees end-of-file while Woven is away. Stdin lines from Woven are single lines of at most 4 KiB without control characters; the queue holds 64 lines and Woven gets `busy` when it is full.

### Runtime IPC

`src/runtime/ipc_server.rs` (`RuntimeIpc`) listens on `/run/gameweaver-woven/runtime.sock` (Linux) or `\\.\pipe\gameweaver-woven-runtime` (Windows):

- **Linux**: the directory must be owned by Woven and not writable by group or others, otherwise `bind` fails. The socket is mode 0660 with group `gameweaver-game` (`IpcServerConfig::socket_group`). A stale socket is replaced, any other file is refused
- **Windows**: the first instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a squatted pipe name fails `bind` instead of being shared. The DACL is protected and grants SYSTEM and Woven full access and the game account only connect, read and write (`0x00100083`). Remote clients are rejected
- **Peer check** (`ipc_auth.rs`): before any secret is used, the connecting process must be the shim on record in `runtime.db`. On Linux the `SO_PEERCRED` pid must be the unit's main pid and its cgroup must belong to the recorded unit (`gw-game@<server>.service`, or `gw-game@<server>-s<n>.service` for another launch step). On Windows the client pid and the process creation time must match the stored `shim_pid` and `shim_created_at`
- **Handshake**: `Hello` (server, launch, shim version, protocol, nonce), `Challenge` (Woven's proof and nonce), `Proof`, `Welcome`. Both proofs are HMAC-SHA256 under the launch secret over the role, the server id and both nonces, so the shim checks Woven's proof before it sends anything and a squatting server learns nothing. Woven picks the lower of the two protocol versions and accepts the current and the previous one. An unknown server or launch, a failed peer check or proof, or a bad frame gets a generic `Rejected` and a host warning (at most 20 per minute, then a summary)
- **After the handshake**: Woven sends `Replay{since_seq}` from the stored position and the shim sends every later line from its ring, or from `console.log` when the ring has moved on, then lives lines. Lines that are missing from both reach Woven as a `Gap`. Woven checks every batch (contiguous, at most 4 KiB per line), drops lines it already has and stores the highest delivered sequence in `runtime.db` at most once a second and on exit or detach. Pings every 20 s; a connection idle for 60 s is closed
- **While Woven is away**: the shim keeps the game running, keeps writing the log and re-dials every 50 ms, doubling to 500 ms. When the game exits it writes `last-exit.json`, waits up to 3 s for Woven's `ExitedAck`, and exits; Woven reads the file on its next start and ignores one from another launch

The rest of Woven uses it through two seams:

- `IpcHandle` (cheap to clone): `is_attached`, `wait_attached`, `send_stdin`, `request_stop` (graceful or kill), `replay_since`, `detach` and `stats`
- `ShimEventSink`, implemented by the supervisor and the console pipeline: `Attached`, `Console` lines, `Gap`, `Exited` (the exit report) and `Detached` events, plus host warnings

A graceful stop runs the stop spec once: the stdin command, or `SIGTERM` to the game's process group (Linux) or `CTRL_BREAK_EVENT` to it (Windows). After `graceful_timeout_secs` the shim kills the group. An OS stop request (`SIGTERM` from the unit, a console shutdown event on Windows) does the same and records reason `shutdown`; see [ADR 0003](adr/0003-persistent-game-processes.md#shim-shutdown-and-host-reboot) for host reboots.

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

## Game process isolation

`src/runtime/isolation.rs` runs game servers as `gameweaver-game`, detached from Woven, per [ADR 0002](adr/0002-game-process-isolation.md) (properties and trade-offs) and [ADR 0003](adr/0003-persistent-game-processes.md) (mechanism). The native runtime (`runtime/boot.rs`, `runtime/host.rs`) uses it like this:

1. At start (`boot::start`): `IsolationLauncher::new(IsolationConfig::from_woven(&paths, &config))` (fails when the game account is missing), `check_drift` findings and `IsolationMode::host_warning()` (for `isolation = "none"`) as host warnings, and on Linux `prepare_runtime_dir(LINUX_RUNTIME_DIR, game_gid)` before the IPC socket is bound
2. Before the first install: `prepare_server_dir(&config, server_id)` creates the server directory with the ownership policy
3. Launch: `launch_server(ServerLaunch { spec, secret, limits }, &runtime_repo)` writes the spec and secret, stores the record with `register_launch`, starts the shim and stores the Linux unit identity. Callers that need the steps apart use `prepare_server` and `PendingLaunch::start`; dropping a `PendingLaunch` undoes it (Linux removes the files, Windows kills the suspended shim)
4. Stop and kill: Linux `SystemdUnits::stop` and `kill` (`systemctl stop` blocks until the unit stops); Windows `ServerJob::open(server_id)` then `terminate`, after the shim's graceful stop over IPC
5. Tasks: `run_task(TaskSpec, RunAs::Woven)` for backups and restores; `RunAs::Steam` for SteamCMD (Windows: a `gameweaver-steam` token; Linux: a connection to `gw-steam.socket`, which accepts only the `SteamTaskRequest` a SteamCMD `TaskSpec` maps to); `RunAs::GameUser` is supported on Windows and, with isolation off, on Linux
6. Permissions: `repair_permissions` (a server directory below `servers_root`) runs after installs and restores, and on request through the `repair_permissions` command (`POST /api/v1/servers/{id}/files/repair-permissions`); see [File manager](#file-manager)

The pre-start check on Linux reads `LoadState`, `User`, `TimeoutStopUSec` and `ReadWritePaths` from `systemctl show` and refuses a unit that is missing, runs as the wrong account, stops too early for the server's graceful timeout or cannot write the server directory. Each refusal names the drop-in that fixes it.

Tests in the four modules cover the template and polkit rule text (the rule is also evaluated under Node when it is installed), timespans, `systemctl` arguments, ACL encoding, Windows quoting and environment blocks, Job Object limits read back, a server job that outlives its handle and a task job that does not, a memory hog stopped by a job limit, DPAPI, stored passwords, DACL layout and drift, hand-back and repair on both OSes, link refusal and Woven tasks. Launching as the real game account needs root or Administrator rights and is checked by the owner scripts.

## Native runtime

`NativeRuntime` (`src/runtime/native.rs`) is the `Runtime` Woven runs. It is built from `NativeParts`: the state store, a `ServerHost` (OS side; `IsolatedHost` on a real host), a `ShimLink` (`IpcHandle`), the `Observed` state it shares with the `Supervisor` sink, a `LaunchValueSource`, a `PortProbe` and an optional `RconStop`, plus `NativeConfig` (timings, interpreters, endpoint, `step_start_gap`).

### Launch steps

A definition may have up to 4 launch steps per OS ([Launch rules](game-definitions.md#launch-rules)). Each runs under its own shim, isolated as the game account exactly like a single step: its own unit or job, spec, secret and console. One is the primary (marked `primary`, else the last in start order); it is the game and decides the server's state.

| | Primary step | Other steps (start-order index n = 1 to 3, primary skipped) |
| --- | --- | --- |
| Instance (`isolation::Instance`) | `<id>` | `<id>-s<n>` |
| Linux unit | `gw-game@<id>.service` | `gw-game@<id>-s<n>.service` |
| Windows job | `Global\gameweaver-<id>` | `Global\gameweaver-<id>-s<n>` |
| Spec dir and secret | `<runtime_dir>/<id>/`, `<id>.secret` | `<runtime_dir>/<id>-s<n>/`, `<id>-s<n>.secret` |
| IPC id, observed and console key | the server id | the channel `gw_protocol::launch::step_channel(id, key)` (SHA-256 of the server id and key, UUID v8); local to the host, never sent to or accepted from the server |
| Record in `runtime.db` | `server_runtime` | `server_step_runtime` (migration `20261220180000_server_steps`, keyed by server and step key; `RuntimeRecord::step`) |
| Shim state | `.gameweaver/` | `.gameweaver/s<n>/` |
| Console topic | `console:{id}` | `console:{id}:{key}` |
| Console input | `console_input` without `step` | `console_input` with `step: <key>` |
| Log key (server) | `console[.N]` | `<key>:console[.N]` |
| Stop spec | the definition's | `signal` with the definition's graceful timeout |

A single-step server is unchanged: same unit, job, records, spec (no `step` field) and topic. An older Woven after a rollback still adopts the primary (its record and names are unchanged); it ignores `server_step_runtime`, and neither its unit list parser nor its Windows orphan sweep matches step instances, so it never signals a step process.

### Start

1. A server whose launch is alive is left alone (state-based no-op), except that its launch steps that are not running are started again (a user's start of a `degraded` server). A runtime record whose process still runs refuses the start; one whose process is gone is cleared. Step records left from an earlier launch are stopped when their identity matches and cleared, never signalled when it does not
2. The stored definition is parsed and validated again; `LaunchValueSource::values` supplies placeholder values and ports (`RecordValues`, the default, supplies only `install_dir`); a template that needs a missing value fails the start naming it
3. `launch::build_set` builds every launch step for this OS in start order from one set of values (more than 4 are refused) and the primary's `LaunchPlan`: for each step the absolute program (install-dir file or an interpreter from `[runtime.interpreters]`, never `PATH`), the environment (Linux: `PATH`, `HOME` = install dir, `LANG`, then the step's `env`; Windows: the shim's minimal set plus `PATH`), the shim stop spec (RCON stops become signal stops) and the readiness plan
4. A new launch id and secret; the server directory and working directory are the install dir, which the launcher confines to `servers_root`
5. `ServerHost::launch` stores the record before the shim can dial and removes it when the start fails. The launch is observed as `Starting`. Steps start in order under one launch id; after each step but the last Woven waits for its shim to dial (up to the attach wait), then `step_start_gap` (2 s), and checks it still runs. A step that ended fails the start with `step_failed: launch step <key> ended during the start`; the steps already started are stopped in reverse order
6. A monitor task waits for readiness of the primary step only: any check passing (port listening in the host socket table, query answering, a console line matching the pattern) makes it `Running`. Checks that cannot be evaluated (a port without a number) are logged and skipped; no evaluable check means ready at once. After the stall timeout the server is reported `stalled` and keeps running. While ready, the query probe runs every 10 s; 3 failures in a row report `unresponsive`, never a kill

### Stop and kill

- Stop: nothing to do when no launch runs (a crashed server settles as stopped). Otherwise the RCON stop command when there is a client, then the shim's graceful stop over IPC, or `systemctl stop` when the shim is not connected (Linux; Windows has no equivalent and goes to the kill). Woven waits the graceful timeout plus 15 s, then kills: the shim's kill, then after 5 s `systemctl kill` or the job's `TerminateJobObject`. The record is cleared when the launch is gone
- Kill: the same kill path at once, for every launch step in parallel
- Several launch steps stop in reverse start order: each one is stopped (graceful, then kill) before the step started before it. The primary gets the RCON stop and its definition's stop; the server reads `stopping` until every step ended, and a step that survives its kill fails the stop naming it
- When the primary step exits on its own (a crash), a guard task stops the other steps in reverse order; the reconciler counts one crash for the server. A non-primary step that is down while the primary runs makes `Runtime::condition` report `degraded`; the server keeps running. Every state report while the server is starting or running carries `degraded_steps` (the keys from `Runtime::degraded_steps`, in start order; empty when all run), and the `degraded` report also says it as text in `detail` (`degraded: <keys>`). A change in the set of down steps is reported again
- Exits reach `Supervisor` as `Exited`: the launch ends (a crash unless a stop was requested or in progress), the record is cleared and the exit code and the last 50 console lines stay until the next start
- A launch whose shim is not connected 30 s after it started is checked against its identity on every `status`; a gone process is settled from its `last-exit.json`

### Attach and orphans

`attach_all` checks every record concurrently with `ServerHost::identity`: Linux compares the unit's `ActiveState`, `InvocationID` and `MainPID` (a record without an invocation id adopts the active unit and stores its identity); Windows opens the shim pid and compares its creation time and job membership. Alive servers are adopted (ready at once when last reported running, otherwise readiness is watched again) and get 30 s to dial back. Gone servers are settled from `last-exit.json` of the same launch (read with the untrusted-file rules); without one the end counts as a crash. A different identity is never signalled: the record is cleared and reported as a mismatch.

Step records are checked after the primaries. A running step whose primary was adopted rejoins the launch set; one whose primary is gone is stopped (only when its identity matches; an unknown identity is left alone and logged); a gone step is settled from `.gameweaver/s<n>/last-exit.json` and only logged. Steps never produce an `AttachOutcome`.

`orphans` lists active `gw-game@*.service` units, primary and step instances, without a record (Linux) and, for every managed server, each of its named jobs (`-s1` to `-s3` included) without a record (Windows). A job whose only process ever was the shim (accounting `TotalProcesses` = `ActiveProcesses` = 1) is a launch interrupted between prepare and resume; it is terminated and reported. Anything else is only reported.

### API for other features

| Need | Use |
| --- | --- |
| Start, stop, restart, kill a server | `Runtime::start`, `stop(server, graceful)`, `kill`; or queue the lifecycle commands. `runtime::stop_all(&dyn Runtime, &[ServerRecord], limit)` stops many in parallel |
| Is it running, ready, stalled, degraded | `Runtime::status(server) -> ActualState`, `Runtime::condition(server_id) -> Option<Condition>`, `Runtime::degraded_steps(server_id)`; `Runtime::changes()` for a change signal |
| Placeholder values and ports at start (ports, names, passwords, memory) | set by `runtime/boot.rs` from `StoredLaunchValues`; see [Launch values and ports](#launch-values-and-ports); a custom source implements `launch::LaunchValueSource` |
| Port readiness and checks | `readiness::PortProbe` (`SocketTable` reads the host socket tables) |
| RCON stop | `console::RconClient` implements `native::RconStop`; `runtime/boot.rs` sets it on `NativeParts::rcon` |
| Run an RCON command | `console::RconClient::execute(server_id, command)`; the endpoint comes from `RconTargets` (`LaunchValueTargets` on a real host) |
| Console output and stdin | `Supervisor::console_feed()` (a `broadcast` of `ConsoleFeed::Lines` and `Gap` for every server and step channel; `Observed::step_of(channel)` maps a channel to its server and step key); stdin and replay through `IpcHandle::send_stdin` and `replay_since` with the server id or a step's channel; `Runtime::last_lines` for the last 50 of the primary |
| Short-lived work as another account (SteamCMD, installs) | `IsolationLauncher::run_task(TaskSpec, RunAs)`; stop the server first through the runtime |
| A server directory | `isolation::prepare_server_dir(&config, server_id)` before the first install; the install dir stored in `woven.db` is the launch's working and server directory |

`src/runtime/native/step_tests.rs` covers launch steps: start order and per-step names, readiness from the primary only, reverse stop with the primary first, last or in between, a step dying during the start, `degraded` and the restart of only the missing step, a primary crash stopping the others, a single-step server unchanged, and re-attach (a changed step process left alone, a step without its primary stopped). `src/runtime/native/tests.rs` covers start and ready by console, a failed launch, refused definitions, a stall with a paused clock, graceful, timed-out and service-manager stops, a crash with its tail, a silently dead shim, adoption, a gone server read from `last-exit.json` and a mismatch left alone. `crates/gw-shim/tests/it/lifecycle.rs` runs the native runtime with the real shim and test game: a server surviving a Woven restart and stopped through its stdin, a game that ignores its stop killed with its child, and a crash with its exit code and console lines.

## Launch values and ports

The server pushes the values a launch needs to Woven; Woven keeps them so restarts by the reconciler work while the server is offline.

- `launch_values_set { server_id, values }` carries `LaunchValue { name, value }` pairs (names from `LAUNCH_VALUE_NAMES`: ports, `server_name`, `password`, `admin_password`, `rcon_password`, `max_players`, `memory_min`, `memory_max`, `eula_accepted`; never `install_dir`). Every value is `Sensitive`, so the command is sealed in the server queue and redacted in logs. The server sends it before a start or restart and after a rename, an EULA acceptance, a password change, a port change, a change of a limit or of the override or shared profile The handler replaces the whole set for the server
- Woven stores one JSON blob per server in `local_secrets` under `launch/<server_id>` (`runtime/launch_values.rs`: `LaunchValueStore`, `StoredValues`). It is sealed like the other Woven secrets and removed with `ServerRepo::delete`
- `StoredLaunchValues` implements `LaunchValueSource` and is set on `NativeParts::values` in `runtime/boot.rs`. A value a template needs but the set lacks fails the start naming the value; nothing stored falls back to `LaunchValues::for_install_dir`
- RCON for the console: `LaunchValueStore::get(server_id)` returns `StoredValues`; `StoredValues::rcon()` is `Option<(u16, &str)>` (port, password). The password can be empty when none is set. Values redact in `Debug` and are zeroized on drop
- Sources on the server, one per placeholder: `server_name` is `game_servers.name`; `eula_accepted` is `eula_accepted_at`; the four ports are `game_port`, `peer_port`, `query_port` and `rcon_port`; the three passwords are the sealed secret columns, opened for each push and never cached; `max_players`, `memory_min` and `memory_max` are the nullable columns `max_players`, `memory_min_mb` and `memory_max_mb` (memory is sent as `<n>M`). A value without a source is not sent, so a template that needs it fails the start naming it. Creating a server refuses a definition's missing limits (`servers/limits.rs`, which walks the templates with `install_plan::templates`); ranges are 1 to 100000 players and 64 to 1048576 MB, minimum not above maximum, maximum not above the host's reported memory
- Drift: Woven lists `launch_values_hash` per server in `InstalledServer` of its inventory (reported on every connection and on `inventory_refresh`): SHA-256 of the name-sorted `name=value` lines, lowercase hex (`gw_protocol::launch::launch_values_hash`), absent when it holds no set. `servers/launch_drift.rs` computes the same hash from the server's data and, when the hash is missing or differs (constant-time compare), queues one `launch_values_set` as the system actor, at most once per server per 60 seconds. The hash is derived from passwords: `InstalledServer` hides it in `Debug`, the server strips it before storing the inventory and never logs it. It is not part of `server_state` events (those are only sent on a state change) and is never forwarded to browsers
- A start on a host that never received a set fails a missing value with "push pending, start again once the server is connected"; `LaunchValues::pushed` tells the two cases apart
- `port_status { server_id }` is read-only and returns `ResultData::PortStatus { ports: Vec<PortState> }`: for each port the stored values name, the role, the port, the transport and whether the host holds it (`SocketTable`)
- `runtime/port_check.rs` runs once in the native start path before the launch: the port probe first, then a bind on `0.0.0.0` and `::` (`NativeConfig::bind_check`, on by default). A port in use or one the account may not bind fails the start with `port_in_use: ...` and a failed state; the process id of the holder is not reported

## Manual install

`src/install/` installs and updates manual (non-Steam) games; `src/exec/handlers/install_manual.rs` is the command handler.

| Path | What lives there |
| --- | --- |
| `install/mod.rs` | `ManualPlan` (the wire `ManualInstallPlan` parts from `gw_protocol::install` plus server and game ids), `InstallError` with stable codes, the `ProgressSink` and `InstallEnv` seams |
| `install/download.rs` | `Downloader` (resume with `Range`, 3 attempts, size cap), `ServerSource` (mTLS `GET /woven/v1/files/{id}`), `VendorSource` (SSRF-guarded `gw_common::net` client restricted to the plan's hosts, https only) |
| `install/requirements.rs` | acceptance check, Java major version check against `[runtime.interpreters] java` (`JavaProbe`, `java -version`) |
| `install/manual.rs` | `ManualInstaller::install`, `rollback`, `discard_previous` |
| `install/discovery.rs` | first-run discovery over the `Runtime` |
| `exec/handlers/install_manual.rs` | handler for `server_install` and `server_update` with a `manual` plan and for `server_rollback`; `CommandPlans` is the `PlanSource` that reads the plan and definition from the command; commands without a plan go to the handler registered before it |

Flow: validate plan, acceptance, Java, definition; stop a running server through the runtime (`stop_first`, otherwise `server_running`); prepare the server directory (`isolation::prepare_server_dir`) for a first install; download into `<state_dir>/staging/<command id>/artifact` (Woven-only, the game account cannot change it between hash check and use); verify the hash (`hash_mismatch` deletes the staging copy); place through `Confined`; hand ownership to the game account (`repair_permissions`); optional discovery; the result is `ResultData::ManualInstalled` (`build_version`, `artifact_sha256`, `previous_kept`, `discovered_files`).

Placement: a binary is copied with `AtomicFile::create_verified` (hashed again as it is written); an archive goes through `archive::extract` into `.gameweaver/staging/<command id>` (links rejected, `max_extracted_bytes` of the plan, default ten times the download cap, entry and ratio caps from `gw-common`). Top-level entries then move into place: those that already exist go to `.gameweaver/previous/` first and are listed in `manifest.json` together with the entries the install added, so `rollback` restores exactly that and nothing else. A failed swap rolls itself back. `.gameweaver` is reserved: archives cannot write there.

Discovery (`DiscoverySpec`: `enabled`, `delay_secs` 1 to 600, default 20, `stop_after`): list the files, `Runtime::start`, wait until `status` is running (or the server exits, or the delay passes), `Runtime::stop` when `stop_after`, list again. A launch that fails is reported as progress and does not fail the install; a cancelled command does.

`src/install/tests.rs` covers a tampered file (nothing in the install dir, staging deleted), resume and the three-attempt limit, the size cap, zip-slip, absolute and drive entries, symlink entries, a decompression bomb, the plan's extracted-size cap, the reserved directory, update with `.previous` and rollback, a failed update, `stop_first`, acceptance and Java refusals before any work, the discovery delay with a paused clock, `Range` resume over HTTP, a source that ignores the range, and vendor redirects to a host outside the list or to a private address (nothing written).

Plan: the server sends the plan in the `manual` field of `server_install` and `server_update` ([protocol](protocol.md#manual-install-plan)). `CommandPlans` validates it again, parses its definition and turns it into a `ManualPlan` (`invalid_plan` otherwise); an update takes the game id from the local `servers` row. `ManualInstaller::install` writes that row (game id, build version and definition) before anything is downloaded, which is what the runtime launches from. `install_manual::register_for_host` builds the installer from the enrolment (server URL, client identity loaded per request), the isolation config, `<state_dir>/staging` and the configured Java; without an enrolment it registers nothing.

Rollback: `server_rollback` calls `ManualInstaller::rollback`, which refuses a running server and answers `no_previous` when no previous files are kept. It is not cancellable once started, since a half-restored directory is worse than either version.

`exec/tests.rs` sends real commands through the executor: an invalid plan fails with `invalid_plan` before any file is written, a valid one installs and stores the definition, a command without a plan reaches the handler registered before, and a rollback restores the previous files once.

Open points: the kept previous files are deleted by `discard_previous` or the next update, not yet by the next successful start; the server does not send discovery settings or vendor plans yet.

## SteamCMD install

`src/steamcmd/` installs and updates Steam games; `src/exec/handlers/install_steam.rs` is the command handler, registered by `Woven::connect` over the handler before it, so a command for a game that is not a Steam game passes through. The manual installer is registered after it and takes only commands that carry a `manual` plan, so a manual install never asks the server for a Steam source.

Source: the handler POSTs `{command_id}` to `/woven/v1/steam/source` over mTLS. The server answers only for an active `server_install` or `server_update` of this host, with the app id, the login (anonymous, or a Steam account with username, password and guard mode), the branch, and the resolved definition. It answers 404 `not_steam` for a game that does not install through Steam and 403 `steam_account_forbidden` when the selected account no longer belongs to the server's owner. The password exists only in that response, the runscript and SteamCMD's memory; `SteamLogin` is `Sensitive` and never logged.

`SteamInstaller::install`:

1. Stop the server through the `Runtime` when it is running; the state becomes `installing` or `updating`
2. Disk pre-flight on the install directory's disk: the size estimate plus 10% on a first install when one is known, otherwise `[steamcmd] min_free_gb` (default 20); `disk_full` before anything runs
3. Bootstrap: download the SteamCMD archive from Valve's CDN through the `gw_common::net` client (one host allowed, 64 MiB cap), pin its SHA-256 in `woven.db` on first use (`steamcmd.archive_sha256`) and warn when it changes; on Linux check that the 32-bit loader exists and name the distribution's package when it does not
4. `Confined::remove_planted_links` on the install directory
5. Run: a runscript (`force_install_dir`, `login`, `app_info_update 1`, `app_update <id> [-beta <branch>] [validate]`, `quit`) written 0640 into the runscripts directory and deleted after the run whatever happens; `run_task(RunAs::Steam)` with `HOME` set to the login's home (`anonymous` or the account id, 0700). Output lines are parsed for progress (`Progress{phase, percent}`), failures and the Steam Guard prompt
6. Steam Guard: on a code prompt the runner sends `Progress{phase: "awaiting_steam_guard"}` and waits up to 6 minutes for `ctx.steam_guard_code()`, then writes the code to SteamCMD's stdin; a wrong code prompts again up to 3 times (`steam_guard_invalid`); a mobile confirmation needs no code
7. `steam_update_interrupted` (state `0x602`, timeouts, lost connections) is retried up to twice with a short delay (`retrying` progress); other failures are not
8. `Confined::remove_planted_links` again: any link found then fails with `steam_link_planted` (SteamCMD does not create links, so one appeared while it ran)
9. Read the build id from `steamapps/appmanifest_<id>.acf` (`steam_manifest_missing`), store it and the definition, hand ownership back; the result is `ResultData::SteamInstalled { build_version, app_id, removed_links }`

`validate = true` (the update command's repair) adds `validate` to `app_update`.

| Code | Cause |
| --- | --- |
| `disk_full` | pre-flight, state `0x202`, or SteamCMD's disk messages |
| `steam_update_interrupted` | state `0x602` and similar, timeouts; retried |
| `steam_update_failed` | any other end state |
| `steam_login_failed`, `steam_rate_limited`, `steam_no_subscription` | login refused, too many attempts, the account does not own the app |
| `steam_guard_invalid`, `steam_guard_timeout` | wrong codes, no code relayed in time |
| `steamcmd_missing_libraries` | Linux 32-bit libraries missing |
| `steamcmd_bootstrap_failed`, `steamcmd_unavailable`, `steamcmd_script_failed`, `steamcmd_failed` | download or unpack, no way to run as `gameweaver-steam`, runscript not loaded, other non-zero exit |
| `steam_link_planted`, `steam_manifest_missing`, `steam_source_unavailable`, `steam_account_forbidden` | as above |

Tests: `steamcmd/runner/tests.rs` and `steamcmd/tests.rs` run a fake SteamCMD (the test binary re-run with `GW_FAKE_STEAMCMD`) through the real launcher: progress, failure mapping, the runscript deleted on success and failure, the Steam Guard pause, credentials absent from arguments and environment, `HOME`, retries, the disk pre-flight, links before and after, and the archive pin. `steamcmd/relay/tests.rs` and the `isolation` tests cover the socket protocol, closing the connection and the hand-over on Linux. Real downloads and Steam Guard are owner checks.

## Console and RCON

`Console::start` (from `runtime/boot.rs`) subscribes to `Supervisor::console_feed()` before the runtime endpoint serves, so lines replayed after a re-attach are not missed. `Woven::connect` registers the handlers and attaches the outbox writer; until then events are written to the outbox store directly. The capture task stops after the endpoint and flushes what it holds before the state store closes.

Capture (`console/capture.rs`):

- Each line is cleaned with `gw_protocol::console::clean_line`: C0 and C1 controls (tab kept), DEL, bidirectional overrides and isolates (U+202A-U+202E, U+2066-U+2069) and terminal escapes are removed, except SGR colour sequences (`ESC [ ... m`, at most 32 parameter characters), and the line is cut at 4 KiB on a character boundary
- Per server the task tracks the launch and the last shim sequence number. A new launch, or the first lines after Woven starts, emits `console_mark` with the launch id; lines at or below the last number are dropped (replays); a hole emits `console_mark` with the `lost` range
- Batches go out every 250 ms or at 256 lines or 256 KiB as `console_lines`, outbox class `metric` (dropped first under the outbox cap, never before state events). The queue in front of the outbox holds at most 5,000 lines or 8 MiB; when full the oldest batch is dropped and reported as a lost range
- Capture runs per channel: a launch step other than the primary has its own launch tracking and sequence numbers, and its `console_mark` and `console_lines` carry the server id and `step` (the step key; absent for the primary), so the server keeps one console per step
- When the feed lags (`broadcast` overflow), the task asks every shim to replay from its last forwarded number (`IpcHandle::replay_since`) and drops the out-of-order lines of the window until the replay arrives (5 s at most)

RCON (`console/rcon.rs`): Source RCON over TCP to `127.0.0.1:<rcon port>`; non-loopback addresses are refused. Packets are capped at 16 KiB (both directions), the reply at 64 KiB (`truncated` beyond), the whole exchange at 10 s. Multi-packet replies end at the reply to an empty sentinel packet, or after 500 ms of silence for games that do not answer it (Minecraft). The port and password come from the launch values the server pushed (`rcon_port`, `rcon_password`); the password is held in `Zeroizing`, redacted in `Debug` and never logged or put in an error. Failure codes: `rcon_not_configured`, `rcon_unreachable`, `rcon_auth_failed`, `rcon_timeout`, `rcon_protocol`, `unknown_server`.

Handlers (`exec/handlers/console.rs`): `console_input` sends one line to the shim's stdin (`server_not_running` when no shim is attached, `console_busy` when its queue is full, `invalid_input` for control or bidi characters); the line is never echoed into logs or errors. `rcon_command` answers with `ResultData::RconReply`. Both are bypass commands (no slot, no journal retry) and stop on cancel. `console_input` with `step` goes to that launch step's shim: `step_target` derives the step's channel and requires a `server_step_runtime` record for that server and key (`step_not_running` otherwise, the primary's key included). The executor accepts only server ids, so a channel id sent as `server_id` fails `unknown_server`. RCON has no `step`: it belongs to the primary. Woven announces `console_steps` in `hello` (`gw_protocol::envelope::capability`); the server sends `step` only to a Woven that does, because an older one would ignore the field and write the line to the primary.

Tests: `console/capture/tests.rs` (cleaning, dedupe and launch marks, shim gaps, a 10,000-line burst against a blocked outbox staying bounded with complete lost ranges, lag and replay, flush on stop), `console/rcon/tests.rs` (an in-process RCON fixture: login and command, wrong password, multi-packet replies with and without the sentinel, truncation and cleaning, a mute server, oversized packets, closed port, refused remote addresses, launch-value targets), `exec/handlers/console.rs` unit tests.

## Per-server metrics and logs

Metrics (`src/metrics_server.rs`): `run` queues one `server_metrics` event per running server every 15 s while a session is up (outbox class `metric`), started next to the host reporter in `Woven::connect` when the native runtime runs.

- Tree: the root is the runtime record's `main_pid` (the Linux unit's main process, the shim) or `shim_pid` (Windows); `ProcessTable` reads every process with sysinfo (CPU needs two refreshes, so the table primes itself on creation) and `sum_tree` adds CPU and resident memory of the root and every descendant, once each. A server with several launch steps also adds the trees of its step records in `server_step_runtime` (`sum_trees`; a process counts once, a server without its primary reports nothing). Servers re-attached after a Woven restart are covered because the roots come from `runtime.db`
- Players come from `Observed::players`, which the readiness monitor sets from every query probe (`ProbeOutcome::player_counts`); a silent probe clears it. Uptime is the time since the record's `launched_at`
- Network: the `NetCounters` seam. `UnitIpCounters` (Unix) runs `systemctl show --property=IPIngressBytes --property=IPEgressBytes gw-game@<id>.service`; the game unit sets `IPAddressDeny=`, which makes systemd account IP traffic. The primary unit and the unit of every launch step record (`unit_name`) are read and their rates add up (`RateTracker` keeps one baseline per unit); only `gw-game@<instance>.service` names reach `systemctl` (`is_game_unit`). `parse_ip_counters` treats `[not set]` and the unset value as unavailable. Counters become rates through `metrics::RateTracker`. Other hosts use `NoNetCounters` and send no rates, so the server reports the network as unavailable

Logs (`src/exec/handlers/logs.rs`): `log_fetch` sources `file { path }` (tail as `Logs`), `directory { path }` (`FileList`) and `chunk { path, offset, max_bytes }` (`FileContent`, base64 through `gw_protocol::b64`, at most 256 KiB). A path is served only when the stored definition names it for this OS (a `LogFile`, a file directly in a `LogPathRoot`) or it is a shim console log file (`.gameweaver/console.log[.N]`, or `.gameweaver/s<n>/console.log[.N]` with n = 1 to 3 for another launch step; `directory` accepts `.gameweaver` and `.gameweaver/s<n>` and lists only console log files there); anything else fails `log_not_allowed`. Files open through `Confined::open_read_untrusted` with the game account as owner (`log_untrusted`); with isolation `none` they open as Woven's own files. The handler is not registered when the game account cannot be found on an isolating host. Console log lines are parsed from the shim format, other text is cleaned with `clean_line`.

The server (`servers/logs.rs`) resolves a key to a path from the effective definition (`LogCatalog`), never from the request: `console[.N]` in `.gameweaver/`, `<step key>:console[.N]` in `.gameweaver/s<n>/` where n comes from the step's place in start order (`gw_gamedef::secondary_steps`), so a step key is never joined into a path. The list labels a launch step's console files with `step`. Reads go through `log_fetch` commands (30 s lifetime) whose results arrive on `CommandService::subscribe_finished`.

## Backups

Woven side (`src/backup/`, `src/exec/handlers/backup.rs`): `backup_create`, `backup_restore`, `backup_delete` and `backup_read`, registered in `Woven::connect` when the native runtime runs. The server resolves the plan (`BackupPlan`: relative include paths, exclude globs, quiesce commands) from the effective definition's `BackupSpec` for the host OS and sends it; Woven checks every path again (`plan_path`) and never reads its stored definition for backups.

- Archives are `backups_root/<source server id>/<backup id>.tar.zst` (tar, GNU headers, zstd level 3), written as `.tar.zst.partial` and renamed when complete; the partial is removed on failure or cancel. SHA-256 and size are computed while writing
- Reads go through `Confined::walk_untrusted` / `open_read_untrusted` with the accepted owners (`OwnerId::for_host`: the game account, Woven's account and, on Windows, Administrators). Links, hard links, foreign owners, special files, invalid names and too-deep paths are skipped and reported (`ResultData::Backup.skipped`, at most `MAX_BACKUP_SKIPPED`, plus `skipped_total`); a file that shrinks while read is padded and reported `changed_while_read`
- Archive work runs in a child process (`gw-woven backup-task`, hidden subcommand: one JSON `TaskRequest` line on stdin, one `TaskAnswer` on stdout) started with `IsolationLauncher::run_task(.., RunAs::Woven)`; the child lowers its own priority (`nice(10)` on Unix, `PROCESS_MODE_BACKGROUND_BEGIN` on Windows). `InProcess` is the same work in-process, for tests. The handler `touch`es the command every 5 s while the worker runs
- Quiesce: `run_quiesced` sends `before` to the console in order (only when the server runs and the console is attached), waits `wait_secs` (cancellable), runs the archive, then always sends `after` once a `before` line went out. `Quiesce.via` picks the channel: `console` (default, the shim's stdin) or `rcon` (`RconStop::send` with the server's RCON launch value); a channel the host lacks sends nothing, so the saves are never paused and nothing is resumed. A Woven older than `via` ignores it and uses the console
- Restore: `restore::extract` verifies the SHA-256 against the server-supplied digest first (`backup_corrupt` before any file changes), unpacks through `gw_common::archive::extract` (`LinkPolicy::Reject`, limits in `restore::LIMITS`) into `<server>/.gameweaver/restore-<id>`; only then the server is stopped through the runtime, `restore::swap` replaces every included path (moving the current one to `restore-previous-<id>` and rolling every path back on error), and `repair_permissions` hands the files back to the game account. The reconciler starts the server again when its desired state is running
- `backup_read` returns `FileContent` (base64, at most `MAX_BACKUP_CHUNK_BYTES`) from an offset; `backup_delete` is idempotent

Server side (`gw-server/src/servers/backups.rs`, `api/backups.rs`): rows in `backups` (survive server deletion with `server_id` NULL; `source_server_id` names the archive directory), settings in `backup_schedules`. The listener on `CommandService::subscribe_finished` (plus a sweep at start and on lag) settles pending and deleting rows. One access rule (`BackupService::may_access`) serves list, read, download, restore and delete. The `backups.schedule` job runs due schedules every minute and retention deletes scheduled backups beyond `keep_last`. With `pre_update` on, `ServerService::act` queues the backup before the update command. Downloads pull `backup_read` chunks one at a time (`Pull`), each a command row.

## Scheduled tasks

Server side only (`gw-server/src/servers/schedules.rs` with `schedules/task.rs` and `schedules/cleanup.rs`, `api/schedules.rs`, `gw-db` `server_schedules` and `server_schedule_runs`). No Woven command was added: every action is a command that exists already.

- `ScheduleService::tick(servers, at)` is the whole dispatcher and takes its instant, so tests drive it with explicit timestamps; the `server_schedules.dispatch` job (`ScheduleDispatch`, every minute, built from `JobDeps::servers`) passes the scheduler clock. `use_clock` only changes the time used when a schedule is saved
- A tick settles runs whose command finished, then for each enabled schedule: rebuilds the `Authz` of `run_as` from the database (never the grant cache) and disables the schedule when a verb of the action is gone, sends a due warning, and starts a due run. Cadences reuse `jobs::Schedule` (`cron` and `daily` with the zone), so DST behaviour is the one tested in `jobs/schedule.rs`
- A run row is stored as `running` before the action is queued and gets its command id afterwards; any `running` run of the server makes the next run `skipped`. A run ends when its command reaches a final state (checked at the start of the next tick) or after six hours without one
- `restart` and `update` go through `ServerService::run_action(None, ..)` (the body of `act` without verb checks and with the system actor); console, RCON and warning lines are enqueued directly with `CommandActor::System("schedule")`; `backup` uses `BackupService::create` with `BackupKind::Scheduled`; `cleanup` lists the directory with `file_list`, plans with `CleanupPlan::doomed` (regular files, plain names, glob, age, at most 500) and queues one `file_delete` per file, so Woven's `Confined` handlers do the deletion
- Run audit entries use the system actor `schedule`; the account is in `changes` (`created_by`, `run_as`)

## Mods

Woven side (`src/mods.rs`, `src/exec/handlers/mods.rs`): `mod_install` and `mod_uninstall`, registered in `Woven::connect` when the native runtime runs and the host is enrolled. The server sends a `ModInstallPlan` (`gw-protocol/src/mods.rs`): the mod id, a source (`workshop` app and item, or `file` with an `Artifact`, file name and optional `ModArchive`), the relative `target_dir` and `stop_first`. Both kinds are mutating and take the per-server gate.

- Staging: a workshop item is downloaded with `SteamCMD` (anonymous login only; runscript `force_install_dir <server dir>`, `workshop_download_item <app> <item> validate`) through the same `Runner`/`Bootstrap` as installs, as the Steam account, with `remove_links` before and after (a link found after the run fails with `steam_link_planted`). The version is `timeupdated` of the item in `steamapps/workshop/appworkshop_<app>.acf`, and `steamapps/workshop/content/<app>/<item>` is renamed to `.gameweaver/mods/<command>/payload` without reading it. A file is downloaded into `state_dir/staging-mods/<command>/artifact` (Woven-only), verified with `hash::verify`, then extracted with `archive::extract` (`LinkPolicy::Reject`, `MAX_MOD_FILES` entries, `max_extracted_bytes` or 10x the download) or copied through `AtomicFile::create_verified` into the payload
- Placement: the payload is walked without following links; a link or special file fails with `mod_unsafe_entry`. Every target is `<target_dir>/<relative path>` (or `<target_dir>/<file name>` for a plain file), passes `validate_relative` and stays out of `.gameweaver`. A target that exists and is not in the mod's previous record fails with `mod_path_conflict`, so Woven never overwrites a file it did not place. The record (`server_mods` in `woven.db`: version, files, created directories) is written as the union of old and new before anything moves, files of the old version that the new one lacks are removed, then the new files are renamed in and the final record is written. `hand_back` gives the files to the game account; the stage and staging directories are removed on success and failure
- Uninstall: removes each recorded path only when it is a file or a link (never a directory in its place), then the recorded directories deepest first when empty; anything else is counted as `kept`. A record is re-validated on read (a path outside the server directory makes it `state_error`). No record means nothing to do
- `stop_first` stops a running server through the runtime; the reconciler starts it again when its desired state is running. Without `stop_first` a running server fails with `server_running`

Server side (`gw-server/src/mods/`, `api/mods.rs`, `gw-db/src/repo/mods.rs`): `mods` (one row per game, source and external id; `latest_version`, `file_id` of the newest file of a manual mod) and `server_mods` (state `installing`, `installed`, `failed`, `uninstalling`, `installed_version`, `enabled`, `load_order`, `command_id`, `last_error`). A game supports mods through the `mods` section of its default definition (`ModSpec`: `mod_dir` names a `mod_path_root` resource, optional `workshop_app_id`, `file_layout` `folder` or `flat`). The target is the resource's path for the host OS plus, for `folder`, the workshop item id or the file name without its archive suffix. Manual mods are files of the game's file store, named by file name; the newest file of that name is installed. `mods::start` registers a `DownloadGate` (a host may fetch a game file while it runs a `mod_install` of that file) and settles rows from `CommandService::subscribe_finished` (plus a sweep at start, on lag and on list). `mods.update_check` (hourly) reads workshop `time_updated` in batches of 100 through `ISteamRemoteStorage/GetPublishedFileDetails/v1/` with the SSRF-guarded client (`WorkshopClient`; links pasted by users are parsed, never fetched) and compares manual mods with the newest file of their name, records newer versions once and notifies server owners; updates install only through `POST /api/v1/servers/{id}/mods/update`. `enabled` and `load_order` are stored for the launch and UI work that reads them.

## Uninstall

`server_uninstall` (`src/exec/handlers/uninstall.rs`, `Uninstaller`) removes a server from the host. The server sends it after a `server_stop` when a user deletes the server, always with `delete_data: true`, and removes the server's row (running the removal hooks: currency refund, transfer token revocation, backup deletion when asked) only once it succeeds. Each step can be repeated, so a command that failed part-way completes on the next delete, and a server this host does not know succeeds once its leftovers are gone:

1. The desired state becomes `stopped` and `Runtime::stop` stops every launch step with the definition's graceful timeout. A server that still runs afterwards fails with `server_running` and nothing is removed. A failed stop is `runtime_failed`. Without a server row nothing can stop a launch, so a runtime row left for an unknown server also fails with `server_running`
2. Launch files named after the server's launch instances (`<id>` and `<id>-s<n>`, matched with `gw_shim::spec::parse_instance`) are removed: on Linux the spec directories in the runtime directory and leftover `.secret` files in the launch secret directory; on Windows the spec files in `runtime\launch` and the shim logs in `logs\shim`. Failures are only logged. Game units are template instances: nothing per server is left in systemd, and admin drop-ins under `/etc/systemd/system/gw-game@<id>.service.d` stay (Woven cannot write there). Windows jobs end with their processes
3. With `delete_data`, `<servers_root>/<id>` is removed through a `Confined` handle of `servers_root`: links and junctions are removed as links and never followed, and a directory replaced by a link loses only the link. A stored install directory that is not `<servers_root>/<id>` (for example after `servers_root` moved) is left alone with a warning. A removal error is `uninstall_failed`; what is left stays for the next attempt. `delete_data: false` keeps the files and only forgets the server
4. The runtime rows (primary and steps with their IPC secrets), the reconciler row and last the server row are removed; the server row takes the sealed launch values and, through a trigger, the mod records with it

Backups live under `backups_root` and are never touched by the uninstall. The executor runs `backup_delete` and `backup_read` for servers it no longer knows, so the server can delete or read the archives of a deleted server. The handler runs to the end once begun (a cancel only stops it before the first step) and touches the watchdog every 5 s.

`src/exec/handlers/uninstall/tests.rs` covers a running server stopped, removed and forgotten while another server and its launch files stay, links out of the server directory (a symlink on Linux, a junction on Windows) removed and never followed, a server directory replaced by a link, an install directory outside `servers_root` left alone, `delete_data: false`, a failed stop that removes nothing followed by a repeat that completes, unknown servers (nothing, a leftover directory, a repeat), a recorded launch of an unknown server refused, a missing `servers_root`, and the host layout. Real systemd and Windows hosts are owner checks.

## Lifecycle follow-ups

Decisions and behaviour added after the first lifecycle pass:

- Launch values: `servers_launch_values_capture.rs` sets a global tracing subscriber and checks that join, admin and RCON password values reach the host in `launch_values_set` and appear in no log line, audit entry, event on `server:{id}` or `host:{id}` and API answer.
- Transfer tokens: `Invalidation::Server(id)` is what a server removal announces; the grant cache drops everything, browser sessions re-check, and `FileTransfers` revokes only the tokens of that server. `All` (a role or grant of a role changed) still revokes every token.
- Mods: `enabled = false` keeps a mod installed but leaves it out of `POST .../mods/update`; `load_order` orders the list (lowest first). Using either at launch (for games that take a mod list as an argument) needs a launch placeholder and is not done. A `SteamCMD` workshop failure line (`ERROR! Download item ... failed`) is `workshop_download_failed`, one for an item only an owning account can fetch is `workshop_needs_account`, and `workshop_item_missing` is left for a run that ended without the item's files. Downloads stay anonymous: an owned-account download needs the server to pick a Steam account per mod and Woven to fetch its login as installs do, and is not done. Vendor URL and Modrinth sources need an allowlisted fetch with pinned hashes on the server (a new outbound service) and are not done; manual mods cover them by upload.
- Step input: the server re-checks `CONSOLE_STEPS` in the live session of the host when a `console_input` with a `step` is dispatched (`StepInputGate`, a pre-dispatch hook), so a Woven that rolled back to a build without step input fails the command with `unsupported_on_host` instead of writing to the primary. A Woven cannot check this itself: the build that lacks the feature cannot be changed.
- Schedule actor: commands a schedule queues use `CommandActor::Schedule { id, owner }`; the command row's `actor_id` is the schedule's creator (NULL once that account is deleted), the audit actor is the system actor `schedule` and the `command.enqueue` summary ends with `(schedule <id>)`.
- Metrics: figures stay process-tree sums from the runtime record's root pid (sysinfo), not cgroup or job accounting. A cgroup read would count processes that detach from the tree and give exact CPU time, but it needs a unit per server on every platform and a Windows job object reader; the tree sum is kept because the host owner trusts every server on the host and a detached process is rare.
- Deleted servers: with `delete_backups`, a backup still being written is cancelled (`CommandService::cancel_unneeded`) and its row removed; without it the backup finishes and stays.
- Downloads: log and backup downloads read one chunk per `backup_read` or `log_fetch` command. Chunk data is not stored in the command row (only file lists, backup and mod results are), so a row is a few hundred bytes and `commands.retention_days` removes it. Moving large downloads to the transfer channel is not done.
- Tests: `src/exec/tests.rs` holds each command until the test releases it instead of sleeping, so the serial and parallel checks do not depend on timing.

## File manager

Woven side (`src/files/`, `src/exec/handlers/files.rs`): `file_list`, `file_read`, `file_write`, `file_delete`, `file_rename`, `file_mkdir` and `repair_permissions`, registered in `Woven::connect` by `files::register_for_host`. Every path passes `validate_relative` again and every operation runs on a `Confined` handle of the server directory; Woven never trusts the server's checks.

- Listing uses `Confined::read_dir` and `Confined::metadata` without following links: symlinks and junctions are listed as `link` and never entered. Names that fail `validate_relative` are skipped and counted (`skipped`); at most `MAX_LIST_ITEMS` entries and 512 KiB of names (`truncated`)
- Reads use `open_read_untrusted` with `TrustedOwners`: the game account, the SteamCMD account (files SteamCMD placed) and Woven's own account (files Woven placed before the hand-back). A link, a file with more than one hard link or another owner fails with `untrusted_file`. `max_bytes` is checked against the opened handle (`file_too_large`)
- Writes check the target first (`WriteRule`): with `expected_modified_at` the file must still have that time (`stale_file`), otherwise it must not exist unless `overwrite` (`exists`); a link as the target is refused (`link_refused`). The content goes through `AtomicFile::create_verified` (SHA-256 checked at commit), exec bits are cleared (`clear_exec_bits`), the target is checked again right before the rename, and the file is handed to the game account (`GameOwnerHandBack`). New directories are handed back too
- Delete removes links as links; a non-empty directory needs `recursive` (`directory_not_empty`). Rename refuses an existing target (`exists`) and a directory into itself (`invalid_move`)
- Content never travels in commands, results or the journal. The transfer channel is `/woven/v1/transfers/{transfer_id}` on the Woven listener (`gw_protocol::files`): for `file_read` Woven `PUT`s chunks of at most 1 MiB in order (`offset`, `size`, `modified_at`, `eof` in the query); for `file_write` Woven `GET`s the staged content once and checks its length and digest. The client (`files::transfer::HttpTransfers`) uses Woven's client certificate, no proxy and no redirects; without an enrolled identity transfers fail with `transfer_unavailable`
- All file kinds are `Mutating` except `file_list` and `file_read`, and every kind is in the reconciler's exclusive set, so they never overlap an install, update or restore of the same server

Server side (`gw-server/src/servers/files.rs`, `api/files.rs`): `FileTransfers` holds transfer slots (an outbound slot feeds the browser response through a bounded channel; an inbound slot holds editor content in memory or an upload under `<data_dir>/transfers`, removed when dropped) and the transfer tokens. A slot answers only the host its command went to; chunks out of order, past the announced size or past `max_bytes` abort the transfer. Tokens are 256 random bits stored as their SHA-256, bound to account, server, path and direction, valid 60 s, removed on first use whatever the outcome, capped per account, and revoked on `Invalidation::User`/`All` and by a `ServerRemoval` hook. Writes are refused with `server_busy` while `server_install`, `server_update`, `server_rollback`, `server_uninstall` or `backup_restore` is open for the server. Woven failure codes map to HTTP in `files::failure`. The content routes (`GET`/`PUT .../files/content`, `download`, `upload`) skip the global request limits (`app::is_file_upload`) and apply their own size limits and timeouts; the Woven listener gives only the transfer routes a 1 MiB body limit.

### Install discovery scan

`files::scan::scan` (command `discovery_scan`, read-only, registered with the file handlers) walks the server directory breadth first on a blocking thread: depth at most 8, at most 50,000 entries, links and special files never entered or listed, the reserved `.gameweaver` directory skipped, names that are not valid relative paths counted in `skipped`. Candidates are top-level `.exe` files, top-level `.sh` files and extensionless top-level executables (Unix execute bit read from the opened handle), and configuration files by `gw_protocol::discovery::is_config_candidate`. A file is opened only through `TrustedOwners::open` (game account, SteamCMD account or Woven's own; others are counted as skipped), configuration files over 1 MiB are not candidates, and at most 4,096 bytes are read to sniff the format (`sniff`: NUL means binary, then XML, JSON, INI sections, `key=value` lines). At most 1,024 candidates are reported, shallowest first; the rest set `truncated`. The server ranks the report: [architecture](architecture.md#flows). Tests: `src/files/tests.rs` (`scan_tests`) and `files::scan::tests`.

Tests: `src/files/tests.rs` (traversal and absolute paths, symlink and junction escapes listed but not read, hard links, owners, stale times, verified atomic writes without exec bits, delete, rename and mkdir rules, listing caps), `src/exec/handlers/files/tests.rs` (chunking, empty files, refusals, size and digest mismatches, missing link, cancel), `gw-server/src/servers/files/tests.rs` (token use, binding, expiry, revocation, chunk ordering, host binding, staging) and `gw-server/tests/it/servers_files.rs` (routes end to end over a fake Woven, path refusals, token use, download headers, the allow and deny table).

## File safety

Woven file operations on server, backup and download paths go through the `gw-common` primitives (feature `fs`) rather than `std::fs`. The rules:

| Rule | Where |
| --- | --- |
| Every relative path from a definition, a request or an archive passes `paths::validate_relative`: no empty, absolute, drive, UNC or `\\?\` paths, no `..` or `.` components, no `:` (alternate data streams), control or Windows-forbidden characters, no reserved device names (`CON`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, superscript digits, any extension), no trailing dot or space, at most 1024 bytes and 64 components. The same rules apply on every OS; `gw-gamedef` uses the same function | `paths.rs` |
| File access goes through `paths::Confined`, a `cap-std` directory handle. Links inside the root are followed, a symlink or junction resolving outside fails. Creates, removes, renames and untrusted reads never follow a link in the final component; `remove` deletes links as links and never removes the root | `paths.rs` |
| Woven-side reads of game-writable trees (file manager, log downloads, backups) use `open_read_untrusted` or `walk_untrusted`: the handle is opened without following links (non-blocking on Unix, so a planted FIFO cannot stall Woven), and must be a regular file with exactly one hard link, owned by the game user. Anything else fails with `untrusted_file` or is listed as skipped | `paths.rs`, `fs_meta.rs` |
| Before and after every SteamCMD run, `remove_planted_links` walks `force_install_dir` without following links and removes every symlink and (Windows) every reparse point as a link, and the directory entry of every file with more than one hard link. It returns each removal for logging and audit. A link planted while SteamCMD runs is an owner-accepted residual risk ([ADR 0003](adr/0003-persistent-game-processes.md)) | `paths.rs` |
| Config and state writes use `atomic::write` or `AtomicFile`: temporary file in the same directory, `fsync`, rename, then `fsync` of the directory on Unix. Existing permissions are kept (set-id and sticky bits dropped); new files are 0640 on Unix | `atomic.rs` |
| Downloads are verified before they are moved into place: `AtomicFile::create_verified` refuses to commit content that does not match the SHA-256 or SHA-1 digest, or `hash::verify` checks a staged copy | `hash.rs`, `atomic.rs` |
| Archives (zip, tar, tar.gz) are extracted by `archive::extract` into a staging directory beside the target, renamed into place only when every entry succeeded. Entry paths pass `validate_relative`, and a tar header whose name or prefix field has bytes after its terminating NUL is refused, so a name cannot hide a different one behind the NUL; symlink, hard-link, device and FIFO entries are rejected by default (or skipped and reported); set-id and sticky bits are dropped; caps of 100 000 entries, 20 GiB in total and per file, and a 200:1 ratio (beyond the first MiB) apply to the bytes actually written | `archive.rs` |

On Windows, deletes and renames act on an open handle (`fs_meta_windows.rs`, the only `unsafe` code here): the entry is opened without following reparse points, checked, and then deleted or renamed through that same handle, with the destination given as a directory handle plus a name. Opens go through `cap-std`, which resolves each component relative to a directory handle. `create_dir_all` and directory listing in `cap-std` still build a path from the directory handle on Windows; a race there cannot redirect file content, which is always written through handles.

`crates/gw-common/tests/it/paths.rs` and `tests/it/archive.rs` cover zip-slip, absolute, reserved and stream entry names, symlinks to `/etc`, a zip bomb and a tar.gz bomb, link and junction escapes, hard-link and foreign-owner refusal, planted-link removal, and atomic writes that survive a crash before the rename. Junction tests run on every Windows host; symlink tests on Windows need the create-symlink privilege or Developer Mode and print `SKIPPED` without it. The foreign-owner test uses a real file owned by `nobody` only when it runs as root on Linux. To check a file truly owned by another account on Windows, run as an Administrator: create a file in a temp dir, `icacls <file> /setowner <other user>`, then confirm that `open_read_untrusted` with the current user's SID fails with `untrusted_file`.

## Self-update

Woven updates itself only through the privileged update helper ([ADR 0004](adr/0004-privileged-update-helper.md)): its account cannot write its own binaries. The helper's published status (`<state>/status/woven.json`) is the source of truth for the attempt and the anti-rollback state; Woven only reads and mirrors it.

`woven_update` (`Updater::run` in `src/update.rs`):

1. `verifying`: refuse while the helper shows an open attempt (`update_in_progress`); require an install kind from the root-owned `install-kind` file (`unmanaged_install` otherwise) and `artifact_key` equal to `woven-<kind>-<compiled target>` (`artifact_key_mismatch`); verify the manifest and signature with the embedded keys against the helper's trust state (highest seen, floor, revoked keys), the running version and the major-jump limit, scope `release` or `woven-bundle` (`update_refused`). On deb and rpm the `update-helper-<kind>-<target>` package from the same manifest is added; its key is derived, never taken from the command.
2. `downloading`: each file comes from the server's `/woven/v1/updates/{version}/{key}` over the host's client certificate and is staged in the spool through `gw_update::download::Stager`, which checks the manifest size and SHA-256 (`download_failed`). 503 and other transient answers are retried every 5 s for up to 10 minutes.
3. `staging`: the drain. `CommandContext::drain` holds every command that has not started yet (bypass kinds such as `cancel` and `server_kill` still run) and waits up to 15 minutes for running ones; a timeout fails the update with `busy` and lifts the hold, so nothing is interrupted. Running game servers are not commands and never wait or stop. Then `StateStore::snapshot_woven` writes `woven.db` with `VACUUM INTO` to the spool; `runtime.db` is never snapshotted.
4. `restarting`: the manifest, signature and `update-request.json` (component `woven`, `health_timeout_secs` 360) are written and the helper is started (`gameweaver-update@woven.service` through polkit, or `GameweaverUpdateWoven`). The helper re-verifies everything against its own state, stops only the Woven service, swaps per install kind and starts the new Woven. If Woven is still running when the helper ends the attempt as failed, the command fails with `update_failed`; normally the server settles it from the next `hello`.

At boot, before `woven.db` opens (`update::boot`):

- an attempt left open while the helper is not running starts the helper again (recover mode)
- a rollback that waits for the database (`Duty::RestoreDatabase`) restores `woven.db` from the spool snapshot once its SHA-256 matches, removes the WAL files, writes `restore.json` for the helper and records the hash in `update-restores.json`, so a second boot of the same rollback does not restore again
- `hello` mirrors the ended attempt (`update_outcome`) and the helper's failed versions (`failed_versions`, newest first, at most 64)
- after a confirmed restore or when this binary is the attempt's target, `confirm_when_stable` writes `health.json` once the same session has stayed up for 60 s; the helper rolls back an attempt that is not confirmed within 6 minutes

Game servers are re-attached from `runtime.db` in every case (see [Reconciliation](#reconciliation)). For deb, rpm and Windows installer kinds the helper also needs the installed package in its cache to roll back, because Woven never stages a `previous-package` (a push from the bundle must not reach the internet). `install.sh --kind deb|rpm` seeds it at install time and every confirmed update refreshes it; hand installs run `gw-update-helper seed-package` ([ADR 0004](adr/0004-privileged-update-helper.md#seeding-the-installed-package)). Without it the helper refuses before anything is stopped (`update_failed`, with a reason naming that command).

Tests: `src/update/tests.rs` verifies the signed manifest fixtures of `gw-update` with the test keys (own key, other kinds and targets, downgrade, same version, a replayed older manifest, the major jump, a foreign key, a changed manifest, a swapped signature) and runs everything after verification with plans built in the test, since the fixtures' artifacts cannot be reproduced: staging and hand-over, a tampered artifact, the drain timeout, a helper refusal, an open attempt, the recover start, the restore (once, never `runtime.db`) and the `hello` mirror. `src/exec/tests.rs` checks that the drain waits for a running install, holds new commands and lifts the hold on timeout. Real systemd, polkit and Windows SCM runs are owner checks.

## Tests

`cargo test -p gw-woven` covers config validation, the state stores (a real process abort mid-transaction and after commit, outbox order and cap, sealed secrets absent from the files, replacing `woven.db` with an older copy, the runtime schema lint and N-1 reader, file protection on both OSes), config validation, both path layouts, redaction, the keystore on each OS (Unix modes and symlinks, Windows DACLs for the current user and the service SID, refusal of a widened or inherited DACL) and the service host (start and stop without a service manager, a stop deadline, a failed start, and refusal of a world-readable key on Unix). `tests/it/server_trust.rs` checks that Woven refuses a rogue TLS server whose certificates do not chain to the pinned CA, at enrollment and on later sessions, and sends it nothing. Registering the real Windows service needs elevation and is checked by hand with `gw-woven service install`, `start`, `stop` and `uninstall`.

`tests/it/conn.rs` runs Woven against a real in-process server listener on each database backend the harness provides, reusing the server test support (`gw-server/tests/support`, `gw-db/tests/support/harness.rs`): enrollment with the right pin, a wrong pin that fails before any request reaches the server, the used-token and `--force` paths, `welcome` and heartbeats, a command in and a result out, growing backoff ceilings while the server is down and the reconnect when it returns, renewal with a new key followed by a reconnect, `update_required` and a mid-session revocation that stops the task. The Linux ownership hand-over under root is not covered by automated tests.

`src/exec/tests.rs` drives the executor and pump through a recording `Link`: a panicking handler, per-server order with parallel servers, duplicate ids, results queued offline and delivered in order, the `busy` hold and backoff, replay after a server restore, restart recovery (never for `woven_update`) and the retry that runs again, a stale restart result that is not sent, unknown servers and unsupported kinds, `cancel` (cooperative and aborted), the watchdog, Steam Guard relay and oversized results. `tests/it/exec.rs` runs the executor against the real server and its `CommandService`, sharing the listener helpers in `tests/support/`: a queued command succeeds through the registry, a result produced while Woven is disconnected arrives exactly once after the reconnect, and a command interrupted by a Woven restart is retried by the server and runs.

Back to the [developer guide](README.md).
