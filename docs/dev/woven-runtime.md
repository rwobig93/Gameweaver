# Woven game runtime

Audience: contributors and maintainers. How Woven launches, isolates, watches and reports game servers. Module map: [woven.md](woven.md).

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
| `src/ipc_client.rs` | dialing Woven with backoff, the handshake, replay and exit reporting |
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

A graceful stop runs the stop spec once: the stdin command (after the lines of `before` and `wait_secs`, which count toward the graceful timeout), or the signal of the spec (`SIGTERM` or `SIGINT`) to the game's process group (Linux) or `CTRL_BREAK_EVENT` to it (Windows). After `graceful_timeout_secs` the shim kills the group. An OS stop request (`SIGTERM` from the unit, a console shutdown event on Windows) does the same and records reason `shutdown`; see [ADR 0003](adr/0003-persistent-game-processes.md#shim-shutdown-and-host-reboot) for host reboots.

## Game process isolation

`src/runtime/isolation.rs` runs game servers as `gameweaver-game`, detached from Woven, per [ADR 0002](adr/0002-game-process-isolation.md) (properties and trade-offs) and [ADR 0003](adr/0003-persistent-game-processes.md) (mechanism). The native runtime (`runtime/boot.rs`, `runtime/host.rs`) uses it like this:

1. At start (`boot::start`): `IsolationLauncher::new(IsolationConfig::from_woven(&paths, &config))` (fails when the game account is missing), `check_drift` findings and `IsolationMode::host_warning()` (for `isolation = "none"`) as host warnings, and on Linux `prepare_runtime_dir(LINUX_RUNTIME_DIR, game_gid)` before the IPC socket is bound
2. Before the first install: `prepare_server_dir(&config, server_id)` creates the server directory with the ownership policy
3. Launch: `launch_server(ServerLaunch { spec, secret, limits }, &runtime_repo)` writes the spec and secret, stores the record with `register_launch`, starts the shim and stores the Linux unit identity. Callers that need the steps apart use `prepare_server` and `PendingLaunch::start`; dropping a `PendingLaunch` undoes it (Linux removes the files, Windows kills the suspended shim)
4. Stop and kill: Linux `SystemdUnits::stop` and `kill` (`systemctl stop` blocks until the unit stops); Windows `ServerJob::open(server_id)` then `terminate`, after the shim's graceful stop over IPC
5. Tasks: `run_task(TaskSpec, RunAs::Woven)` for backups and restores; `RunAs::Steam` for SteamCMD (Windows: a `gameweaver-steam` token; Linux: a connection to `gw-steam.socket`, which accepts only the `SteamTaskRequest` a SteamCMD `TaskSpec` maps to); `RunAs::GameUser` is supported on Windows and, with isolation off, on Linux
6. Permissions: `repair_permissions` (a server directory below `servers_root`) runs after installs and restores, and on request through the `repair_permissions` command (`POST /api/v1/servers/{id}/files/repair-permissions`); see [File manager](woven-content.md#file-manager)

The pre-start check on Linux reads `LoadState`, `User`, `TimeoutStopUSec` and `ReadWritePaths` from `systemctl show` and refuses a unit that is missing, runs as the wrong account, stops too early for the server's graceful timeout or cannot write the server directory. Each refusal names the drop-in that fixes it.

Tests in the four modules cover the template and polkit rule text (the rule is also evaluated under Node when it is installed), timespans, `systemctl` arguments, ACL encoding, Windows quoting and environment blocks, Job Object limits read back, a server job that outlives its handle and a task job that does not, a memory hog stopped by a job limit, DPAPI, stored passwords, DACL layout and drift, hand-back and repair on both OSes, link refusal and Woven tasks. Launching as the real game account needs root or Administrator rights and is checked by the owner scripts.

### Accounts for game servers

Game servers never run as Woven's account. The installer and packages set this up; on a development host do it by hand. What a game can and cannot reach: [game isolation](../user/game-isolation.md).

| Created | Linux | Windows |
| --- | --- | --- |
| Game account | system user and group `gameweaver-game`, no login | local user `gameweaver-game` with a generated password and the "Log on as a batch job" right |
| Woven's grants | member of `gameweaver-game`; a polkit rule allowing start, stop and kill of game units only | "Replace a process level token" and "Adjust memory quotas for a process"; the game password, encrypted for this computer, in the state folder |
| Unit and supervisor | `gw-game@.service` in `/etc/systemd/system`, `gw-shim` in `/opt/gameweaver/libexec` | `gw-shim.exe` next to `gw-woven.exe`; Woven copies it into `runtime\shim` |
| Folders | servers folder owned by Woven, group `gameweaver-game`, mode 2750 | servers, backups and `runtime` folders with their own permissions |
| SteamCMD | system user `gameweaver-steam` (its unit adds the `gameweaver-game` group), `gw-steam.socket` and `gw-steam@.service`, and `/var/lib/gameweaver-steam` from `gameweaver-steam.conf` in `tmpfiles.d` | local user `gameweaver-steam` with a generated password and "Log on as a batch job"; its folders and an entry on the servers folder (`prepare_steam_layout`) |

Woven runs a game's Java, .NET, PowerShell or bash launcher only from an absolute path, never by searching `PATH`. The defaults are `/usr/bin/java`, `/usr/bin/dotnet`, `/usr/bin/pwsh` and `/usr/bin/bash` on Linux and Windows PowerShell and `%ProgramFiles%\dotnet\dotnet.exe` on Windows; set others in `woven.toml`:

```toml
[runtime.interpreters]
java = "C:/Program Files/Eclipse Adoptium/jdk-21/bin/java.exe"
```

### Set up a Linux host by hand

The `gameweaver-woven` account and `gameweaver-woven.service` must exist. Run from a checkout with the built `gw-shim`:

```bash
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin gameweaver-game
sudo usermod -aG gameweaver-game gameweaver-woven
sudo install -D -m 0755 target/release/gw-shim /opt/gameweaver/libexec/gw-shim
sudo install -m 0644 packaging/systemd/gw-game@.service /etc/systemd/system/gw-game@.service
sudo install -m 0644 packaging/linux/polkit/50-gameweaver-woven.rules /etc/polkit-1/rules.d/50-gameweaver-woven.rules
sudo install -d -m 0755 /srv/gameweaver-woven
sudo install -d -o gameweaver-woven -g gameweaver-game -m 2750 /srv/gameweaver-woven/servers
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin gameweaver-steam
sudo install -m 0644 packaging/systemd/gw-steam.socket packaging/systemd/gw-steam@.service /etc/systemd/system/
sudo install -m 0644 packaging/linux/tmpfiles.d/gameweaver-steam.conf /etc/tmpfiles.d/gameweaver-steam.conf
sudo systemd-tmpfiles --create /etc/tmpfiles.d/gameweaver-steam.conf
sudo systemctl daemon-reload
sudo systemctl restart gameweaver-woven
sudo systemctl enable --now gw-steam.socket
```

The restart picks up the new group, and Woven connects to the socket for every Steam download. Check that the template loads with `systemd-analyze verify /etc/systemd/system/gw-game@.service`.

Change limits for every server, or for one server, with a drop-in (`sudo systemctl edit gw-game@.service`):

```ini
[Service]
MemoryMax=8G
CPUQuota=400%
TimeoutStopSec=150s
```

`TimeoutStopSec` must be at least the longest stop timeout of any server plus 15 s; Woven refuses to start a server that does not fit and names this setting. A servers folder outside `/srv/gameweaver-woven` also needs `ReadWritePaths=` in drop-ins for `gw-game@.service`, `gw-steam@.service` and `gameweaver-woven.service`.

On Windows there is no manual equivalent for storing the account passwords: the installer creates the accounts, grants the rights and sets the folder permissions (`service prepare`, [windows-packaging.md](windows-packaging.md)), and Woven cannot start game servers until that is done.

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

1. A server whose launch is alive is left alone (state-based no-op), except that its launch steps that are not running are started again (a user's start of a `degraded` server). A runtime record whose process still runs refuses the start; one whose process is gone is cleared. Step records left from an earlier launch are stopped when their identity matches and cleared, never signaled when it does not
2. The stored definition is parsed and validated again; `LaunchValueSource::values` supplies placeholder values and ports (`RecordValues`, the default, supplies only `install_dir`); a template that needs a missing value fails the start naming it
3. `launch::build_set` builds every launch step for this OS in start order from one set of values (more than 4 are refused) and the primary's `LaunchPlan`: for each step the absolute program (install-dir file or an interpreter from `[runtime.interpreters]`, never `PATH`), the environment (Linux: `PATH`, `HOME` = install dir, `LANG`, then the step's `env`; Windows: the shim's minimal set plus `PATH`), the shim stop spec (RCON stops become signal stops) and the readiness plan
4. A new launch id and secret; the server directory and working directory are the install dir, which the launcher confines to `servers_root`
5. `ServerHost::launch` stores the record before the shim can dial and removes it when the start fails. The launch is observed as `Starting`. Steps start in order under one launch id; after each step but the last Woven waits for its shim to dial (up to the attach wait), then `step_start_gap` (2 s), and checks it still runs. A step that ended fails the start with `step_failed: launch step <key> ended during the start`; the steps already started are stopped in reverse order
6. A monitor task waits for readiness of the primary step only: any check passing (port listening in the host socket table, query answering, a console line matching the pattern) makes it `Running`. Checks that cannot be evaluated (a port without a number) are logged and skipped; no evaluable check means ready at once. After the stall timeout the server is reported `stalled` and keeps running. While ready, the query probe runs every 10 s; 3 failures in a row report `unresponsive`, never a kill

### Step before the first start

A step with [`first_start`](game-definitions.md#step-before-the-first-start) runs from `Runtime::first_start`, which the handlers of `server_start` and `server_restart` call before `Runtime::start` when the command says `first_start`. Without it, and in the reconciler, only `start` is called, which answers `first_start_needed` while the file is missing and no file matches `unless`. `Runtime::check_first_start` asks the same before anything stops a running server that has to start again on its own: a restart without the flag, an install, an update and a mod change. It looks at the definition that the command brings, else at the one the host holds.

1. Nothing happens when a launch of the server is on record, the file is there or a file matches `unless`. A folder or link at the path of the file is refused. `CreatedFile::missing` decides this for every caller. It reads at most 10,000 entries of the folder of `unless`, follows no link, and fails when it cannot tell
2. `runtime/first_start.rs` makes the folder of the file and the marker `.gameweaver/first-start`, which names the file
3. The step starts as instance `<id>-s3`, an index no other step can have, and Woven waits up to `timeout_secs`, then kills it. A kill of the server ends it too. Its log is `<key>:console`
4. Exit code 0 and a file with content remove the marker. Anything else fails the start with `first_start_failed` and renames what is there to `<file>.unfinished`, or `<file>.unfinished-2` and so on: an existing file is never replaced
5. A cancel of the command kills the step in the same way, and the game does not start

The marker also covers a run whose end Woven did not see: the attach at boot stops the step, and the next start with the flag sets its file aside and runs the step again. A marker counts only for the file it names. An upload, a rename and a restore that put the file there remove the marker, so a world somebody brought under that name is never set aside.

What a run left is no match for `unless`:

- The file that the marker names, also when the definition has another `creates` since
- Every name with the ending `.unfinished`, with or without a number
- While there is a marker, what the program writes on the way to its file. Factorio writes `world.tmp.zip` before `world.zip`, so every `world.*` counts as part of the run. A save that a user brings under such a name after Woven or the host went down during the step is set aside with the rest

Any other match is the save of a user and counts. `start` then sets the leftovers of the run aside before it launches the game, which could load them as its newest save.

The lock of the server lasts until the work of a command has ended, also when the command was canceled and answered before that: the task takes a `Hold` along (`CommandContext::hold`).

### Stop and kill

- Stop: nothing to do when no launch runs (a crashed server settles as stopped). Otherwise the RCON stop commands when there is a client, then the shim's graceful stop over IPC, or `systemctl stop` when the shim is not connected (Linux; Windows has no equivalent and goes to the kill). Woven waits the graceful timeout plus 15 s, then kills: the shim's kill, then after 5 s `systemctl kill` or the job's `TerminateJobObject`. The record is cleared when the launch is gone
- Kill: the same kill path at once, for every launch step in parallel
- Several launch steps stop in reverse start order: each one is stopped (graceful, then kill) before the step started before it. The primary gets the RCON stop and its definition's stop, the others the `stop` of their step or a signal; the server reads `stopping` until every step ended, and a step that survives its kill fails the stop naming it
- When the primary step exits on its own (a crash), a guard task stops the other steps in reverse order; the reconciler counts one crash for the server. A non-primary step that is down while the primary runs makes `Runtime::condition` report `degraded`; the server keeps running. Every state report while the server is starting or running carries `degraded_steps` (the keys from `Runtime::degraded_steps`, in start order; empty when all run), and the `degraded` report also says it as text in `detail` (`degraded: <keys>`). A change in the set of down steps is reported again
- Exits reach `Supervisor` as `Exited`: the launch ends (a crash unless a stop was requested or in progress), the record is cleared and the exit code and the last 50 console lines stay until the next start
- A launch whose shim is not connected 30 s after it started is checked against its identity on every `status`; a gone process is settled from its `last-exit.json`

### Attach and orphans

`attach_all` checks every record concurrently with `ServerHost::identity`: Linux compares the unit's `ActiveState`, `InvocationID` and `MainPID` (a record without an invocation id adopts the active unit and stores its identity); Windows opens the shim pid and compares its creation time and job membership. Alive servers are adopted (ready at once when last reported running, otherwise readiness is watched again) and get 30 s to dial back. Gone servers are settled from `last-exit.json` of the same launch (read with the untrusted-file rules); without one the end counts as a crash. A different identity is never signaled: the record is cleared and reported as a mismatch.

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

- `launch_values_set { server_id, values }` carries `LaunchValue { name, value }` pairs (names from `LAUNCH_VALUE_NAMES`: ports, `server_name`, `password`, `admin_password`, `rcon_password`, `max_players`, `memory_min`, `memory_max`, `eula_accepted`, `game_token`; never `install_dir`). Every value is `Sensitive`, so the command is sealed in the server queue and redacted in logs. The server sends it before a start or restart and after a rename, an EULA acceptance, a password change, a port change, a change of a limit or of the override or shared profile The handler replaces the whole set for the server
- Woven stores one JSON blob per server in `local_secrets` under `launch/<server_id>` (`runtime/launch_values.rs`: `LaunchValueStore`, `StoredValues`). It is sealed like the other Woven secrets and removed with `ServerRepo::delete`
- `StoredLaunchValues` implements `LaunchValueSource` and is set on `NativeParts::values` in `runtime/boot.rs`. A value a template needs but the set lacks fails the start naming the value; nothing stored falls back to `LaunchValues::for_install_dir`
- RCON for the console: `LaunchValueStore::get(server_id)` returns `StoredValues`; `StoredValues::rcon()` is `Option<(u16, &str)>` (port, password). The password can be empty when none is set. Values redact in `Debug` and are zeroized on drop
- Sources on the server, one per placeholder: `server_name` is `game_servers.name`; `eula_accepted` is `eula_accepted_at`; the four ports are `game_port`, `peer_port`, `query_port` and `rcon_port`; the three passwords and the token are the sealed secret columns, opened for each push and never cached; `max_players`, `memory_min` and `memory_max` are the nullable columns `max_players`, `memory_min_mb` and `memory_max_mb` (memory is sent as `<n>M`). A value without a source is not sent, so a template that needs it fails the start naming it. Creating a server refuses a definition's missing limits (`servers/limits.rs`, which asks `Definition::uses`); ranges are 1 to 100000 players and 64 to 1048576 MB, minimum not above maximum, maximum not above the host's reported memory
- Drift: Woven lists `launch_values_hash` per server in `InstalledServer` of its inventory (reported on every connection and on `inventory_refresh`): SHA-256 of the name-sorted `name=value` lines, lowercase hex (`gw_protocol::launch::launch_values_hash`), absent when it holds no set. `servers/launch_drift.rs` computes the same hash from the server's data and, when the hash is missing or differs (constant-time compare), queues one `launch_values_set` as the system actor, at most once per server per 60 seconds. The hash is derived from passwords: `InstalledServer` hides it in `Debug`, the server strips it before storing the inventory and never logs it. It is not part of `server_state` events (those are only sent on a state change) and is never forwarded to browsers
- A start on a host that never received a set fails a missing value with "push pending, start again once the server is connected"; `LaunchValues::pushed` tells the two cases apart
- `port_status { server_id }` is read-only and returns `ResultData::PortStatus { ports: Vec<PortState> }`: for each port the stored values name, the role, the port, the transport and whether the host holds it (`SocketTable`)
- The server's port test (`POST /api/v1/servers/{id}/reachability`, `gw-server/src/servers/ports.rs`) compares what `port_status` reports with the allocation. With `ports.reachability_probe` on it also probes, from the server, at most 2 public addresses the host reported for itself (TCP connect, or a query for UDP query ports, 3 s each; other UDP ports are `unverified`), once every 10 s per server
- `runtime/port_check.rs` runs once in the native start path before the launch: the port probe first, then a bind on `0.0.0.0` and `::` (`NativeConfig::bind_check`, on by default). A port in use or one the account may not bind fails the start with `port_in_use: ...` and a failed state; the process id of the holder is not reported

- Launch values: `servers_launch_values_capture.rs` sets a global tracing subscriber and checks that join, admin and RCON password values reach the host in `launch_values_set` and appear in no log line, audit entry, event on `server:{id}` or `host:{id}` and API answer.

## Reconciliation

`src/reconcile.rs` keeps each game server's actual state at its desired state. `src/runtime/mod.rs` is the seam it drives: the `Runtime` trait (`attach_all`, `start`, `stop`, `kill`, `status`, `orphans`, plus `condition`, `last_lines` and `changes`) and the contract every implementation keeps, written on the module. `NativeRuntime` implements it; `runtime/fake.rs` is the in-memory runtime the tests use. `run` builds the native runtime at start (`Woven::with_native_runtime`); when it cannot (no game account, endpoint squatted) Woven logs a host warning and runs without one, leaving game servers alone. Tests set a runtime with `Woven::with_runtime`.

Boot order in `Woven::serve`, before any server connection:

1. `Reconciler::boot` stores the host boot id in `host_boot` (Linux `/proc/sys/kernel/random/boot_id`, elsewhere `boot_time:<secs>` from the boot time, matched within 60 s) and compares it with the previous one
2. `attach_all` adopts servers that kept running (reported once with reason `reattached`) and reports the ones that ended while Woven was down or whose identity no longer matches (never signaled). `orphans` are logged as host warnings and never killed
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
- `ServerGate` is one lock per server. `Reconciler::install` wraps the handlers of every kind the executor serializes per server so they hold the lock while they run, and the reconciler skips a locked server. The wrappers of `server_start`, `server_restart`, `server_stop` and the unlocked `server_kill` also record the user's intent (desired state and resetting the crash-loop limit) before the handler runs
- `desired_state_sync` stores `desired_state` for servers in local state and ignores the rest; a sync older than one already applied (by `generation`, within 10 minutes) is ignored, because two syncs can run at once
- A server whose sync says `start_pending` is not started by the reconciler for up to 10 minutes: the start on its way (`start_command`) brings the profile. The wait ends with that start, and a sync that still names a start which has ended begins no new one. The 10 minutes count from the end of the last command of the server, so a long update does not use them up. A server seen running does not wait: when it crashes, it is restarted as usual
- `server_state` events go out on transitions only (the stored `actual_state` is the baseline) with the reason in `detail`: `user`, `reconcile`, `crash`, `boot`, `host_reboot` or `reattached`. A runtime condition is sent as the `detail` of the unchanged state, once when it appears (`stalled` while starting, `unresponsive` while running) and once when it clears. Every report carries `config_hash` when one is stored; a crash also carries `console_tail`, the last 50 console lines. Before the executor starts they are written to the outbox directly; afterward through `Exec::outbox()`
- An install or update sends no `server_state`. The server (`servers/events.rs`) reads the build from the result of the command and from the servers the inventory lists, stores it with `GameServerRepo::set_installed` and turns `not_installed`, `installing` and `updating` into `stopped`; every other state stays. The inventory goes out on every connection, so a result that got lost is caught up with, and also servers installed by an older version
- The loop also runs whenever the runtime's `changes()` counter moves (a server became ready, stalled, crashed or stopped), so reports do not wait for the next 10 s pass

A restart interrupted by a Woven restart is answered `woven_restarted` by the executor and `server_restart` is not retried, so the reconciler alone brings the game back, once.

`src/reconcile/tests.rs` covers boot without a connection, adoption without a start or stop, crash restarts through the whole policy, failed starts, the gate and a running command, a sync applied within one loop through the executor, stale syncs, the loop while offline, a host reboot that starts wanted servers, the restart limit holding through a reboot until a user start, the full restart allowance after a user start, a same-boot crash, mismatches and orphans, and the interrupted restart. On the server, `servers/desired_state.rs` (`DesiredStates`, `WovenState::desired_states`) queues `desired_state_sync` commands on connect and on `changed` while the host is online, from a `DesiredStateSource` the game server feature registers; `gw-server/tests/it/servers_desired_state.rs` drives it with a fake Woven.

## Console and RCON

`Console::start` (from `runtime/boot.rs`) subscribes to `Supervisor::console_feed()` before the runtime endpoint serves, so lines replayed after a re-attach are not missed. `Woven::connect` registers the handlers and attaches the outbox writer; until then events are written to the outbox store directly. The capture task stops after the endpoint and flushes what it holds before the state store closes.

Capture (`console/capture.rs`):

- Each line is cleaned with `gw_protocol::console::clean_line`: C0 and C1 controls (tab kept), DEL, bidirectional overrides and isolates (U+202A-U+202E, U+2066-U+2069) and terminal escapes are removed, except SGR color sequences (`ESC [ ... m`, at most 32 parameter characters), and the line is cut at 4 KiB on a character boundary
- Per server the task tracks the launch and the last shim sequence number. A new launch, or the first lines after Woven starts, emits `console_mark` with the launch id; lines at or below the last number are dropped (replays); a hole emits `console_mark` with the `lost` range
- Batches go out every 250 ms or at 256 lines or 256 KiB as `console_lines`, outbox class `metric` (dropped first under the outbox cap, never before state events). The queue in front of the outbox holds at most 5,000 lines or 8 MiB; when full the oldest batch is dropped and reported as a lost range
- Capture runs per channel: a launch step other than the primary has its own launch tracking and sequence numbers, and its `console_mark` and `console_lines` carry the server id and `step` (the step key; absent for the primary), so the server keeps one console per step
- When the feed lags (`broadcast` overflow), the task asks every shim to replay from its last forwarded number (`IpcHandle::replay_since`) and drops the out-of-order lines of the window until the replay arrives (5 s at most)

RCON (`console/rcon.rs`): Source RCON over TCP to `127.0.0.1:<rcon port>`; non-loopback addresses are refused. Packets are capped at 16 KiB (both directions), the reply at 64 KiB (`truncated` beyond), the whole exchange at 10 s. Multi-packet replies end at the reply to an empty sentinel packet, or after 500 ms of silence for games that do not answer it (Minecraft). The port and password come from the launch values the server pushed (`rcon_port`, `rcon_password`); the password is held in `Zeroizing`, redacted in `Debug` and never logged or put in an error. Failure codes: `rcon_not_configured`, `rcon_unreachable`, `rcon_auth_failed`, `rcon_timeout`, `rcon_protocol`, `unknown_server`.

Handlers (`exec/handlers/console.rs`): `console_input` sends one line to the shim's stdin (`server_not_running` when no shim is attached, `console_busy` when its queue is full, `invalid_input` for control or bidi characters); the line is never echoed into logs or errors. `rcon_command` answers with `ResultData::RconReply`. Both are bypass commands (no slot, no journal retry) and stop on cancel. `console_input` with `step` goes to that launch step's shim: `step_target` derives the step's channel and requires a `server_step_runtime` record for that server and key (`step_not_running` otherwise, the primary's key included). The executor accepts only server ids, so a channel id sent as `server_id` fails `unknown_server`. RCON has no `step`: it belongs to the primary. Woven announces `console_steps` in `hello` (`gw_protocol::envelope::capability`); the server sends `step` only to a Woven that does, because an older one would ignore the field and write the line to the primary.

Tests: `console/capture/tests.rs` (cleaning, dedupe and launch marks, shim gaps, a 10,000-line burst against a blocked outbox staying bounded with complete lost ranges, lag and replay, flush on stop), `console/rcon/tests.rs` (an in-process RCON fixture: login and command, wrong password, multi-packet replies with and without the sentinel, truncation and cleaning, a mute server, oversized packets, closed port, refused remote addresses, launch-value targets), `exec/handlers/console.rs` unit tests.

- Step input: the server re-checks `CONSOLE_STEPS` in the live session of the host when a `console_input` with a `step` is dispatched (`StepInputGate`, a pre-dispatch hook), so a Woven that rolled back to a build without step input fails the command with `unsupported_on_host` instead of writing to the primary. A Woven cannot check this itself: the build that lacks the feature cannot be changed.

## Per-server metrics and logs

Metrics (`src/metrics_server.rs`): `run` queues one `server_metrics` event per running server every 15 s while a session is up (outbox class `metric`), started next to the host reporter in `Woven::connect` when the native runtime runs.

- Tree: the root is the runtime record's `main_pid` (the Linux unit's main process, the shim) or `shim_pid` (Windows); `ProcessTable` reads every process with sysinfo (CPU needs two refreshes, so the table primes itself on creation) and `sum_tree` adds CPU and resident memory of the root and every descendant, once each. A server with several launch steps also adds the trees of its step records in `server_step_runtime` (`sum_trees`; a process counts once, a server without its primary reports nothing). Servers re-attached after a Woven restart are covered because the roots come from `runtime.db`
- Players come from `Observed::players`, which the readiness monitor sets from every query probe (`ProbeOutcome::player_counts`); a silent probe clears it. Uptime is the time since the record's `launched_at`
- Network: the `NetCounters` seam. `UnitIpCounters` (Unix) runs `systemctl show --property=IPIngressBytes --property=IPEgressBytes gw-game@<id>.service`; the game unit sets `IPAddressDeny=`, which makes systemd account IP traffic. The primary unit and the unit of every launch step record (`unit_name`) are read and their rates add up (`RateTracker` keeps one baseline per unit); only `gw-game@<instance>.service` names reach `systemctl` (`is_game_unit`). `parse_ip_counters` treats `[not set]` and the unset value as unavailable. Counters become rates through `metrics::RateTracker`. Other hosts use `NoNetCounters` and send no rates, so the server reports the network as unavailable

Logs (`src/exec/handlers/logs.rs`): `log_fetch` sources `file { path }` (tail as `Logs`), `directory { path }` (`FileList`) and `chunk { path, offset, max_bytes }` (`FileContent`, base64 through `gw_protocol::b64`, at most 256 KiB). A path is served only when the stored definition names it for this OS (a `LogFile`, a file directly in a `LogPathRoot`) or it is a shim console log file (`.gameweaver/console.log[.N]`, or `.gameweaver/s<n>/console.log[.N]` with n = 1 to 3 for another launch step; `directory` accepts `.gameweaver` and `.gameweaver/s<n>` and lists only console log files there); anything else fails `log_not_allowed`. Files open through `Confined::open_read_untrusted` with the game account as owner (`log_untrusted`); with isolation `none` they open as Woven's own files. The handler is not registered when the game account cannot be found on an isolating host. Console log lines are parsed from the shim format, other text is cleaned with `clean_line`.

The server (`servers/logs.rs`) resolves a key to a path from the effective definition (`LogCatalog`), never from the request: `console[.N]` in `.gameweaver/`, `<step key>:console[.N]` in `.gameweaver/s<n>/` where n comes from the step's place in start order (`gw_gamedef::secondary_steps`), so a step key is never joined into a path. The list labels a launch step's console files with `step`. Reads go through `log_fetch` commands (30 s lifetime) whose results arrive on `CommandService::subscribe_finished`.

- Metrics: figures stay process-tree sums from the runtime record's root pid (sysinfo), not cgroup or job accounting. A cgroup read would count processes that detach from the tree and give exact CPU time, but it needs a unit per server on every platform and a Windows job object reader; the tree sum is kept because the host owner trusts every server on the host and a detached process is rare.

Back to the [developer guide](README.md).
