# ADR 0002: Game process isolation

Audience: developers and maintainers

- Status: accepted - the mechanism rests on the ADR 0003 spike evidence and the unit tests below; the rows marked "owner check" are confirmed by the root and Administrator scripts, not by CI
- Date: 2026-12-18
- Scope: Woven (`gw-woven`, `src/runtime/isolation*.rs`), `packaging/systemd/gw-game@.service`, `packaging/linux/polkit/50-gameweaver-woven.rules`, the isolation directives of `packaging/systemd/gameweaver-woven.service`, the Linux and Windows installers

## Context

Game servers run untrusted code: the server binary, and any mod or plugin the owner installs. Woven holds the host identity key, the per-launch IPC secrets, the server's backups and the Steam credentials, so a game process must not run as Woven's account. [ADR 0003](0003-persistent-game-processes.md) fixes how a game server outlives Woven (the shim, the systemd template unit, the named Job Object) and which accounts and privileges that needs. This ADR records what the game account can and cannot reach, and the trade-offs taken where the plan and the OS disagree.

Owner decisions this rests on:

- "hosts are single owner (no mutual-distrust isolation between users on one host in v1)"
- One dedicated low-privilege account per host for game processes, `gameweaver-game`; per-server isolation is a later change
- SteamCMD runs as `gameweaver-steam`, never as the game account or Woven (ADR 0003)
- Woven service defaults: "accept SYSTEM in the identity key ACL, no `ConfigurationDirectory=` (8-4 creates /etc/gameweaver-woven as root), Linux servers_root /srv/gameweaver-woven/servers and backups_root /var/lib/gameweaver-woven/backups"
- After a host reboot nothing is held: servers wanted running are started, and the crash restart limit applies

## Shared trust boundary

Every game server on a host runs as `gameweaver-game` and keeps its files under one `servers_root`. A hostile mod in one server can therefore read and change every other server's files, read the memory of every shim (including each shim's IPC secret) and send console lines and exit reports for any server on the host. This is accepted for v1. What stays outside the boundary:

- Woven's state (identity key, `woven.db`, `runtime.db`, launch secrets), config and logs
- backups
- SteamCMD homes, credentials and runscripts
- other accounts' processes (Linux `ProtectProc=invisible`; Windows the game account cannot open Woven's or SYSTEM's processes)

Per-server Linux mount namespaces and per-server Windows accounts are the backlog fix ("Per-server isolation for shared hosts").

## Decision

### Launch

`IsolationLauncher` (`runtime/isolation.rs`) has two calls:

- `prepare_server` then `PendingLaunch::start` (or `launch_server`, which stores the record in between): the shim for one server, detached from Woven. The runtime record is stored before the shim can dial
- `run_task(spec, RunAs)`: a short-lived child of Woven that dies with it

| | Linux | Windows |
| --- | --- | --- |
| Server | `systemctl --no-ask-password start gw-game@<id>.service`; the template fixes the account, hardening, limits and `ExecStart` | `CreateProcessAsUserW` with a `LogonUserW` batch token, suspended, assigned to the named job `Global\gameweaver-<id>` (limits, UI restrictions, no `KILL_ON_JOB_CLOSE`), then resumed |
| Secret | written to `/var/lib/gameweaver-woven/launch/<id>.secret` (0600); systemd reads it as root (`LoadCredential=`); Woven deletes it once the unit runs | read end of an anonymous pipe, the only data handle in `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` |
| Spec | `/run/gameweaver-woven/<id>/launch.json`, dir 0750 and file 0640, group `gameweaver-game` | `<Woven>\runtime\launch\<id>.json`, game account read only |
| Record | unit name, then `InvocationID` and `MainPID` after the start | shim pid, creation time, job name |
| Task as Woven | child in its own process group, killed with the group | child in an unnamed job with `KILL_ON_JOB_CLOSE` |
| Task as game account or `gameweaver-steam` | not supported yet (see Deviations) | same job, `CreateProcessAsUserW` with that account's token |

