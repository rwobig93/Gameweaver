# ADR 0002: Game process isolation

Audience: developers and maintainers

- Status: accepted - the mechanism rests on the ADR 0003 spike evidence and the unit tests below; the parts marked "manual check" have no automated test ([Checks without an automated test](#checks-without-an-automated-test))
- Date: 2026-12-18
- Scope: Woven (`gw-woven`, `src/runtime/isolation*.rs`), `packaging/systemd/gw-game@.service`, `packaging/linux/polkit/50-gameweaver-woven.rules`, `packaging/systemd/gw-steam.socket` and `gw-steam@.service`, `packaging/linux/tmpfiles.d/gameweaver-steam.conf`, the isolation directives of `packaging/systemd/gameweaver-woven.service`, the Linux and Windows installers

## Context

Game servers run untrusted code: the server binary, and any mod or plugin the owner installs. Woven holds the host identity key, the per-launch IPC secrets, the server's backups and the Steam credentials, so a game process must not run as Woven's account. [ADR 0003](0003-persistent-game-processes.md) fixes how a game server outlives Woven (the shim, the systemd template unit, the named Job Object) and which accounts and privileges that needs. This ADR records what the game account can and cannot reach, and the trade-offs taken where the plan and the OS disagree.

Owner decisions this rests on:

- "hosts are single owner (no mutual-distrust isolation between users on one host in v1)"
- One dedicated low-privilege account per host for game processes, `gameweaver-game`; per-server isolation is a later change
- SteamCMD runs as `gameweaver-steam`, never as the game account or Woven (ADR 0003)
- Woven service defaults: "accept SYSTEM in the identity key ACL, no `ConfigurationDirectory=` (the installer creates /etc/gameweaver-woven as root), Linux servers_root /srv/gameweaver-woven/servers and backups_root /var/lib/gameweaver-woven/backups"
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
| Task as the game account | not supported (see Deviations) | same job, `CreateProcessAsUserW` with that account's token |
| Task as `gameweaver-steam` (SteamCMD) | a connection to `gw-steam.socket`; systemd starts one `gw-steam@.service` instance as `gameweaver-steam` (see SteamCMD on Linux) | as the game account task, with a `gameweaver-steam` token |

On Windows a launch as another account sets an empty desktop name (`lpDesktop = ""`). With a null name the child asks for Woven's own window station, which the game account cannot open, and any game that loads `user32.dll` fails to start with `0xC0000142`; with an empty name, and no window station handle in the inherited list, Windows connects the process to the window station of the game's own logon session and creates it on first use. ADR 0003's spike game did not load `user32.dll`; no automated test covers it (manual check: start a `powershell.exe` child of the game).

### Ownership

An unprivileged Woven cannot `chown` to another account, so no file changes owner. Instead, every server directory grants both accounts read and write:

- **Linux**: `servers_root` is owned by `gameweaver-woven`, group `gameweaver-game`, mode 2750, so the game account can enter it but not add, rename or remove server directories. Server directories are owned by `gameweaver-woven`, group `gameweaver-game`, mode 2770 (set-group-id), with the default ACL `u::rwx g::rwx o::---` and mask `rwx`; when `gameweaver-steam` exists, the default and access ACLs also hold `u:gameweaver-steam:rwx`, so SteamCMD can write every server directory. The game unit has `UMask=0007`. Woven holds `gameweaver-game` as a supplementary group, so it reads and writes the game's files through the group, and the game reads and writes Woven's through the group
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

### SteamCMD on Linux

Woven cannot switch accounts, and a polkit `start` grant gives it no stdin or stdout of the unit it starts, which Steam Guard prompts and progress need. SteamCMD therefore runs through a socket-activated template:

- `gw-steam.socket` listens on `/run/gameweaver-steam/task.sock` (owner `gameweaver-woven`, mode 0600) with `Accept=yes`; systemd starts one `gw-steam@.service` instance per connection, as `gameweaver-steam`, with the connection as the instance's stdin and stdout
- The instance runs `gw-woven steam-task` (`steamcmd/relay.rs`). It reads one JSON request (`SteamTaskRequest`, at most 4 KiB): the login home name (`anonymous` or a Steam account id), the runscript file name and the install directory. It never takes a program, arguments or environment from Woven; it runs `<home>/steamcmd.sh +runscript <file>` with an empty environment plus `HOME`, `PATH` and `LANG`, in its own process group
- After the request the connection carries Woven's stdin bytes (Steam Guard codes) one way and frames the other: `[type u8][length u32 BE][payload]`, type 1 output, 2 exit (code and signal), 3 failure text. Frames are at most 64 KiB
- Closing the connection kills the process group, so SteamCMD never outlives the Woven command; the unit also has `RuntimeMaxSec=6h`
- Before the exit frame the relay gives the files SteamCMD created in the install directory group read and write (`gameweaver-game`) and clears access for others, without following links and without changing directories (`RestrictSUIDSGID` forbids changing set-group-id directories)

The layout comes from `packaging/linux/tmpfiles.d/gameweaver-steam.conf`:

| Path | Owner | Mode | Purpose |
| --- | --- | --- | --- |
| `/var/lib/gameweaver-steam` | `gameweaver-steam` | 0711 | traversable, not listable |
| `/var/lib/gameweaver-steam/<login>` | `gameweaver-steam` | 0700 | per-login home: SteamCMD, its config and cached Steam login tokens |
| `/var/lib/gameweaver-steam/client` | `gameweaver-steam` | 0755 | copies of Valve's `steamclient.so`, made by the relay after a run; Woven copies them into the servers that need them |
| `/var/lib/gameweaver-steam/runscripts` | `gameweaver-woven:gameweaver-steam` | 2750 | Woven writes each runscript 0640 and deletes it after the run |
| `/var/lib/gameweaver-steam/steamcmd` | `gameweaver-woven:gameweaver-steam` | 2750 | the SteamCMD archive Woven downloads and pins by SHA-256; the relay unpacks it into a new home |

`gameweaver-woven.service` gains `ReadWritePaths=` for the two Woven-written directories only. Woven's umask is 0077, so it sets 0640 on the runscript and archive explicitly. The runscript holds the Steam password, so the game account has no access to any of these paths, and `gw-steam@.service` makes Woven's state and config inaccessible.

### SteamCMD on Windows

`run_task(spec, RunAs::Steam)` logs on `gameweaver-steam` (`LogonUserW`, batch) whatever the isolation mode and runs SteamCMD in a task job with `KILL_ON_JOB_CLOSE`, with stdin and stdout piped to Woven. `prepare_steam_layout` (run elevated after `prepare_layout`) creates `<Woven>\steam` for the per-login homes (Woven and the Steam account modify), `state\steam-runscripts` (Woven modify, the Steam account read) and `state\steamcmd` (Woven only; Woven unpacks the archive into each home), and adds an inherit-only Modify entry for the Steam account below `servers_root`.

## Isolation properties and evidence

| Property | Linux | Windows |
| --- | --- | --- |
| Game runs as the game account | `User=` in the template; ADR 0003 "Shim launched as the game account"; manual check `ps -o user` | ADR 0003 W5; manual check reads the shim's token owner |
| Game outlives Woven stop, crash and update | ADR 0003 L1 (no `Requires=`, `BindsTo=` or `PartOf=`; template test) | ADR 0003 W5, W6 (no `KILL_ON_JOB_CLOSE`; `server_jobs_keep_running_when_closed_and_task_jobs_do_not`); manual check closes Woven's handles and finds the shim alive |
| Game cannot read Woven state or the identity key | `InaccessiblePaths=` and the 0700 state dir; manual check `cat .../identity/client.key` fails | state dir DACL has no game entry (`layout_dacls_keep_the_game_account_out_of_private_trees`); manual check |
| Game cannot read backups, SteamCMD homes or runscripts | `InaccessiblePaths=`, modes 0700 and 0750 without the game group; ADR 0003 L5; manual check `sudo -u gameweaver-game` | backups DACL without the game entry; ADR 0003 W10; manual check |
| Memory limit kills the game | `MemoryMax=` (cgroup v2); manual check with a drop-in and an allocating process | job memory limit; `job_memory_limits_stop_a_hog` (CI) and manual check |
| Process and CPU limits | `TasksMax=`, `CPUQuota=` from the template and drop-ins | job active-process limit and hard CPU cap, read back in `server_jobs_keep_running_when_closed_and_task_jobs_do_not` |
| Woven can only start, stop and kill its game units | polkit rule; `the_polkit_rule_decides_as_documented` evaluates it under Node; ADR 0003 L6; manual check `systemctl start` of another unit and `systemd-run` as `gameweaver-woven` fail | n/a (no service manager grant) |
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
- **Linux tasks as the game account**: Woven has no capabilities, so it cannot start a process as another account. `run_task` refuses them with `Unsupported`. Extraction into server directories runs inside Woven through `Confined`, and the directory policy gives the game account access, so no game-account task is needed
- **SteamCMD through a socket-activated unit, not polkit**: the plan suggested a second polkit-granted template. A polkit `start` grant gives Woven no stdin or stdout of the unit, and Steam Guard needs both. `gw-steam.socket` with `Accept=yes` hands the connection to the instance as its stdio, needs no polkit rule and limits Woven to running the one program the unit names
- **No traverse entry on the Woven root for the game account** (Windows): see Accounts and grants

## Unit hardening

`gw-game@.service` sets `NoNewPrivileges`, an empty `CapabilityBoundingSet=`, `RestrictSUIDSGID`, `ProtectSystem=strict` with `ReadWritePaths=/srv/gameweaver-woven/servers`, `InaccessiblePaths=` on Woven's state, Steam's home and the config dir, `ProtectHome`, `PrivateTmp`, `PrivateDevices`, `ProtectProc=invisible`, the kernel and clock protections, `RestrictNamespaces`, `RestrictRealtime`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`, `IPAddressDeny=169.254.169.254`, `MemoryMax=80%`, `OOMPolicy=continue` (the shim reports the killed game as a crash), `TasksMax=4096` and `CollectMode=inactive-or-failed` (Woven cannot call `reset-failed`). There is no CPU cap by default (`CPUQuota=`).

`systemd-analyze verify` passes for the template, an instance and `gameweaver-woven.service` on Ubuntu 24.04 (systemd 255.4-1ubuntu8.19, in a container), and `systemd-analyze security --offline=yes` rates an instance 3.1 OK; the remaining exposure is the network access and system calls games need.

Left out for game compatibility: `MemoryDenyWriteExecute=` (JIT runtimes), `SystemCallArchitectures=native` (32-bit servers), a `SystemCallFilter=` beyond the capability-gated groups `~@clock @module @mount @raw-io @reboot @swap` and `LockPersonality=` (Wine-based servers), and `RemoveIPC=` (servers share the account). A custom `servers_root` needs a drop-in adding it to `ReadWritePaths=`; Woven checks this before each start.

`gameweaver-woven.service` gains `SupplementaryGroups=gameweaver-game` and `RuntimeDirectory=gameweaver-woven` (0750, preserved across restarts so running shims keep their socket). systemd creates the runtime directory with Woven's own group; `prepare_runtime_dir` sets it to `gameweaver-game` at start, which Woven may do as a member.

`gw-steam@.service` sets the same protections except `ProtectSystem=strict` with `ReadWritePaths=/var/lib/gameweaver-steam -/srv/gameweaver-woven/servers`, `SupplementaryGroups=gameweaver-game` with `UMask=0007` (what SteamCMD writes stays usable by the game and Woven), `MemoryMax=4G`, `TasksMax=512` and `KillMode=control-group`. It leaves out `SystemCallArchitectures=native` (SteamCMD is 32-bit) and `MemoryDenyWriteExecute=`. A custom `servers_root` needs a drop-in for it too.

## Windows host shutdown

Windows gives console processes that are not services about 5 s at shutdown, which cuts a longer graceful stop short. Woven therefore accepts `SERVICE_ACCEPT_PRESHUTDOWN`, and on pre-shutdown stops every running server through its runtime before reporting `SERVICE_STOPPED`. The hook lives in `service/windows.rs` and `service/windows_ffi.rs`; the stop-all is `runtime::stop_all`.

The service account cannot change its own service configuration, so `SERVICE_CONFIG_PRESHUTDOWN_INFO` is set once by `gw-woven service install` to a fixed 180 s rather than to the longest graceful timeout of the moment; game servers get up to 160 s in total. A graceful timeout longer than that is cut short at a host shutdown and the shim's own shutdown handling takes over.

## Limitations

- The shared trust boundary above
- Linux: a custom `servers_root` outside `/srv/gameweaver-woven` needs drop-ins for both units (`ReadWritePaths=`)
- Linux: `MemoryMax=` needs cgroup v2 with the memory controller (every supported distro)
- Windows: the game account's password is stored, DPAPI-protected, on the host; anyone with Administrator rights can recover it, as they can any secret on the host
- Windows: a hardening policy that removes "Bypass traverse checking" from Everyone breaks the shim's access to its spec; the drift check does not detect it

## Checks without an automated test

Manual steps: [how to verify after a change](../security/hardening-report.md#how-to-verify-after-a-change).

- SteamCMD as `gameweaver-steam` through `gw-steam.socket` on Ubuntu 24.04 with a real download, and the game account refused on the Steam paths; on Windows 11, `prepare_steam_layout` and a SteamCMD run as `gameweaver-steam`
- The root and Administrator behavior of each row above on an installed host
- A real Windows host shutdown with a long graceful timeout
- Uninstall stopping every `gw-game@*` unit, or every per-server job on Windows, only when the owner asks to remove servers. Otherwise running servers are left running across a Woven removal and reinstall and re-attach afterward (follows from the survival rows)
