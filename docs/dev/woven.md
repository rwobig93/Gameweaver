# Woven

Audience: contributors and maintainers.

Woven (`gw-woven`) is the host service. This page maps its modules and explains the service, key storage and hardening decisions. The persistent game process design is [ADR 0003](adr/0003-persistent-game-processes.md); user-facing commands are in [install-woven](../user/install-woven.md).

## Module map

| Path | What lives there |
| --- | --- |
| `src/main.rs` | module list and entry point |
| `src/cli.rs` | clap commands (`run`, `service`, `diagnose`, `version`) and `diagnose` |
| `src/paths.rs` | platform layout; every path is absolute and Woven never changes its working directory |
| `src/config.rs` | `woven.toml` loading and validation; read-only at runtime |
| `src/logging.rs` | subscriber set-up (stderr, journald via stdout, Windows daily file) and the `Sensitive<T>` redaction wrapper |
| `src/keystore.rs` | identity files (`client.key`, `client.crt`, `ca.pem`) and the Windows ACL policy (`windows_acl`) |
| `src/keystore_windows_ffi.rs` | FFI: security descriptor calls (query, apply, current user SID) |
| `src/service/mod.rs` | `ServiceHost` life cycle, `StatusSink`, the `Woven` service and the `run` command |
| `src/service/systemd.rs` | `Type=notify` readiness and `service start|stop|status` via `systemctl` |
| `src/service/windows.rs` | SCM status reporting, `service install|uninstall|start|stop|status`, ProgramData ACLs |
| `src/service/windows_ffi.rs` | FFI: `define_windows_service!` entry point and control handler registration |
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
- Back up the state directory with `identity/local.key`; the databases are not readable without it

## Tests

`cargo test -p gw-woven` covers config validation, the state stores (a real process abort mid-transaction and after commit, outbox order and cap, sealed secrets absent from the files, replacing `woven.db` with an older copy, the runtime schema lint and N-1 reader, file protection on both OSes), config validation, both path layouts, redaction, the keystore on each OS (Unix modes and symlinks, Windows DACLs for the current user and the service SID, refusal of a widened or inherited DACL) and the service host (start and stop without a service manager, a stop deadline, a failed start, and refusal of a world-readable key on Unix). Registering the real Windows service needs elevation and is checked by hand with `gw-woven service install`, `start`, `stop` and `uninstall`.

Back to the [developer guide](README.md).