On Windows a launch as another account sets an empty desktop name (`lpDesktop = ""`). With a null name the child asks for Woven's own window station, which the game account cannot open, and any game that loads `user32.dll` fails to start with `0xC0000142`; with an empty name, and no window station handle in the inherited list, Windows connects the process to the window station of the game's own logon session and creates it on first use. ADR 0003's spike game did not load `user32.dll`; the owner check starts a `powershell.exe` child of the game to cover it.

### Ownership

An unprivileged Woven cannot `chown` to another account, so no file changes owner. Instead, every server directory grants both accounts read and write:

- **Linux**: `servers_root` is owned by `gameweaver-woven`, group `gameweaver-game`, mode 2750, so the game account can enter it but not add, rename or remove server directories. Server directories are owned by `gameweaver-woven`, group `gameweaver-game`, mode 2770 (set-group-id), with the default ACL `u::rwx g::rwx o::---` (plus `u:gameweaver-steam:rwx` on install directories, 6-4) and mask `rwx`. The game unit has `UMask=0007`. Woven holds `gameweaver-game` as a supplementary group, so it reads and writes the game's files through the group, and the game reads and writes Woven's through the group
- **Windows**: `servers_root` has a protected DACL - SYSTEM, Administrators and Woven full control, `gameweaver-game` read and execute on the folder and an inherit-only Modify entry for everything below it. Every server directory and file inherits the game entry, so no change is needed after a write

`GameOwnerHandBack` is the `OwnershipHandBack` of `config_apply`. On Linux it walks the written path without following links and, on entries Woven owns, sets group `gameweaver-game`, group read-write and set-group-id on directories, and clears set-id bits and access for others. On Windows it checks that the file grants the game account write access through the inherited entry and fails with `ownership_failed` (repair permissions) when it does not.

`repair_permissions(server_dir)` applies the same rules to a whole tree without following links: on Linux it fixes Woven-owned entries and reports entries owned by anyone else; on Windows it resets every entry whose DACL is protected or lacks the game entry to inherited permissions. `check_drift` returns host warnings; the supervisor runs it at every start:

| Check | Linux | Windows |
| --- | --- | --- |
| Link protection | `fs.protected_hardlinks` and `fs.protected_symlinks` are 1 | n/a |
| `servers_root` | group `gameweaver-game`, set-group-id, group read and search, nothing for others | inheritable game Modify entry |
| Private trees | `backups_root`, the state dir, the launch secret dir and the SteamCMD runscripts: no group or other access, not owned by the game account; `/var/lib/gameweaver-steam` may be traversed (0711) but not listed | `backups_root` and the state dir: no entry for the game account, Everyone, Authenticated Users, Users or Interactive |
| Game-readable trees | `/run/gameweaver-woven`: group `gameweaver-game`, mode 0750 | shim and launch dirs: no write for the game account or those groups |
| Mode | `isolation = "none"` | `isolation = "none"` |

### Accounts and grants

| Account | Linux | Windows |
| --- | --- | --- |
| `gameweaver-game` | system account, no login shell, no home | local account with a generated password and `SeBatchLogonRight`; description at most 48 characters |
| `gameweaver-woven` / `NT SERVICE\GameweaverWoven` | supplementary group `gameweaver-game`; polkit `manage-units` for `start`, `stop`, `kill` on `gw-game@<uuid>.service`, non-transient | `SeAssignPrimaryTokenPrivilege` and `SeIncreaseQuotaPrivilege` as LSA account rights; the game password, DPAPI-protected (machine scope, per-account entropy) in `state\accounts\gameweaver-game.dpapi`, readable by SYSTEM, Administrators and Woven |

The installer (or `prepare_layout` on Windows, run elevated) creates the layout:

| Directory | Woven | Game account |
| --- | --- | --- |
| `<Woven>\runtime` | modify | none |
| `<Woven>\runtime\shim`, `<Woven>\runtime\launch` | modify | read and execute |
| `servers_root` | full control | read and execute on the folder, modify below it |
| `backups_root` | full control | none |

On Windows the game account reaches `runtime\shim` and `runtime\launch` through "Bypass traverse checking", which every account holds by default; it gets no entry on the Woven root or `runtime`. ADR 0003's spike granted an explicit traverse entry instead.

