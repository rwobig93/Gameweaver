# Woven service, keys and self-update

Audience: contributors and maintainers. How `gw-woven` runs as a service, protects its identity and updates itself. Module map: [woven.md](woven.md).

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
| `Woven\state\`, `Woven\logs\`, `Woven\updates\` (the update spool) | Administrators | modify, without changing permissions | as above |
| `Woven\state\identity\` | the writer | full control | as above |

Any user can create folders under `%ProgramData%`, so an existing `Gameweaver` or `Woven` folder must be owned by SYSTEM, Administrators or `TrustedInstaller`, and `woven.toml` by one of them or the user who runs the install; otherwise the install stops instead of trusting something another user could still change. Woven also locks the shared `Gameweaver` folder when other accounts can change it: the server keeps its configuration and key there. Users can still list it, because game servers run below it. An access list that is locked already stays, because the server's names its own service.

`service prepare-updates` does only the part an upgrade needs: it locks the shared folder and creates the update spool, which Woven may not create itself. Both installers run it on every upgrade. The privileges ADR 0003 grants to the service account for launching game processes are added by the installer, not by `service install`.

## systemd unit

`packaging/systemd/gameweaver-woven.service` is `Type=notify` and runs as `gameweaver-woven` with `StateDirectory=gameweaver-woven` (0700), `UMask=0077`, `LimitCORE=0` and `Restart=on-failure`, plus the hardening list from the security research.

Deliberately left out:

- `ProtectProc=invisible` and `ProcSubset=pid`: they hide game processes and the host `/proc` files Woven reports on
- `PrivateUsers=`: it breaks the system D-Bus credentials Woven uses to manage `gw-game@` units
- `ConfigurationDirectory=`: on systemd 255 it chowns `/etc/gameweaver-woven` to the service user and mounts it writable inside `ProtectSystem=strict`, so Woven could rewrite its own server URL and CA pin. The package creates the directory instead (root, 0755; `woven.toml` root:gameweaver-woven, 0640)
- `SystemCallFilter=~@resources`: backups lower their own CPU and IO priority
- `RestrictSUIDSGID=`: it refuses the set-group-id server directories (mode 2770), so no game server could be installed

`SystemCallFilter=@chown` follows `~@privileged`, which would take it away: Woven gives its runtime directory and the server files to the group `gameweaver-game`. Without `CAP_CHOWN` it can only choose among its own groups.

For game processes the unit adds `SupplementaryGroups=gameweaver-game` (shared server files and the IPC socket group) and `RuntimeDirectory=gameweaver-woven` with mode 0750 and `RuntimeDirectoryPreserve=yes`, so running shims keep their socket while Woven restarts. Woven starts game units through polkit, not through any directive here; see [Game process isolation](woven-runtime.md#game-process-isolation).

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

Game servers are re-attached from `runtime.db` in every case (see [Reconciliation](woven-runtime.md#reconciliation)). For deb, rpm and Windows installer kinds the helper also needs the installed package in its cache to roll back, because Woven never stages a `previous-package` (a push from the bundle must not reach the internet). `install.sh --kind deb|rpm` seeds it at install time and every confirmed update refreshes it; hand installs run `gw-update-helper seed-package` ([ADR 0004](adr/0004-privileged-update-helper.md#seeding-the-installed-package)). Without it the helper refuses before anything is stopped (`update_failed`, with a reason naming that command).

Tests: `src/update/tests.rs` verifies the signed manifest fixtures of `gw-update` with the test keys (own key, other kinds and targets, downgrade, same version, a replayed older manifest, the major jump, a foreign key, a changed manifest, a swapped signature) and runs everything after verification with plans built in the test, since the fixtures' artifacts cannot be reproduced: staging and hand-over, a tampered artifact, the drain timeout, a helper refusal, an open attempt, the recover start, the restore (once, never `runtime.db`) and the `hello` mirror. `src/exec/tests.rs` checks that the drain waits for a running install, holds new commands and lifts the hold on timeout. No automated test covers real systemd, polkit or Windows SCM runs.

Back to the [developer guide](README.md).
