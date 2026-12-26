# ADR 0003: Game processes that survive Woven restarts and updates

Audience: developers and maintainers

- Status: accepted - every row of the pass/fail table passes on Linux (Debian 13, Rocky 10) and Windows 11 x64; the best-effort checks (arm64 Windows, SELinux enforcing) are listed under [Open checks](#open-checks)
- Date: 2026-12-17
- Scope: Woven (`gw-woven`), the per-server shim `gw-shim`, the Linux and Windows packages and installers, the update helper

## Context

Game servers must keep running when Woven stops, restarts, crashes or updates itself, from v1.0.0. Killing servers on a Woven update disconnects players. The earlier design made game processes children of Woven (a process group and `killpg` on Linux, a Job Object with `KILL_ON_JOB_CLOSE` on Windows). Children in Woven's cgroup or job die with Woven, so that design is replaced.

Constraints:

- Game processes run as a dedicated low-privilege account (`gameweaver-game`), separate from Woven's account
- Hosts are single owner: all servers on a host share one trust boundary with the host owner
- SteamCMD must not run as the game account
- Service accounts cannot write the installed binaries, so updates go through a privileged helper started through a narrow grant
- A restarted Woven must re-attach to running servers: state, console, stop and kill

## Decision

A small per-server supervisor, `gw-shim`, sits between Woven and each game. The OS service manager, not Woven, owns the shim, so Woven's lifetime never reaches the game.

The shim:

- holds the game's stdin, stdout and stderr, so a Woven exit never closes the game's stdin or breaks its stdout
- writes a sequence-numbered console log in the server dir
- forwards the graceful stop spec and records the exit status in `last-exit.json`
- dials Woven's local IPC endpoint and re-dials with backoff (50 ms doubling to a 500 ms cap) while Woven is down
- on re-attach, replays every console line after the last sequence number Woven stored

### Linux: systemd template unit started over D-Bus under a polkit rule

- The package installs `gw-game@.service`. The unit file fixes `User=gameweaver-game`, the hardening and the limits. `ExecStart` runs `gw-shim --server %i`. The unit has no `Requires=`, `BindsTo=` or `PartOf=` on Woven
- `KillMode=mixed`: on stop, SIGTERM goes only to the shim, which runs the game's stop spec; after `TimeoutStopSec` systemd sends SIGKILL to everything left in the cgroup. If the shim dies, systemd kills the rest of the cgroup
- The per-launch IPC secret reaches the shim through `LoadCredential=ipc-secret:/var/lib/gameweaver-woven/launch/%i.secret`. Woven writes the file (0600, owned by Woven); systemd reads it as root and exposes it in the unit's credentials dir
- Woven (`gameweaver-woven`, supplementary group `gameweaver-game`) calls `StartUnit`, `StopUnit` and `KillUnit` on the system bus with zbus. The polkit rule allows exactly those three verbs, only for unit names matching `gw-game@<uuid>.service`, only for `gameweaver-woven`, and denies transient units:

```javascript
polkit.addRule(function(action, subject) {
    if (action.id !== "org.freedesktop.systemd1.manage-units" || subject.user !== "gameweaver-woven") {
        return polkit.Result.NOT_HANDLED;
    }
    // StartTransientUnit sends the same unit and verb details as StartUnit; only the message differs.
    var message = action.lookup("polkit.message") || "";
    if (message.indexOf("transient") >= 0) {
        return polkit.Result.NO;
    }
    var unit = action.lookup("unit");
    var verb = action.lookup("verb");
    var re = /^gw-game@[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\.service$/;
    if (unit && re.test(unit) && ["start", "stop", "kill"].indexOf(verb) >= 0) {
        return polkit.Result.YES;
    }
    return polkit.Result.NOT_HANDLED;
});
```

### Windows: named per-server Job Object, shim as the game user, nested kill job

Woven runs as a Windows service under the virtual account `NT SERVICE\GameweaverWoven`. The mechanism below passes every row as a service, with the shim running as a second local account (see [Pass/fail table](#passfail-table)).

1. Woven creates a named per-server Job Object `Global\gameweaver-<server_id>` with the limits and without `KILL_ON_JOB_CLOSE`. The service process is not itself in a job under SCM (`IsProcessInJob` is false), so no breakaway is needed in the service case
2. Woven launches `gw-shim.exe` as `gameweaver-game` with `CreateProcessAsUserW`, using a token from `LogonUserW` (`LOGON32_LOGON_BATCH`). Flags: `CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT`, plus `CREATE_BREAKAWAY_FROM_JOB` only when Woven is in a job that allows breakaway
3. `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` limits inheritance to two handles: the read end of a pipe carrying the per-launch secret, and a duplicate of the job handle with only `JOB_OBJECT_QUERY`
4. Woven assigns the shim to the job and writes the identity record. Only then does it call `ResumeThread`
5. The shim clears the inherit flag on its job handle and keeps it open for its lifetime. A named job loses its name when the last handle closes, even while processes remain in it, so without this handle a restarted Woven cannot reopen the job by name
6. The shim puts itself in a nested job with `KILL_ON_JOB_CLOSE`, then starts the game with `CREATE_NEW_PROCESS_GROUP`. When the shim dies, the nested job closes and kills the game tree; Woven's exit closes neither job
7. Graceful stop: the shim calls `GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, <game pid>)`, which reaches the game's process group

### IPC and authentication

The shim dials Woven, never the other way round.

| | Linux | Windows |
| --- | --- | --- |
| Endpoint | Unix socket `/run/gameweaver-woven/runtime.sock`; dir owned by Woven, group `gameweaver-game`, mode 0750 (`RuntimeDirectoryPreserve=yes`); socket 0660 | Named pipe created with `FILE_FLAG_FIRST_PIPE_INSTANCE` on the first instance; DACL: SYSTEM and Woven's service SID full, `gameweaver-game` `0x00100083` (read, write, synchronize). `GENERIC_WRITE` is avoided because it includes `FILE_CREATE_PIPE_INSTANCE` |
| Peer check | `SO_PEERCRED` pid, then systemd `GetUnitByPID`: the unit must be `gw-game@<server_id>.service` and the pid must equal its `MainPID` | `GetNamedPipeClientProcessId`, then the pid must equal the recorded shim pid and its creation time must equal the recorded `shim_created_at` |
| Mutual proof | HMAC-SHA256 challenge with the per-launch secret, domain-separated (`woven|server|nonce_s|nonce_w` and `shim|server|nonce_w|nonce_s`). The shim checks Woven's proof first, so a squatter learns nothing | Same |
| Squatting while Woven is down | Not possible: the runtime dir belongs to Woven | The shim rejects a squatter's proof. Woven refuses to serve when the first-instance create fails, so a squatter is detected rather than raced |

Shim output and IPC messages are untrusted. The shim runs as the game user, in the same trust zone as mods.

### Identity record

Woven creates `server_runtime` with these columns:

| Column | Type | Linux | Windows |
| --- | --- | --- | --- |
| `server_id` | UUID, primary key | yes | yes |
| `launch_id` | UUID, new per launch | yes | yes |
| `runtime_kind` | `systemd` or `windows_job` | `systemd` | `windows_job` |
| `unit_name` | text, null on Windows | `gw-game@<server_id>.service` | null |
| `invocation_id` | 32 hex chars, null on Windows | unit `InvocationID` | null |
| `main_pid` | integer, null on Windows | unit `MainPID` (the shim) | null |
| `shim_pid` | integer, null on Linux | null | shim pid |
| `shim_created_at` | integer (FILETIME, 100 ns since 1601), null on Linux | null | shim creation time from `GetProcessTimes` |
| `job_name` | text, null on Linux | null | `Global\gameweaver-<server_id>` |
| `ipc_secret` | sealed blob | yes | yes |
| `console_seq` | integer, last stored console sequence | yes | yes |
| `launched_at` | timestamp | yes | yes |

The record is written before the shim can dial:

- Windows: before `ResumeThread`
- Linux: before `StartUnit`, with `invocation_id` and `main_pid` filled in once the unit is active

In the spike, the Linux record was written after the unit became active, so the first dial was rejected with "unknown server" and succeeded 70 ms later on retry.

Re-attach after a Woven restart:

- Linux: `GetUnit` returns the unit; `ActiveState`, `InvocationID` and `MainPID` must match the record
- Windows: `OpenJobObjectW(job_name)` must succeed; `QueryInformationJobObject` must list `shim_pid`; the shim's creation time must equal `shim_created_at`

A mismatch means the server stopped while Woven was down, and the desired-state reconciler resolves it.

### Re-attach threshold

The re-attach time is measured from the Woven start command until every expected shim has attached. The pass threshold is **2000 ms on both OSes**. The native runtime tests check it.

| OS | Woven down under 1 s (10 runs) | Woven down 10 s, shim at backoff cap (3 runs) | Max |
| --- | --- | --- | --- |
| Debian 13 | 203-223 ms | 299-304 ms | 304 ms |
| Rocky 10 | 204-210 ms | 277-306 ms | 306 ms |
| Windows 11 (unelevated) | 168-175 ms | 312-339 ms | 339 ms |
| Windows 11 (service, elevated run) | 77-372 ms | 338-356 ms | 372 ms |

The threshold is 2000 ms because:

- the worst case measured on any OS was 372 ms (run 1 of the repeated restarts)
- the 500 ms shim backoff cap can add up to 500 ms after Woven starts listening, so the practical worst case is about 900 ms
- the remaining margin (more than 2x the practical worst case, more than 5x the measured worst) covers slower hosts, CI runners and antivirus scans; the spike harness's own candidate of 3000 ms is not used because a threshold that loose would hide a regression in the dial backoff

One value is used for both OSes so the runtime tests have a single constant.

## Pass/fail table

Linux ran in privileged systemd containers. Windows ran twice on the developer machine (Windows 11 x64, build 26300, Windows PowerShell 5.1): once without elevation (Woven a plain process, shim as the same user) and once elevated, with Woven as a real service under `NT SERVICE\GwSpikeWoven` (the spike's name for the service) and the shim as a separate local account `gwspike-game`. The Windows column cites the elevated run (W5 to W10); the unelevated run (W1 to W4) is supporting evidence. Containers do not enforce SELinux, so Rocky with SELinux enforcing is unverified.

| Row | Linux (Debian 13, Rocky 10) | Windows |
| --- | --- | --- |
| Game survives Woven stop | pass ([L1](#l1-survival)) | pass, SCM service stop ([W5](#w5-elevated-launch-and-privileges), [W6](#w6-elevated-survival-and-re-attach)) |
| Game survives Woven crash (`kill -9`, process kill) | pass ([L1](#l1-survival)) | pass, service process killed, SCM restarts it ([W6](#w6-elevated-survival-and-re-attach)) |
| Game survives Woven binary replacement and restart | pass, unit file replaced and `daemon-reload` too ([L1](#l1-survival)) | pass, service repointed from `bin\v1` to `bin\v2`, `bin\v1` deleted ([W6](#w6-elevated-survival-and-re-attach)) |
| Re-attach under the measured threshold (2000 ms) | pass, max 306 ms ([L2](#l2-re-attach-and-console)) | pass, max 372 ms over 13 runs ([W6](#w6-elevated-survival-and-re-attach)) |
| Console lines written while Woven was down arrive in order | pass ([L2](#l2-re-attach-and-console)) | pass, lines 1..108, no breaks ([W6](#w6-elevated-survival-and-re-attach)) |
| IPC peer rejection (other process, other unit or squatted pipe, wrong PID) | pass ([L3](#l3-ipc-peer-rejection)) | pass: game of the same server, game of another server and a game-user process outside any job rejected; game user cannot add a pipe instance to the service-owned pipe; a forged server proof is rejected by the shim ([W7](#w7-elevated-ipc-rejection-and-squatting)) |
| Graceful stop reaches the game | pass ([L4](#l4-stop-and-shim-death)) | pass, `CTRL_BREAK` from the session 0 shim to the game as the game user ([W8](#w8-elevated-graceful-stop-and-shim-death)) |
| Game dies with its shim | pass ([L4](#l4-stop-and-shim-death)) | pass ([W8](#w8-elevated-graceful-stop-and-shim-death)) |
| Shim launched as the game account into the per-server job | pass (`User=` in the unit) | pass ([W5](#w5-elevated-launch-and-privileges)) |
| Woven's virtual account can hold the `CreateProcessAsUserW` privileges | n/a | pass: fails with error 1314 without the grants, succeeds with them ([W5](#w5-elevated-launch-and-privileges)) |
| Service process is in a job under SCM (`IsProcessInJob`) | n/a | pass: not in a job ([W5](#w5-elevated-launch-and-privileges)) |
| Helper replaced by the installer while the helper service runs | n/a | pass ([W9](#w9-elevated-update-helper)) |

Every row passes on both OSes, so the spike gate is not triggered and each OS names exactly one mechanism: the systemd template unit on Linux, the named job plus `CreateProcessAsUserW` shim on Windows. The alternatives (`CreateProcessWithLogonW`, Task Scheduler per server, transient units) were not needed.

## Privilege grants

| Account | Grant | Why | Risk |
| --- | --- | --- | --- |
| `gameweaver-woven` (Linux) | polkit `manage-units` for `start`, `stop`, `kill` on `gw-game@<uuid>.service`, non-transient | Start, stop and kill game units without root | A compromised Woven can start, stop or kill any game server on the host, all of which it can already do through its normal role; it cannot change the unit's user, command or limits |
| `gameweaver-woven` (Linux) | supplementary group `gameweaver-game` | Group-own the IPC socket dir and manage server files | Woven can read and write every server dir, as the game user can |
| `NT SERVICE\GameweaverWoven` (Windows) | `SeAssignPrimaryTokenPrivilege`, `SeIncreaseQuotaPrivilege`, granted as LSA account rights | `CreateProcessAsUserW` with a token for `gameweaver-game`. Without them the call fails with error 1314 ([W5](#w5-elevated-launch-and-privileges)) | Woven can start processes with any primary token it obtains. The unprivileged virtual account's token already holds `SeImpersonatePrivilege` and `SeCreateGlobalPrivilege`; `SeImpersonatePrivilege` is already the typical route from a service compromise to SYSTEM, so this widens an existing gap rather than opening one. A virtual account can hold both grants, so no dedicated local service user is needed. The privileges appear disabled in the token and Woven enables them before the call. |
| `NT SERVICE\GameweaverWoven` (Windows) | the `gameweaver-game` password, generated at install and DPAPI-protected in Woven state | `LogonUserW` for the game token | Woven can log on as the game user, which it controls anyway |
| `gameweaver-game` (Windows) | `SeBatchLogonRight` | `LOGON32_LOGON_BATCH` | None beyond the account itself |
| `gameweaver-game` (Windows) | `(X)` traverse on Woven's data dir, `RX` on the versioned shim dir, `Modify` on `servers_root` | Reach the shim binary and write server files without reading Woven state | The game user can write every server dir (shared trust boundary, see Limitations) |

The service SID type of the spike's Woven service was `NONE` (`sc.exe qsidtype`) and `sc.exe qprivs` listed no required privileges; ACLs and the pipe DACL were granted to the service's computed SID and worked. The game user cannot open the per-server job (`OpenJobObjectW`: Access is denied).

## SteamCMD account

**Decision: a dedicated `gameweaver-steam` account on both OSes. SteamCMD never runs as Woven's account.**

SteamCMD follows a directory link planted at `steamapps` inside `force_install_dir`:

- On Linux it created `downloading/` and `temp/` in the link target. As `gameweaver-woven`, the target was a Woven-owned directory under `/var/lib/gameweaver-woven`
- On Windows it created `downloading\`, `temp\` and `appmanifest_1007.acf` through a junction, in both the unelevated and the elevated run

Linked files were replaced, not written through, on both OSes: a symlinked `.so` on Linux and a hard-linked DLL on Windows (unelevated run) were each replaced by a fresh file. On Linux the game user could not even create a hard link to a file in a Steam home (`Permission denied`); in the elevated Windows run the game user's `mklink /H` to a file in the steam tree was also denied, while its `mklink /J` junction to a steam-owned directory succeeded (a junction needs no access to its target). Running SteamCMD as Woven would therefore let any game process redirect writes into Woven state. See [L5](#l5-steamcmd), [W4](#w4-steamcmd) and [W10](#w10-elevated-steamcmd).

Layout (Linux, proven):

- One home per Steam account: `/var/lib/gameweaver-steam/<account>`, owned by `gameweaver-steam`, mode 0700, with `HOME` set to it. Sentry and config files stay in that home
- Runscripts live in `/var/lib/gameweaver-steam/runscripts`: owned by Woven, group `gameweaver-steam`, mode 0750. They cannot live under Woven's 0700 `StateDirectory`, because `gameweaver-steam` cannot traverse it; the first run failed with "Failed to load script file" and then waited at the `Steam>` prompt, so Woven must also close SteamCMD's stdin
- `gameweaver-game` gets "Permission denied" on the homes, `config.vdf`, the runscript dir and the runscript
- File handover without `chown`: the install dir carries default ACLs for `gameweaver-steam` and `gameweaver-game` (`d:u:...:rwx`, `d:m::rwx`). SteamCMD stages files under `steamapps/downloading` inside the install dir, so the moved files keep the inherited entries, and the game user could append to them immediately (mask `rwx`, file mode 0770). No mode fix was needed
- POSIX ACLs work with default `mkfs` and mount options on ext4 (default mount options `user_xattr acl`) and xfs, on both distros. Both distro kernels set `CONFIG_EXT4_FS_POSIX_ACL=y` and `CONFIG_XFS_POSIX_ACL=y`

Layout (Windows, proven in the elevated run):

- The `gameweaver-steam` account is granted `Modify` on the SteamCMD root (one subdirectory per Steam account, for example `steam\account1`), on `force_install_dir`, and `Read` on the runscript dir inside Woven's state dir; the game user has no ACE on any of them
- The game user gets "Access is denied" reading a Steam account's `config\config.vdf` and listing the runscript dir
- File handover without `chown`: a file SteamCMD created and a file the game user created in the install dir both carry inherited ACEs `gameweaver-steam:(I)(M)` and `gameweaver-game:(I)(M)`, so no ownership change or ACL fix is needed. The inheritable ACE comes from the `(OI)(CI)M` grant on the install dir

Residual risk (both OSes): a game-planted link still redirects SteamCMD's writes to anything `gameweaver-steam` can write. On Windows that is the whole SteamCMD root, because one account runs every Steam login: a junction at `steamapps` redirected SteamCMD's `downloading\`, `temp\` and `appmanifest_*.acf` writes into `steam\canary`, a sibling of the Steam account homes. The dedicated account therefore confines redirected writes to steam-owned paths (never Woven state or the game's own files outside the install dir), but it does not separate Steam accounts from each other: a game could redirect SteamCMD into another Steam account's home or sentry dir. Per-Steam-account OS accounts would separate them but add an account and a password per Steam login, which is out of proportion for the single-owner boundary.

**Chosen mitigation** (owner decision): before every SteamCMD run Woven walks `force_install_dir` without following links and removes every planted link it finds. Reparse points (junction, symlink, mount point) on Windows and symlinks on Linux are removed as links, never through them, so their targets are untouched. A regular file with a link count above 1 (`st_nlink > 1` on Linux) has that directory entry removed, and SteamCMD downloads a fresh copy. Each removal is logged and audited with the server id and path. After the run Woven walks the tree again; a link found then fails the command and is removed the same way. `fs.protected_symlinks` and `fs.protected_hardlinks` stay enabled. The pre-run removal has a time-of-check-to-time-of-use window while SteamCMD runs: a hostile game process can plant a link after the walk. This window is an **owner-accepted residual risk** (accepted 2026-12-17) under the single-owner trust boundary (all servers on a host share one trust boundary with the host owner). Woven implements the check before every run.

**Rocky 10 cannot run SteamCMD natively.** `linux32/steamcmd` is a 32-bit ELF, and Enterprise Linux 10 ships no i686 packages: `dnf list --available glibc.i686` returns "No matching Packages", and the binary fails with "cannot execute: required file not found". Rocky/RHEL/EL is a best-effort platform (see Open checks), so Woven reports the missing-libraries error clearly and adds no container path.

## Update helper

The spike proved the grants with a stand-in helper. The production helper, its spool rules and its apply and rollback flow are in [ADR 0004](0004-privileged-update-helper.md).

### Linux (proven)

`gameweaver-update@.service` is a root oneshot that runs the helper with the component as its instance (`%i`). One polkit rule per component grants `manage-units`, verb `start`, for exactly `gameweaver-update@<component>.service` to exactly that component's account, and returns `NOT_HANDLED` for transient requests.

Evidence on both distros, run as `gameweaver` (the server account):

- Before the rules were installed, starting its helper was denied
- After installing them, `StartUnit gameweaver-update@server.service` succeeded and the helper ran as uid 0
- These were all denied: `@woven`, `@other`, `StopUnit`, `RestartUnit`, `EnqueueUnitJob`, `SetUnitProperties`, `StartTransientUnit` with the helper name and with another name, and an arbitrary root unit
- `gameweaver-woven` could start only `@woven`
- `gameweaver-game` could start neither
- The stand-in helper rejected an unknown component

### Windows (proven)

The helper is a demand-start LocalSystem service per component. The spike DACL `D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;LCRP;;;<component service SID>)` grants `SERVICE_START` (`RP` includes start) only to the component's service SID, and the stand-in helper ignored start arguments. The production DACL (full control for SYSTEM and Administrators) is in ADR 0004.

For replacement, the helper runs from `UpdateHelper\bin\<version>\`. The NSIS installer, running as SYSTEM with a private `TMP` and `TEMP`, adds `bin\<v2>\` and repoints `binPath` with `sc.exe config`. The running v1 is unaffected, the next start runs v2, and `bin\<v1>\` is deleted after v1 exits.

Evidence ([W9](#w9-elevated-update-helper)), elevated run:

- the server's service SID started the helper, and the helper ignored the extra start arguments `--evil-arg C:\Windows\Temp\x.exe`
- another service SID, a standard user and the game user got "Access is denied" opening the helper with `SERVICE_START`
- the installer (NSIS 3.11, as SYSTEM, private `TMP`) replaced the helper while it ran; v1 kept running, the next start ran v2 and `bin\v1` was deleted after exit

The scheduled-task fallback was not needed.

## Options considered

| Option | Result | Evidence |
| --- | --- | --- |
| Game as a child of Woven (process group, `KILL_ON_JOB_CLOSE` job) | Rejected: dies with Woven by design | Context |
| polkit grant for `StartTransientUnit` limited by name prefix | Rejected | On systemd 257 a transient request reaches polkit with the same `unit` and `verb=start` as `StartUnit`. systemd passes these details for transient units since v257 ([3a437f5](https://github.com/systemd/systemd/commit/3a437f52b8874a947e4dd3fea9476a847d959d92)); before that it passed none. Only `polkit.message` differs. No properties are passed. With the template file removed, a name-only rule let `gameweaver-woven` start a transient `gw-game@<uuid>.service` with `User=root` that wrote a root-owned file ([L6](#l6-polkit-transient-units-and-set-property)). With the template present, systemd refused only because the name "has a fragment file" |
| Name-and-verb rule without the transient guard | Rejected | Same escalation as above during any window where the template is missing (uninstall, package bug) |
| Grant `set-property` for runtime limits | Rejected | polkit receives verb `set-property` and no property names. When granted, `MemoryMax`, `CPUQuotaPerSecUSec`, `DeviceAllow=/dev/mem rw` and persistent drop-ins in `/etc/systemd/system.control/` (`runtime=false`) were accepted. `User`, `ExecStart`, `Environment` and `Delegate` were refused by systemd. Limits stay fixed in the unit file and its drop-ins, written by the package or the update helper |
| `KillMode=control-group` | Rejected | systemd SIGTERMs the game directly on stop, bypassing the shim's stop spec (the game logged signal 15 instead of the configured SIGINT). `mixed` keeps the stop spec and still kills the cgroup |
| Windows: rely on the job name without a shim-held handle | Rejected | The first run lost the job name as soon as Woven exited: `OpenJobObjectW(...): The system cannot find the file specified` while the shim and game were still running |
| Windows: `CREATE_BREAKAWAY_FROM_JOB` unconditionally | Rejected | Fails with "Access is denied" inside a job without `JOB_OBJECT_LIMIT_BREAKAWAY_OK`. Inside a breakaway-allowed job nested in one that is not, breakaway succeeded and the shim outlived the inner job |
| Windows: `CreateProcessWithLogonW`, Task Scheduler per server | Not evaluated | Not needed: the `CreateProcessAsUserW` candidate passed every elevated row |
| Windows: a dedicated local service user for Woven instead of the virtual account | Not needed | The virtual account held both privilege grants and launched the shim ([W5](#w5-elevated-launch-and-privileges)) |

## Limitations

- **Shared trust boundary**: all servers on a host run as `gameweaver-game` and share `servers_root`. Any server's processes can read and write other servers' files and reach other servers' shims through their game processes. The peer check and HMAC stop impersonation of another server's shim, but not file access. A game runs as the same account as its own shim, so it can read that shim's memory and IPC secret and speak for it to Woven; Woven treats everything a shim sends as untrusted input for that one server. Per-server isolation is in the backlog
- **Container evidence**: the Linux rows ran in privileged containers on the Docker Desktop kernel (6.18, cgroup v2), not on the distro kernels. Docker needed three adjustments that a real host does not:
  - `mount --make-rshared /`, because `LoadCredential=` failed under Docker's private mount propagation
  - a polkitd drop-in with `--log-level=info` to see rule logs
  - atomic rule installs (`.tmp` then `mv`), because a partial rules file raced polkit's inotify reload
- **Windows evidence scope**: one Windows 11 x64 machine (build 26300). The elevated run used a spike service with its own account names; the shipped service names, installer and account provisioning belong to the installer and service provisioning work
- **SELinux**: Rocky ran without SELinux enforcing. On an enforcing host, systemd reading the credential source file, the shim's socket connect and SteamCMD under `/var/lib` are unverified
- **polkit message dependency**: the transient guard matches systemd's untranslated `polkit.message` text, so a systemd upgrade that renames it would reopen the transient path. The package test must re-run the transient denial on every supported systemd version
- **Minimum versions**: JavaScript rules need polkit 0.106 or later, so Ubuntu 22.04 (polkit 0.105, `.pkla` only) cannot express the rule. systemd passes `unit` and `verb` details from v226 (per systemd NEWS, cited on systemd-devel; not re-checked here). Measured passing: systemd 257 with polkit 126 (Debian 13) and polkit 125 (Rocky 10). Other versions are unverified

## Upgrade and uninstall rules

- Woven updates never stop game units. The Woven unit has no dependency link to `gw-game@.service`, and a `daemon-reload` after editing the template left running instances with `NeedDaemonReload=no` and the same `InvocationID`
- Template edits apply on the next start of each server
- Shim updates: on Linux the shim binary was replaced by rename during the upgrade row and the running shim (same `MainPID`) was unaffected; packages must replace it by rename, never in place. On Windows the shim is to run from a versioned copy under Woven's state dir, so the installer never replaces a running shim (design; not exercised by the spike)
- Uninstall on Linux removes the polkit rule before the template unit. The transient guard covers the gap if the order is ever broken
- Uninstall stops every `gw-game@*` unit, or every per-server job on Windows, only when the owner asks to remove servers. Otherwise running servers are left running across a Woven removal and reinstall and re-attach afterward (follows from the survival rows; not run as an uninstall test)

## Open checks

The spike harness is deleted, so these are re-checks by the owning items rather than reruns.

Tested platforms (owner decision, 2026-12-17): "Windows on ARM, Rocky linux and all other OS's we don't have for testing are best effort, code is written but only Windows 11, Ubuntu and the Alpine docker container for the server are tested and validated". The server container is the distroless image (owner decision, 2026-12-17). Ubuntu was not part of the spike: the Linux mechanism was proven on Debian 13 and Rocky 10. Ubuntu validation happens in the Woven implementation work on the unit, polkit rule and privileges and on detached start and re-attach.

- Replacing a running Windows shim through the versioned copy under Woven's state dir: `crates/gw-shim/tests/it/shim.rs` places a new version while a game runs from the old copy and removes the old copy once that game has stopped. A full Woven update with a running game is still to be checked once the supervisor and installer use it
- The package tests re-run the transient denial on Ubuntu (a validated platform); systemd and polkit versions there are unverified by the spike
- arm64 Windows (best effort): unverified and not validated
- SELinux enforcing on Rocky 10 (best effort): unverified for the credential source file, socket connect and SteamCMD under `/var/lib`; not validated
- systemd versions before 257 and polkit versions other than 125 and 126 on other distributions (best effort): not validated
- The SteamCMD link-check time-of-check-to-time-of-use window is an owner-accepted residual risk (2026-12-17); there is nothing further to confirm

## Runtime state schema contract

Woven keeps what it needs to re-attach in `runtime.db`, a SQLite file separate from `woven.db`. An update rollback restores an older `woven.db` while game servers keep running, so `runtime.db` is never snapshotted, restored or replaced by a rollback, and an older Woven must be able to open it after a newer Woven migrated it.

- **Additive only**: migrations in `crates/gw-woven/migrations/runtime/` may create tables and indexes, add nullable or defaulted columns and insert rows. They never drop, rename, retype or rewrite. A unit test lints every shipped migration and rejects anything else
- **N-1 reader**: every release reads the runtime schema of the previous release. Code names its columns in every query and ignores columns it does not know, and the migrator tolerates applied migrations it does not embed. A new column is written by the new release only; an older release leaves it at its default
- **Replaced schema**: before 1.0.0 a release may replace the first migration of `woven.db` and `runtime.db` when its notes ask for a fresh installation. A file of an earlier release then fails to open with `StateError::Replaced` and stays unchanged, so an update rolls back to the previous Woven and the game servers keep running. The state of 0.1.0 is refused this way
- **Tests**: a `runtime.db` migrated by a newer release (extra column and table) works with the current code, and a database at the previous schema with data opens and migrates
- **Implemented columns**: the table in [Identity record](#identity-record) is kept, with these differences. The IPC secret is not a column but a row in `runtime_secrets` (sealed with the local key), named by `ipc_secret_name`; and `launched_at` is a Unix-seconds integer. The implementation adds `ports_json`, `console_log_path`, `shim_version`, `shim_protocol`, `restart_count`, `restart_window_started_at` and `last_attached_at`
- **Other tables**: `command_journal` (command id, status, attempt, result and acknowledgment; finished rows pruned after 7 days), `runtime_secrets`, `host_boot` (the boot id recorded at each Woven start) and `server_reconcile` (per server: crash restart count, start of the crash window, next allowed start, when restarts were given up)
- **Launch steps**: a server with several launch steps keeps its primary step in `server_runtime` exactly as before and every other step in the additive `server_step_runtime` (one row per server and step key, with the step's channel id, start-order index and its own identity columns). A Woven from before launch steps adopts the primary after a rollback and never reads, matches or signals the step instances (`gw-game@<id>-s<n>.service`, `Global\gameweaver-<id>-s<n>`); they keep running until a newer Woven re-attaches them or the service manager stops them. See [Woven: Launch steps](../woven-runtime.md#launch-steps)
- **Secret sealing**: AES-256-GCM, with the row's table and name as associated data, under `state/identity/local.key` (owner-only file, not DPAPI: the ACL already limits it to the service, SYSTEM and Administrators, and a plain key restores on new hardware)

Back up the whole state directory, both databases and `identity/local.key`: the secrets in either database cannot be read without the key.

## Shim shutdown and host reboot

The shim treats an operating system stop request like a graceful stop from Woven:

- **Linux**: `systemctl stop`, a host shutdown or anything else that stops the unit sends `SIGTERM` to the shim only (`KillMode=mixed`). The shim runs the server's stop spec once (the stdin command, or `SIGTERM` to the game's process group), waits up to `graceful_timeout_secs`, then kills the game's process group. A second `SIGTERM` or `SIGINT` does not run the stop spec again
- **Windows**: the shim handles console close, Ctrl+Break, Ctrl+C and system shutdown events the same way. The stop spec signal method sends `CTRL_BREAK_EVENT` to the game's process group. Logoff events are ignored because the shim runs in a service session. Windows waits only a limited time for a console process at shutdown (5 s by default for a process that is not a service, per the [HandlerRoutine](https://learn.microsoft.com/windows/console/handlerroutine) documentation) and skips the handler entirely in a process that loads `user32.dll` or `gdi32.dll`; the shim loads neither, but a longer graceful timeout is cut short. Woven, as a service, should therefore stop its servers itself during service pre-shutdown (the detached start and re-attach work); this is not yet measured on a real host shutdown. The shim must be started with a console (`CREATE_NO_WINDOW`, not `DETACHED_PROCESS`), or neither the shutdown handler nor `CTRL_BREAK_EVENT` to the game's group works
- **Exit record**: the shim writes `server_dir/.gameweaver/last-exit.json` before it reports and exits. A stop caused this way is a clean stop with `reason` `shutdown`; the other reasons are `exited` (the game ended by itself), `stop` (Woven asked for a graceful stop), `killed` (Woven asked for a kill) and `spawn_failed`. The record carries the server and launch ids, so Woven ignores a file left by an earlier launch
- **Stop timeout**: the unit's `TimeoutStopSec` must be longer than the stop spec's `graceful_timeout_secs` plus a few seconds for the shim to write the record and report, otherwise systemd kills the shim before the game has stopped. The template unit sets 90 s, and Woven refuses to start a server whose graceful timeout plus 15 s does not fit; a longer timeout needs a drop-in ([ADR 0002](0002-game-process-isolation.md#deviations-from-the-plan))

On the next Woven start the reconciler compares the host boot id with the one stored in `host_boot`. A different boot id classifies servers that ended while Woven was down as stopped by a host reboot: no crash is counted and no crash event is raised.

Nothing is held after a host reboot. The owner's answer (2026-12-18):

> "If a server's wanted state is "running" then the server should be started after a host reboot since that is the desired state of the server, if the wanted state is running the server should always be started if it isn't running (with a maximum retry to prevent constant retries due to a failure)"

So a server whose wanted state is running is started after a reboot like any other server that is not running, and the crash restart limit in `server_reconcile` stops endless retries. There is no per-server boot start flag.

## Evidence

The spike code was throwaway and has been deleted; the transcripts below are the surviving excerpts. UUIDs and pids come from the runs; the host name and machine-specific SIDs are replaced (`<host>`, `S-1-5-21-<machine>-<rid>`). `<harness>` stands for the spike's directory. Service SIDs derive from the service name and are kept. W1 to W4 are the unelevated Windows run; W5 to W10 are the elevated run (Windows PowerShell 5.1.26100, `run.ps1 -Mode Elevated`, 153 s).

### L1 survival

`linux/runtime.sh` (Debian 13; Rocky 10 identical in shape):

```text
$ ctl launch 4ab0c92f-e353-4d23-9a97-0f2881ff3097
started gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service state=active InvocationID=0f37fe363161489c8c4428ab9a3b1f5b MainPID=315 in 124ms
     CGroup: /system.slice/system-gw\x2dgame.slice/gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service
$ systemctl stop gameweaver-woven
RESULT woven-stop: PASS (same ActiveState/MainPID/InvocationID, game pid 317 alive)
player connection reply while Woven stopped: echo pid=317 still-connected-while-woven-down
$ grep -c 'stdin closed' .../console.log
0
$ kill -9 515
RESULT woven-sigkill: PASS (same ActiveState/MainPID/InvocationID, game pid 317 alive)
NRestarts=1
inode=145652 /opt/gameweaver/bin/gw-spike-woven
inode=145691 /opt/gameweaver/bin/gw-spike-woven
$ systemctl daemon-reload; systemctl restart gameweaver-woven
Description=Gameweaver Woven (spike stand-in, v2)
RESULT woven-upgrade-restart: PASS (same ActiveState/MainPID/InvocationID, game pid 317 alive)
NeedDaemonReload=no
player connection reply after upgrade: echo pid=317 still-connected-after-upgrade
```

Rocky 10: the same three results passed (MainPID 303, game pid 305).

### L2 re-attach and console

```text
run 1: reattach_complete_ms=105 restart_cmd_to_attached_ms=207
...
run 10: reattach_complete_ms=107 restart_cmd_to_attached_ms=203
long run 1: reattach_complete_ms=206 start_cmd_to_attached_ms=304
lines=103 first=1 last=103 ordered_contiguous=yes
Woven copy (103 lines) is identical to the first 103 lines of the shim log
```

Rocky 10: short runs 204-210 ms, long runs 277-306 ms, `lines=104 ... ordered_contiguous=yes`. Woven's events log recorded no gaps and no duplicate sequence numbers on either distro.

### L3 IPC peer rejection

```text
REJECT  peer pid 317 is in the right unit but is not MainPID Some(315)
REJECT  peer pid 329 is in unit gw-game@f80352cb-ee8a-4bc3-874d-2f47b5925c1a.service, expected Some("gw-game@4ab0c92f-...")
REJECT  peer pid 1116 is in unit run-p1112-i15251.service, expected Some("gw-game@4ab0c92f-e353-4d23-9a97-0f2881ff3097.service")
connect as a user outside group gameweaver-game: Permission denied
```

### L4 stop and shim death

```text
$ ctl stop f80352cb-ee8a-4bc3-874d-2f47b5925c1a
StopUnit ok
.../console.log:127  out  graceful stop: received signal 2, saving world
{"code":Some(0),"reason":"stop","at_ms":1797567152609}
$ kill -9 315        # shim of U1, game pid 317
$ kill -0 317
kill: (317) - No such process
gw-game@4ab0c92f-...service: Killing process 317 (gw-spike-game) with signal SIGKILL.
Result=signal
```

The `KillMode=control-group` contrast logged `graceful stop: received signal 15` from systemd instead of the stop spec's signal 2.

### L5 SteamCMD

`linux/steamcmd.sh` (Debian 13), with `fs.protected_symlinks = 1`:

```text
$ as gameweaver-game ln -s /var/lib/gameweaver-steam/acct1/canary .../steamtest/steamapps
$ as gameweaver-steam ... steamcmd.sh +runscript .../update.txt
Success! App '1007' fully installed.
/var/lib/gameweaver-steam/acct1/canary/downloading:
/var/lib/gameweaver-steam/acct1/canary/temp:
canary-original
-rwxr-xr-x  1 gameweaver-steam gameweaver-steam 49104528 steamclient.so      # planted symlink replaced
$ as gameweaver-woven ... (same test, Woven-owned canary)
/var/lib/gameweaver-woven/canary/downloading:
/var/lib/gameweaver-woven/canary/temp:
$ as gameweaver-game cat /var/lib/gameweaver-steam/acct1/Steam/config/config.vdf
cat: ...: Permission denied
$ as gameweaver-game cat /var/lib/gameweaver-steam/runscripts/update.txt
cat: ...: Permission denied
$ getfacl -p .../steamtest/steamclient.so      # after the first install
user:gameweaver-game:rwx
mask::rwx
```

`linux/acl.sh`, both distros: ext4 `Default mount options: user_xattr acl`, a file created under a default ACL on ext4 and on xfs shows `user:nobody:rwx`, and both distro kernel configs have `CONFIG_EXT4_FS_POSIX_ACL=y` and `CONFIG_XFS_POSIX_ACL=y` (Debian `linux-headers-6.12.122+deb13-amd64`, Rocky `kernel-devel-6.12.0-264.27.1.el10_3`).

### L6 polkit, transient units and set-property

```text
-- template gw-game@.service installed:
Call failed: Unit gw-game@dfd8ef78-...service was already loaded or has a fragment file.
-- template removed:
o "/org/freedesktop/systemd1/job/381"
-rw-r--r-- 1 root root 0 /root/gw-spike-transient-ran
-- guarded rule (template removed, then restored, then another name):
Call failed: Access denied
GWSPIKE action=org.freedesktop.systemd1.manage-units user=gameweaver-woven unit=gw-game@<uuid>.service verb=start message=Authentication is required to start transient unit '$(unit)'.
GWSPIKE action=org.freedesktop.systemd1.manage-units user=gameweaver-woven unit=gw-game@<uuid>.service verb=start message=Authentication is required to start '$(unit)'.
GWSPIKE action=org.freedesktop.systemd1.manage-units user=gameweaver-woven unit=gw-game@<uuid>.service verb=set-property message=Authentication is required to set properties on '$(unit)'.
-- without the rule:
StartUnit: org.freedesktop.DBus.Error.InteractiveAuthorizationRequired: Interactive authentication required.
-- with the rule, as gameweaver-woven: restart, reload-or-restart, reset-failed, other units and invalid names
Call failed: Interactive authentication required.
-- set-property granted (separate rule):
CPUQuotaPerSecUSec=500ms
DeviceAllow=/dev/mem rw
Call failed: Cannot set property User, or unknown property.
Call failed: Cannot set property ExecStart, or unknown property.
```

### W1 survival and re-attach

`windows/run.ps1 -Mode Unelevated` (Windows 11 Pro 10.0.26300, Woven as a plain process inside a job without breakaway):

```text
CreateProcessW as self shim pid=15176 created=134420413308908362 job=Local\gw-spike-fe4dc00c-... flags=0x8080204 woven_in_job=true
RESULT Game survives Woven stop : PASS - identity unchanged=True, game saw stdin EOF=False
RESULT Game survives Woven crash : PASS - identity unchanged=True, re-attached=True
RESULT Game survives Woven binary replacement and restart : PASS - identity unchanged=True, running from v2=True, re-attached=True
RESULT Re-attach under the measured threshold : PASS - max start_cmd_to_attached_ms=339 over 13 runs
RESULT Console lines delivered in order after re-attach : PASS - lines=95 first=1 last=95 breaks=0
```

First run, before the shim held the job handle:

```text
identity not running ...: OpenJobObjectW(Local\gw-spike-...): The system cannot find the file specified. (os error 2)
```

### W2 IPC rejection and squatting

```text
REJECT peer for fe4dc00c-...: client pid 21400 is not shim pid Some(15176)      # game of the same server
REJECT peer for fe4dc00c-...: client pid 20736 is not shim pid Some(15176)      # game of another server
REJECT peer for fe4dc00c-...: client pid 5792 is not shim pid Some(15176)       # process outside any job
[shim] pid=21176 dial rejected: server proof invalid (squatter?)
CreateNamedPipeW(\\.\pipe\gw-spike-unelevated-4520, first_instance=true) failed: Access is denied. (os error 5) - name squatted or in use; refusing to serve
RESULT Squatted pipe rejected : PASS
after squatter removed: attached b8f802c7-... t_since_start_ms=42
```

### W3 graceful stop and shim death

```text
[shim] pid=19016 nested job KILL_ON_JOB_CLOSE set=true assigned-self=true
[shim] pid=19016 stop spec: CTRL_BREAK to group 20736 ok=true
110  out  graceful stop: received console ctrl 1 (0=C,1=BREAK), saving world
last-exit.json: {"code":Some(0),"reason":"stop",...}; game 20736 gone
killed shim 15176; game 21400 is gone
RESULT Game dies with its shim : PASS - nested KILL_ON_JOB_CLOSE job closed with the shim
launch failed: CreateProcessW as self flags=0x9080204: Access is denied. (os error 5)    # breakaway, job without BREAKAWAY_OK
```

### W4 SteamCMD

`windows/steam-unelevated.ps1` (current user, junction and hard link planted inside `force_install_dir`):

```text
plant: Junction created for ...\install\steamapps <<===>> ...\canary | Hardlink created for ...\install\steamclient.dll <<===>> ...\canary\canary.txt
canary before: \canary.txt 17
canary after: \downloading 1, \temp 1, \appmanifest_1007.acf 853, \canary.txt 17
canary.txt now: canary-original
steamclient.dll after validate: length=21377688 links=...\install\steamclient.dll
RESULT SteamCMD wrote through a planted junction or hard link: True
```

### W5 elevated launch and privileges

Woven runs as the service `GwSpikeWoven` with `SERVICE_START_NAME : NT SERVICE\GwSpikeWoven` and its service SID `S-1-5-80-2793880749-3604600478-2700527801-3282788968-2198874468`. Game user `gwspike-game` has `SeBatchLogonRight` only.

```text
$ ctl whoami            # as the service, before any grant
user=NT SERVICE\GwSpikeWoven session=0 in_job=false privileges=[SeShutdownPrivilege-,SeChangeNotifyPrivilege+,SeUndockPrivilege-,SeImpersonatePrivilege+,SeCreateGlobalPrivilege+,SeIncreaseWorkingSetPrivilege-,SeTimeZonePrivilege-]
$ ctl launch df5d009d-a777-47e0-bd3e-938bc935590d
launch failed: CreateProcessAsUserW as gwspike-game flags=0x8080204: A required privilege is not held by the client. (os error 1314)
LSA rights of NT SERVICE\GwSpikeWoven after: SeAssignPrimaryTokenPrivilege,SeIncreaseQuotaPrivilege
$ ctl whoami            # after the grants
user=NT SERVICE\GwSpikeWoven session=0 in_job=false privileges=[SeAssignPrimaryTokenPrivilege-,SeIncreaseQuotaPrivilege-,SeShutdownPrivilege-,SeChangeNotifyPrivilege+,SeUndockPrivilege-,SeImpersonatePrivilege+,SeCreateGlobalPrivilege+,SeIncreaseWorkingSetPrivilege-,SeTimeZonePrivilege-]
$ ctl launch 2db370fb-d6bd-4d60-afeb-ce0149bb6010
CreateProcessAsUserW as gwspike-game shim pid=13636 created=134420427578555344 job=Global\gameweaver-spike-2db370fb-d6bd-4d60-afeb-ce0149bb6010 flags=0x8080204 woven_in_job=false desktop=None alive_after_1500ms=true exit_code=0x103 in 1544ms
INFO Service process in a job under SCM (IsProcessInJob) : in_job=false
shim owner: <host>\gwspike-game; game owner: <host>\gwspike-game
INFO Game user opens the per-server job : Err("OpenJobObjectW(Global\\gameweaver-spike-...): Access is denied. (os error 5)") | open for terminate: Access is denied. (os error 5)
RESULT Virtual account can hold SeAssignPrimaryTokenPrivilege and SeIncreaseQuotaPrivilege : PASS
RESULT Shim launched as the game user into a named per-server job : PASS
```

Flags `0x8080204` are `CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT`.

### W6 elevated survival and re-attach

```text
### Woven stop
after stop: shim 13636 alive start=2026-12-17T22:45:57.8555344-06:00; game 13876 alive start=2026-12-17T22:45:58.0522090-06:00
RESULT Game survives Woven stop : PASS - identity unchanged=True, game saw stdin EOF=False
### Woven crash (process killed)
killed Woven service process 14080; SCM failure action restarts it after 1 s
RESULT Game survives Woven crash : PASS - identity unchanged=True, re-attached=True
### Woven binary replacement and restart
Win32_Service.Change PathName for GwSpikeWoven -> "C:\Program Files\GwSpike\Woven\bin\v2\gw-spike-woven.exe" service GwSpikeWoven ...
upgrade: copied to bin\v2, repointed the service, restarted; bin\v1 deleted=True
new woven: ... woven start exe=Some("C:\\Program Files\\GwSpike\\Woven\\bin\\v2\\gw-spike-woven.exe") user=NT SERVICE\GwSpikeWoven session=0 in_job=false ...
RESULT Game survives Woven binary replacement and restart : PASS - identity unchanged=True, running from v2=True, re-attached=True
### Re-attach time over repeated restarts
run 1 : reattach_complete_ms=311 start_cmd_to_attached_ms=372
run 2 : reattach_complete_ms=34 start_cmd_to_attached_ms=83
...
run 10 : reattach_complete_ms=124 start_cmd_to_attached_ms=172
long outage run 1 : reattach_complete_ms=306 start_cmd_to_attached_ms=356
long outage run 2 : reattach_complete_ms=291 start_cmd_to_attached_ms=338
long outage run 3 : reattach_complete_ms=293 start_cmd_to_attached_ms=341
RESULT Re-attach under the measured threshold : PASS - max start_cmd_to_attached_ms=372 over 13 runs
RESULT Console lines delivered in order after re-attach : PASS - lines=108 first=1 last=108 breaks=0
woven console copy: lines=108 first=1 last=108 breaks=0; GAP/duplicate events: 0
```

The shim and game kept their pid and process creation time across all three events; the service restart after the crash came from the SCM failure action `sc.exe failure GwSpikeWoven reset= 0 actions= restart/1000`.

### W7 elevated IPC rejection and squatting

```text
process outside the server job, current user: ... impostor dial: connect failed: Access is denied. (os error 5)
process outside the server job, game user: ... impostor dial: woven answered: REJECT	client pid 15808 is not shim pid Some(13636)
event: ... REJECT peer for 2db370fb-...: client pid 13876 is not shim pid Some(13636)      # game of the same server
event: ... REJECT peer for 2db370fb-...: client pid 19056 is not shim pid Some(13636)      # game of another server
RESULT IPC peer rejection : PASS - game of same server, game of other server and outside process rejected=True
game user adds a pipe instance while Woven runs: squatter: cannot create \\.\pipe\gameweaver-woven-runtime-spike (first_instance=false): Access is denied. (os error 5)
squatter: created an instance of \\.\pipe\gameweaver-woven-runtime-spike (first_instance=true, pid 20088), waiting for a client | squatter: client pid 14788 sent: HELLO f0af8560-... | squatter: client dropped the connection after forged CHAL: The pipe has been ended. (os error 109)
shim: ... [shim] pid=14788 dial rejected: server proof invalid (squatter?)
woven start while squatted: ... CreateNamedPipeW(\\.\pipe\gameweaver-woven-runtime-spike, first_instance=true) failed: Access is denied. (os error 5) - name squatted or in use; refusing to serve
RESULT Squatted pipe rejected : PASS - game user cannot add an instance while Woven runs=True; shim refused forged proof; Woven refused to serve behind a squatter
```

The pipe DACL was `D:P(A;;GA;;;SY)(A;;GA;;;<Woven service SID>)(A;;0x00100083;;;<game user SID>)`.

### W8 elevated graceful stop and shim death

```text
$ ctl stop 210ceda5-a3d1-4156-80e7-3ac66c27ef05
game lines: 132	out	graceful stop: received console ctrl 1 (0=C,1=BREAK), saving world | 133	out	graceful stop: done
shim: ... [shim] pid=8432 nested job KILL_ON_JOB_CLOSE set=true assigned-self=true ... [shim] pid=8432 stop spec: CTRL_BREAK to group 19056 ok=true
last-exit.json: {"code":Some(0),"reason":"stop","at_ms":1797569223570}; game 19056 gone
RESULT Graceful stop reaches the game : PASS - CTRL_BREAK seen by game and exit 0 recorded
killed shim 13636; game 13876 is gone
RESULT Game dies with its shim : PASS - nested KILL_ON_JOB_CLOSE job closed with the shim
```

### W9 elevated update helper

```text
$ helper DACL :: sc.exe sdset GwSpikeUpdHelper D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;LCRP;;;S-1-5-80-2881830061-4236649473-1711568484-159197214-2011992033)
$ helper DACL readback :: sc.exe sdshow GwSpikeUpdHelper
D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;LCRP;;;S-1-5-80-2881830061-...)S:(AU;FA;...;;;WD)
GwSpikeServer : user=NT SERVICE\GwSpikeServer session=0 ... | StartServiceW(GwSpikeUpdHelper) ok with args ["--evil-arg", "C:\\Windows\\Temp\\x.exe"]
helper.log : ... helper start version=v1 exe=C:\Program Files\GwSpike\UpdateHelper\bin\v1\gw-spike-helper.exe ignored_start_args=["GwSpikeUpdHelper", "--evil-arg", "C:\\Windows\\Temp\\x.exe"]
GwSpikeOther : user=NT SERVICE\GwSpikeOther session=0 ... | OpenServiceW(GwSpikeUpdHelper, SERVICE_START) denied: Access is denied. (os error 5)
standard user: OpenServiceW(GwSpikeUpdHelper, SERVICE_START) denied: Access is denied. (os error 5)
game user: OpenServiceW(GwSpikeUpdHelper, SERVICE_START) denied: Access is denied. (os error 5)
RESULT Helper service DACL grants start only to the component's service SID : PASS
helper.log: ... pid=15220 helper start version=v1 ... | running installer ...\gw-spike-installer.exe as SYSTEM with TMP=C:\ProgramData\GwSpike\UpdateHelper\work\tmp-1797569250924 | installer finished: Ok(ExitStatus(ExitStatus(0))) | after installer: still running from ...\bin\v1\gw-spike-helper.exe, exe exists=true
installer-result.txt: sc config exit=0 TEMP=C:\ProgramData\GwSpike\UpdateHelper\work\tmp-1797569250924 nsis=v3.11-1
BINARY_PATH_NAME   : "C:\Program Files\GwSpike\UpdateHelper\bin\v2\gw-spike-helper.exe" GwSpikeUpdHelper C:\ProgramData\GwSpike\UpdateHelper\work
SERVICE_START_NAME : LocalSystem
next start: ... helper start version=v2 exe=C:\Program Files\GwSpike\UpdateHelper\bin\v2\gw-spike-helper.exe ignored_start_args=["GwSpikeUpdHelper"]
RESULT Helper replaced by the installer while the helper service runs : PASS - next start runs v2=True; bin\v1 deleted after exit=True
```

### W10 elevated SteamCMD

```text
$ icacls ... C:\ProgramData\GwSpike\steam /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F *S-1-5-21-<machine>-1007:(OI)(CI)M
$ icacls ... C:\ProgramData\GwSpike\servers\steamtest /grant *S-1-5-21-<machine>-1007:(OI)(CI)M
$ icacls ... C:\ProgramData\GwSpike\woven\state\runscripts /grant *S-1-5-21-<machine>-1007:(OI)(CI)R
$ icacls C:\ProgramData\GwSpike\servers\steamtest\steamclient.dll        # created by SteamCMD
<host>\gwspike-steam:(I)(M)
<host>\gwspike-game:(I)(M)
NT SERVICE\GwSpikeWoven:(I)(F)
BUILTIN\Administrators:(I)(F)
NT AUTHORITY\SYSTEM:(I)(F)
game user output: ... mklink /J "...\servers\steamtest\steamapps" "C:\ProgramData\GwSpike\steam\canary" | Junction created for ...\steamapps <<===>> C:\ProgramData\GwSpike\steam\canary ... mklink /H "...\steamclient.dll" "...\steam\canary\canary.txt" ... type "C:\ProgramData\GwSpike\steam\account1\config\config.vdf" ... dir "C:\ProgramData\GwSpike\woven\state\runscripts"
game user errors: Access is denied. | Access is denied. | Access is denied.
canary before: C:\ProgramData\GwSpike\steam\canary\canary.txt
canary after: ...\canary\downloading, ...\canary\temp, ...\canary\appmanifest_1007.acf, ...\canary\canary.txt
canary.txt now: canary-original
INFO SteamCMD followed a game-planted junction or hard link : True
$ icacls ...\servers\steamtest\game-handover-test.txt        # created by the game user
<host>\gwspike-steam:(I)(M)
<host>\gwspike-game:(I)(M)
RESULT Game user cannot read the SteamCMD home or runscript dir : PASS - see game user errors above
```

The three "Access is denied" lines are the game user's `mklink /H`, `type config.vdf` and `dir runscripts`. The junction creation printed "Junction created". `canary.txt` was unchanged, so the redirected writes were the new `downloading`, `temp` and `appmanifest_1007.acf` entries, written into a directory the steam account owns, which sits beside the Steam account homes in the same root.

## Versions

| Component | Version |
| --- | --- |
| Debian 13 | systemd 257.13-1~deb13u1, polkitd 126-2 (duktape) |
| Rocky Linux 10.3 | systemd 257-33.el10.rocky.0.1, polkit 125-6.el10 |
| Container host | Docker Engine 29.9.2, kernel 6.18.33.2-microsoft-standard-WSL2, cgroup v2 |
| Windows | Windows 11 Pro 10.0.26300 x64, Windows PowerShell 5.1.26100 |
| Rust | rustc 1.100.1; zbus 6.7.0, windows-sys 0.101.0, windows-service 0.8.1 |
| NSIS | 3.11 (test installer) |

## Sources

- systemd commit [3a437f5](https://github.com/systemd/systemd/commit/3a437f52b8874a947e4dd3fea9476a847d959d92) "core/dbus: pass transient unit name metadata to polkit", first in v257
- systemd-devel, [org.freedesktop.systemd1.manage-units - which unit?](https://lists.freedesktop.org/archives/systemd-devel/2019-October/043532.html) (unit and verb details since v226)
- systemd-devel, [Starting transient services securely from other service without root](https://lists.freedesktop.org/archives/systemd-devel/2022-April/047857.html)
- Launchpad, [PolicyKit 0.106 changes configuration file format](https://bugs.launchpad.net/ubuntu/+source/policykit-1/+bug/1086783)
- Red Hat, [RHEL 10 removed packages](https://docs.redhat.com/en/documentation/red_hat_enterprise_linux/10/plan-removed_packages) and Rocky forum, [Rocky Linux 10: Missing i686 or 32-bit packages](https://forums.rockylinux.org/t/rocky-linux-10-missing-i686-or-32-bit-packages/17768)