### Isolation off

`[runtime] isolation = "none"` in `woven.toml` runs game processes as Woven's account, still detached. Woven reports it as a host warning on every start. On Linux it also needs a root-owned drop-in that sets `User=gameweaver-woven` and `Group=gameweaver-woven` on `gw-game@.service`; Woven checks the unit's `User` before every start and refuses a mismatch in either direction. The template's other hardening still applies, including `InaccessiblePaths=` on Woven's state.

## Isolation properties and evidence

| Property | Linux | Windows |
| --- | --- | --- |
| Game runs as the game account | `User=` in the template; ADR 0003 "Shim launched as the game account"; owner check `ps -o user` | ADR 0003 W5; owner check reads the shim's token owner |
| Game outlives Woven stop, crash and update | ADR 0003 L1 (no `Requires=`, `BindsTo=` or `PartOf=`; template test) | ADR 0003 W5, W6 (no `KILL_ON_JOB_CLOSE`; `server_jobs_keep_running_when_closed_and_task_jobs_do_not`); owner check closes Woven's handles and finds the shim alive |
| Game cannot read Woven state or the identity key | `InaccessiblePaths=` and the 0700 state dir; owner check `cat .../identity/client.key` fails | state dir DACL has no game entry (`layout_dacls_keep_the_game_account_out_of_private_trees`); owner check |
| Game cannot read backups, SteamCMD homes or runscripts | `InaccessiblePaths=`, modes 0700 and 0750 without the game group; ADR 0003 L5; owner check `sudo -u gameweaver-game` | backups DACL without the game entry; ADR 0003 W10; owner check |
| Memory limit kills the game | `MemoryMax=` (cgroup v2); owner check with a drop-in and an allocating process | job memory limit; `job_memory_limits_stop_a_hog` (CI) and owner check |
| Process and CPU limits | `TasksMax=`, `CPUQuota=` from the template and drop-ins | job active-process limit and hard CPU cap, read back in `server_jobs_keep_running_when_closed_and_task_jobs_do_not` |
| Woven can only start, stop and kill its game units | polkit rule; `the_polkit_rule_decides_as_documented` evaluates it under Node; ADR 0003 L6; owner check `systemctl start` of another unit and `systemd-run` as `gameweaver-woven` fail | n/a (no service manager grant) |
| Unit cannot be pointed at another program or account | Woven has no grant for `set-property`, drop-ins or transient units (ADR 0003 L6) | the job and process are created by Woven with fixed arguments |
| Only the secret pipe, the job handle and stdio are inherited | n/a (`LoadCredential=`) | `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` in `spawn`; ADR 0003 W5 |
| Game sees no other account's processes | `ProtectProc=invisible` | the game token cannot open service or SYSTEM processes |
| Server files usable by both accounts without `chown` | `hand_back_gives_written_files_and_new_parents_group_read_write`, `server_dirs_are_set_group_id_with_a_default_acl_and_repairable` | `hand_back_and_repair_follow_the_inherited_entry` |

## Deviations from the plan

Each is a conscious trade-off; the more recent, tested source wins.

- **`KillMode=mixed`, not `control-group`**: ADR 0003 (tested in L4) sends SIGTERM to the shim only, which runs the stop spec; `control-group` would signal the game directly and skip the stop spec
- **Server dirs owned by Woven, group `gameweaver-game`**: the plan said owner `gameweaver-game`, group `gameweaver-woven`. Woven cannot create files owned by another account without a capability, and ADR 0003 gives Woven the game group, so the group is the shared one
- **`TimeoutStopSec` is fixed, not rendered per instance**: rendering it would need a per-instance drop-in, which Woven cannot write without a grant ADR 0003 rejected (`set-property` and drop-ins accept `DeviceAllow=` and persistent changes). The template sets 90 s; before each start Woven reads the unit's `TimeoutStopUSec` and refuses a server whose graceful timeout plus 15 s does not fit, naming the drop-in to add. The default graceful timeout (60 s) fits
- **No per-server limits on Linux yet**: for the same reason, a Linux launch with limits fails with `Unsupported`; limits come from the template and root-written drop-ins. A delegated sub-cgroup inside the unit would need the shim to move the game into it (a shim change)
- **`systemctl`, not zbus**: Woven runs `systemctl --no-ask-password --quiet` with an explicit argument list (no shell) and an empty environment. It makes the same D-Bus calls under the same polkit rule and adds no dependency; ADR 0003's evidence used both
- **Linux tasks as the game account or `gameweaver-steam`**: Woven has no capabilities, so it cannot start a process as another account. `run_task` refuses them with `Unsupported`. Extraction into server directories runs inside Woven through `Confined` (6-1), and the directory policy gives the game account access, so no game-account task is needed for it. SteamCMD (6-4) needs a mechanism: a second polkit-granted template (`gw-steam@.service`) is the likely choice
- **No traverse entry on the Woven root for the game account** (Windows): see Accounts and grants

