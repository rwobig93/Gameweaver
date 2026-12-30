# Hardening report

Audience: developers, reviewers and the owner. This page records the OS-level hardening of the Linux units, what was measured with `systemd-analyze security`, which directives were tightened and why the rest stay, and which checks need a real host

Reviewed on 2026-12-21 for v1.0.0. Re-run the scores below when a unit under `packaging/systemd/` changes and update the table in the same merge request.

## Method

- `systemd-analyze security --offline=yes <unit file>` ([`--offline=`](https://man7.org/linux/man-pages/man1/systemd-analyze.1.html) reviews unit files without a running service manager; added in systemd 250)
- systemd 255.4 (Ubuntu 24.04 container); template units are scored as an instance (`gw-game@x.service`)
- Levels: SAFE below 1.0, OK below 5.0, MEDIUM below 8.0, EXPOSED below 10.0, UNSAFE from 10.0; lower is better

```sh
docker run --rm -v "$PWD/packaging/systemd:/u:ro" ubuntu:24.04 bash -c '
  apt-get update -qq && apt-get install -y -qq systemd >/dev/null
  mkdir /t && cp /u/* /t/ && cd /t && chmod 644 *
  mv gw-game@.service gw-game@x.service; mv gw-steam@.service gw-steam@x.service
  mv gameweaver-update@.service gameweaver-update@server.service
  for u in *.service; do systemd-analyze security --offline=yes --no-pager /t/$u | tail -n 1; done'
```

## Scores

| Unit | Before | After | Level after |
| --- | --- | --- | --- |
| `gameweaver-server.service` | 1.5 | 1.5 | OK |
| `gameweaver-woven.service` | 1.6 | 1.9 | OK |
| `gw-game@.service` | 3.1 | 2.0 | OK |
| `gw-steam@.service` | 3.1 | 2.0 | OK |
| `gameweaver-update@.service` | 8.9 EXPOSED | 4.9 | OK |

`gw-steam.socket` is a socket unit and not scored. Every unit scores OK; no unit needs a recorded exception to the "OK or better" goal.

## What changed

| Unit | Directives added | Why they cannot break the unit |
| --- | --- | --- |
| `gameweaver-update@.service` | `CapabilityBoundingSet=CAP_CHOWN CAP_DAC_OVERRIDE CAP_FSETID CAP_FOWNER CAP_KILL CAP_SETGID CAP_SETUID CAP_SETPCAP CAP_SETFCAP CAP_SYS_CHROOT CAP_AUDIT_WRITE`, `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`, `ProtectControlGroups`, `ProtectClock`, `ProtectHostname`, `PrivateDevices`, `RestrictRealtime`, `LockPersonality`, `SystemCallArchitectures=native`, `RestrictAddressFamilies=AF_UNIX AF_NETLINK`, `IPAddressDeny=any` | The helper only reads its spool, replaces files, runs `dpkg -i` or `rpm -U` with a fixed argument list and calls `systemctl` over D-Bus; it has no network code (`crates/gw-update-helper/src/platform.rs`, `launch.rs`). The package scripts (`packaging/nfpm/scripts/`) use `useradd`, `usermod`, `chown`, `chmod`, `systemd-tmpfiles`, `systemctl` and `rpm --import`. The deb and rpm package tests pass in containers started with `--cap-drop MKNOD --cap-drop NET_RAW --cap-drop NET_BIND_SERVICE`, which leaves exactly the bounding set (the rest of Docker's default capabilities) and lacks `SYS_ADMIN`, `SYS_PTRACE`, `SYS_MODULE`, `NET_ADMIN`, `SYS_TIME` and every other capability left out |
| `gw-game@.service`, `gw-steam@.service` | `SystemCallFilter=~@clock @module @mount @raw-io @reboot @swap`, `SystemCallErrorNumber=EPERM` | Each of these call groups needs a capability the units do not have (empty bounding set) or a namespace that `RestrictNamespaces=yes` blocks, so the calls already failed with `EPERM`; the filter returns the same error. Groups games and Wine use stay open: `@privileged`, `@resources`, `@debug`, `@cpu-emulation` (`modify_ldt`) and `@obsolete` |

## What stays, and why

| Unit | Finding left | Reason |
| --- | --- | --- |
| Server, Woven | `ProtectProc=`, `ProcSubset=` | The server's self-update pre-checks and diagnostics read `/proc`; Woven reports host `/proc` files and the game processes it does not own |
| Server, Woven | `PrivateUsers=` | Breaks the system D-Bus credentials used for `systemctl start gameweaver-update@...` (server) and for managing `gw-game@` units (Woven) |
| Server, Woven | `SystemCallFilter=~@resources` | `@system-service` includes it; backups lower their own CPU and IO priority (`ioprio_set`) |
| Woven | `RestrictSUIDSGID=` | It refuses the set-group-id server directories (mode 2770) that keep game files in the group `gameweaver-game`; with it no game server can be installed |
| Woven | `SystemCallFilter=~@chown` (part of `~@privileged`) | Woven gives its runtime directory and the server files to the group `gameweaver-game`; without `CAP_CHOWN` it can only choose among its own groups |
| All network units | `RestrictAddressFamilies=~AF_(INET\|INET6)`, `PrivateNetwork=`, `IPAddressDeny=` (beyond the metadata address), `PrivateUsers=`, `RootDirectory=` | The services and game servers listen and connect; no root image is shipped |
| Woven | `SupplementaryGroups=` | The shared group `gameweaver-game` for server files and the IPC socket (ADR 0002) |
| Game, SteamCMD | `RemoveIPC=`, `MemoryDenyWriteExecute=`, `SystemCallArchitectures=`, `LockPersonality=` (game), the wider syscall filter | JIT runtimes, 32-bit servers and SteamCMD, Wine-based servers, and servers sharing one account (ADR 0002) |
| Game, SteamCMD | `UMask=0007` flagged as group-writable | Files stay writable by Woven and the other servers through the shared group; this is the per-host trust boundary |
| Helper | `ProtectSystem=`, `ProtectProc=`, `ProcSubset=`, `RestrictSUIDSGID=`, `RestrictNamespaces=`, `MemoryDenyWriteExecute=`, `SystemCallFilter=`, `User=` | It replaces binaries and config under `/usr`, `/opt` and `/etc`; the packages create setgid directories; rpm and package scripts are not audited for namespace or syscall use; it must be root to install packages |

## Automated tests

- `gw-woven/tests/it/lifecycle_security_packaging.rs` `the_game_and_steam_units_bound_resources_and_never_dump_core` (`MemoryMax`, `TasksMax`, `LimitNOFILE`, `LimitCORE=0`, `OOMPolicy`, `CPUQuota`, `UMask`), `the_woven_unit_allows_the_calls_that_share_files_with_the_game_account` (`@chown` allowed, no `RestrictSUIDSGID=`), `the_service_units_hold_no_capability_and_dump_no_core` (empty capability bounding set, `NoNewPrivileges`, `LimitCORE=0`, `UMask=0077` of the server and Woven), `the_game_and_steam_syscall_filters_deny_only_capability_gated_groups`, and the existing account, path and polkit rule tests
- `gw-update-helper/tests/it/packaging.rs` `the_unit_is_confined_to_what_the_helper_and_package_scripts_need` (bounding set, no network, kernel protections) and the polkit rule tests
- `gw-woven/tests/it/static_guards.rs` limits process creation in Woven, the shim, `gw-server` and `gw-update-helper` to listed launchers and keeps `gw-verify` out of the server and the helper
- `scripts/ci/test-nfpm-packages.sh` (pipeline jobs `test:nfpm-*`) installs, upgrades, removes and purges the packages as root, and checks the modes of the binaries, configs and directories (not writable by the service accounts)
- `container:config-scan` runs `trivy config packaging/docker`; `packaging/docker/compose.example.yaml` sets `user: 65532:65532`, `read_only: true`, `cap_drop: ALL` and `no-new-privileges` on both services

## Coverage by area

| Area | Automated coverage |
| --- | --- |
| 1. Scores of the server, Woven and game units, `LimitCORE`, `UMask`, capability bounding set | Directives asserted by the tests above; the scores are measured with the [method](#method), no automated test |
| 2. polkit rules: only `gameweaver-woven` manages `gw-game@<uuid>.service` with `start`, `stop` and `kill`, no transient units; only `gameweaver` starts `gameweaver-update@server.service` and `gameweaver-woven` starts `gameweaver-update@woven.service` | Rule text and the unit-name pattern are tested (`lifecycle_security_packaging.rs`, `gw-update-helper/tests/it/packaging.rs`); no automated test of the real denials |
| 3. Linux game isolation (reads, metadata address, `MemoryMax` and `TasksMax` enforcement, writes outside `servers_root`, `fs.protected_hardlinks`) | Unit directives tested; no automated test of the enforcement. Woven warns at start when `fs.protected_hardlinks` or `fs.protected_symlinks` is 0 (`runtime/isolation_linux.rs`); no automated test of the sysctl value per distro |
| 4. Binary directories not writable by the service accounts | Modes asserted by `test-nfpm-packages.sh` (root-owned `755`); no automated test of `test -w` as each account |
| 5. Windows services, privileges, ACLs, helper DACLs, game token, Job Object limits, hard links | No automated test of an installed host |
| 6. Runtime IPC ACLs and game continuity across a Woven restart | No automated test of an installed host |
| 7. Docker | `compose.example.yaml` read statically and `trivy config` in `container:config-scan`; no automated `docker inspect` of a running stack |

## How to verify after a change

These need root on a systemd host, an elevated Windows session or a running stack. Run the ones a change touches, on a host without Gameweaver installed before the test, and put the result in the merge request.

Linux (Ubuntu 24.04 and Rocky 10 or Fedora, installed from the deb or rpm packages):

- Scores on the installed host: `systemd-analyze security gameweaver-server.service gameweaver-woven.service gameweaver-update@server.service` and, with a server running, `gw-game@<uuid>.service`; expect scores at or below the table above
- A real update and rollback through the helper: the helper must stop and start the component, run `dpkg` or `rpm`, and create accounts. Repeat it after a change to the helper unit
- The rpm package manager test on Rocky 10: build the 1.2.0, 1.3.0 and helper packages from `crates/gw-update-helper/tests/fixtures/rpm/gameweaver-server.spec` (commands in its header), then run `sudo GW_REAL_PKG_KIND=rpm GW_REAL_PKG_OLD=<old> GW_REAL_PKG_NEW=<new> GW_REAL_PKG_HELPER=<helper> cargo test -p gw-update-helper --lib real_package_manager -- --ignored`
- A game server on the installed Woven: the log shows no "no game server runtime" at start, and a server installs, starts and stops
- polkit denial: as `gameweaver-woven`, `systemctl start gw-game@<uuid>.service` works, `systemctl start ssh.service`, `systemctl restart gw-game@<uuid>.service` and `systemd-run --unit=x true` are refused; `gameweaver` starts only `gameweaver-update@server.service`, `gameweaver-woven` only `gameweaver-update@woven.service` ([ADR 0004](../adr/0004-privileged-update-helper.md), [ADR 0003](../adr/0003-persistent-game-processes.md))
- Game user: cannot read the Woven identity, the server data directory, `backups_root`, the SteamCMD directories or runscripts, cannot reach `169.254.169.254`, is stopped at its `MemoryMax` and `TasksMax`, cannot write outside `servers_root`; writing another server's directory is expected (per-host trust boundary)
- `sysctl fs.protected_hardlinks fs.protected_symlinks` is 1 on each supported distro, and Woven shows its host warning when set to 0
- `sudo -u <account> test -w <dir>` fails for `gameweaver`, `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam` on `/opt/gameweaver/bin`, `/opt/gameweaver/libexec`, `/usr/bin/gw-*` and `/usr/libexec/gameweaver`

Windows 11 (elevated):

- The services run as virtual accounts (`sc.exe qc`, `sc.exe qprivs`), with the privileges ADR 0003 lists and no more
- `icacls` of `%ProgramData%\Gameweaver` and of `%ProgramFiles%\Gameweaver` (not writable by the virtual accounts); `sc.exe sdshow` of the helper services (start only for their component's service SID)
- Game process token, Job Object limits, no read access to the Woven key file, `backups_root` and the SteamCMD directories; a game-user hard link to a Woven-only file is refused by untrusted reads
- A game server stays running, and Woven re-attaches to it, across a Woven restart

Docker: `docker inspect` of a stack from `compose.example.yaml` shows `ReadonlyRootfs`, `CapDrop ALL`, `no-new-privileges` and user `65532:65532`.