## Unit hardening

`gw-game@.service` sets `NoNewPrivileges`, an empty `CapabilityBoundingSet=`, `RestrictSUIDSGID`, `ProtectSystem=strict` with `ReadWritePaths=/srv/gameweaver-woven/servers`, `InaccessiblePaths=` on Woven's state, Steam's home and the config dir, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `ProtectProc=invisible`, the kernel and clock protections, `RestrictNamespaces`, `RestrictRealtime`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`, `IPAddressDeny=169.254.169.254`, `MemoryMax=80%`, `OOMPolicy=continue` (the shim reports the killed game as a crash), `TasksMax=4096` and `CollectMode=inactive-or-failed` (Woven cannot call `reset-failed`). There is no CPU cap by default (`CPUQuota=`).

`systemd-analyze verify` passes for the template, an instance and `gameweaver-woven.service` on Ubuntu 24.04 (systemd 255.4-1ubuntu8.19, in a container), and `systemd-analyze security --offline=yes` rates an instance 3.1 OK; the remaining exposure is the network access and system calls games need.

Left out for game compatibility: `MemoryDenyWriteExecute=` (JIT runtimes), `SystemCallArchitectures=native` (32-bit servers), `SystemCallFilter=` and `LockPersonality=` (Wine-based servers), and `RemoveIPC=` (servers share the account). A custom `servers_root` needs a drop-in adding it to `ReadWritePaths=`; Woven checks this before each start.

`gameweaver-woven.service` gains `SupplementaryGroups=gameweaver-game` and `RuntimeDirectory=gameweaver-woven` (0750, preserved across restarts so running shims keep their socket). systemd creates the runtime directory with Woven's own group; `prepare_runtime_dir` sets it to `gameweaver-game` at start, which Woven may do as a member.

## Windows host shutdown

Windows gives console processes that are not services about 5 s at shutdown, which cuts a longer graceful stop short. Woven therefore accepts `SERVICE_ACCEPT_PRESHUTDOWN`, and on pre-shutdown stops every running server through its runtime before reporting `SERVICE_STOPPED`. The hook lives in `service/windows.rs` and `service/windows_ffi.rs`; the stop-all is `runtime::stop_all`.

The service account cannot change its own service configuration, so `SERVICE_CONFIG_PRESHUTDOWN_INFO` is set once by `gw-woven service install` to a fixed 180 s rather than to the longest graceful timeout of the moment; game servers get up to 160 s in total. A graceful timeout longer than that is cut short at a host shutdown and the shim's own shutdown handling takes over.

## Limitations

- The shared trust boundary above
- Linux: a custom `servers_root` outside `/srv/gameweaver-woven` needs drop-ins for both units (`ReadWritePaths=`)
- Linux: `MemoryMax=` needs cgroup v2 with the memory controller (every supported distro)
- Windows: the game account's password is stored, DPAPI-protected, on the host; anyone with Administrator rights can recover it, as they can any secret on the host
- Windows: a hardening policy that removes "Bypass traverse checking" from Everyone breaks the shim's access to its spec; the drift check does not detect it

## Open checks

- Root and Administrator checks for each row above, scripted for Ubuntu 24.04 and elevated Windows 11
- A real Windows host shutdown with a long graceful timeout, once the pre-shutdown hook exists
