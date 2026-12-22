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
| `gameweaver-woven.service` | 1.6 | 1.6 | OK |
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
| All network units | `RestrictAddressFamilies=~AF_(INET\|INET6)`, `PrivateNetwork=`, `IPAddressDeny=` (beyond the metadata address), `PrivateUsers=`, `RootDirectory=` | The services and game servers listen and connect; no root image is shipped |
| Woven | `SupplementaryGroups=` | The shared group `gameweaver-game` for server files and the IPC socket (ADR 0002) |
| Game, SteamCMD | `RemoveIPC=`, `MemoryDenyWriteExecute=`, `SystemCallArchitectures=`, `LockPersonality=` (game), the wider syscall filter | JIT runtimes, 32-bit servers and SteamCMD, Wine-based servers, and servers sharing one account (ADR 0002) |
| Game, SteamCMD | `UMask=0007` flagged as group-writable | Files stay writable by Woven and the other servers through the shared group; this is the per-host trust boundary |
| Helper | `ProtectSystem=`, `ProtectProc=`, `ProcSubset=`, `RestrictSUIDSGID=`, `RestrictNamespaces=`, `MemoryDenyWriteExecute=`, `SystemCallFilter=`, `User=` | It replaces binaries and config under `/usr`, `/opt` and `/etc`; the packages create setgid directories; rpm and package scripts are not audited for namespace or syscall use; it must be root to install packages |

## Automated tests

- `gw-woven/tests/it/lifecycle_security_packaging.rs` `the_game_and_steam_units_bound_resources_and_never_dump_core` (`MemoryMax`, `TasksMax`, `LimitNOFILE`, `LimitCORE=0`, `OOMPolicy`, `CPUQuota`, `UMask`), `the_service_units_hold_no_capability_and_dump_no_core` (empty capability bounding set, `NoNewPrivileges`, `LimitCORE=0`, `UMask=0077` of the server and Woven), `the_game_and_steam_syscall_filters_deny_only_capability_gated_groups`, and the existing account, path and polkit rule tests
- `gw-update-helper/tests/it/packaging.rs` `the_unit_is_confined_to_what_the_helper_and_package_scripts_need` (bounding set, no network, kernel protections) and the polkit rule tests
- `gw-woven/tests/it/static_guards.rs` limits process creation in Woven, the shim, `gw-server` and `gw-update-helper` to listed launchers and keeps `gw-verify` out of the server and the helper
- `scripts/ci/test-nfpm-packages.sh` (pipeline jobs `test:nfpm-*`) installs, upgrades, removes and purges the packages as root, and checks the modes of the binaries, configs and directories (not writable by the service accounts)
- `container:config-scan` runs `trivy config packaging/docker`; `packaging/docker/compose.example.yaml` sets `user: 65532:65532`, `read_only: true`, `cap_drop: ALL` and `no-new-privileges` on both services

## Review steps and where each stands

| Step | Status |
| --- | --- |
| 1. Scores of the server, Woven and game units, `LimitCORE`, `UMask`, capability bounding set | Measured above; asserted by the tests above |
| 2. polkit rules: only `gameweaver-woven` manages `gw-game@<uuid>.service` with `start`, `stop` and `kill`, no transient units; only `gameweaver` starts `gameweaver-update@server.service` and `gameweaver-woven` starts `gameweaver-update@woven.service` | Rule text and the unit-name pattern are tested (`lifecycle_security_packaging.rs`, `gw-update-helper/tests/it/packaging.rs`); the real denials are an owner check |
| 3. Linux game isolation (reads, metadata address, `MemoryMax` and `TasksMax` enforcement, writes outside `servers_root`, `fs.protected_hardlinks`) | Unit directives tested; the enforcement is an owner check. Woven warns at start when `fs.protected_hardlinks` or `fs.protected_symlinks` is 0 (`runtime/isolation_linux.rs`); the sysctl value per distro is an owner check |
| 4. Binary directories not writable by the service accounts | Modes asserted by `test-nfpm-packages.sh` (root-owned `755`); `test -w` as each account is an owner check |
| 5. Windows services, privileges, ACLs, helper DACLs, game token, Job Object limits, hard links | Owner checks (elevated session) |
| 6. Runtime IPC ACLs and game continuity across a Woven restart | Owner checks (`8-3` continuity scripts) |
| 7. Docker | `compose.example.yaml` read statically and `trivy config` in `container:config-scan`; `docker inspect` of a running stack is an owner check |

## Owner checks

These need root on a systemd host, an elevated Windows session or a running stack. Run them before the first release; the bullets below are the manual form, and the scripted variants used by the maintainers are listed under [Scripted variants](#scripted-variants). Record each result in the linked ADR or checklist.

Linux (Ubuntu 24.04 and Rocky 10 or Fedora, installed from the deb or rpm packages):

- Scores on the installed host: `systemd-analyze security gameweaver-server.service gameweaver-woven.service gameweaver-update@server.service` and, with a server running, `gw-game@<uuid>.service`; expect scores at or below the table above
- A real update and rollback through the helper under the new directives (owner checks 8-10 and 8-5): the helper must still stop and start the component, run `dpkg` or `rpm`, and create accounts
- polkit denial: as `gameweaver-woven`, `systemctl start gw-game@<uuid>.service` works, `systemctl start ssh.service`, `systemctl restart gw-game@<uuid>.service` and `systemd-run --unit=x true` are refused; `gameweaver` starts only `gameweaver-update@server.service`, `gameweaver-woven` only `gameweaver-update@woven.service` ([ADR 0004](../adr/0004-privileged-update-helper.md#open-checks), [ADR 0003](../adr/0003-persistent-game-processes.md))
- Game user (owner check 6-2 and 6-14): cannot read the Woven identity, the server data directory, `backups_root`, the SteamCMD directories or runscripts, cannot reach `169.254.169.254`, is stopped at its `MemoryMax` and `TasksMax`, cannot write outside `servers_root`; writing another server's directory is expected (per-host trust boundary)
- `sysctl fs.protected_hardlinks fs.protected_symlinks` is 1 on each supported distro, and Woven shows its host warning when set to 0
- `sudo -u <account> test -w <dir>` fails for `gameweaver`, `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam` on `/opt/gameweaver/bin`, `/opt/gameweaver/libexec`, `/usr/bin/gw-*` and `/usr/libexec/gameweaver`

Windows 11 (elevated, owner checks 4-4, 6-2, 6-3, 8-7, 8-10):

- The services run as virtual accounts (`sc.exe qc`, `sc.exe qprivs`), with the privileges ADR 0003 lists and no more
- `icacls` of `%ProgramData%\Gameweaver` and of `%ProgramFiles%\Gameweaver` (not writable by the virtual accounts); `sc.exe sdshow` of the helper services (start only for their component's service SID)
- Game process token, Job Object limits, no read access to the Woven key file, `backups_root` and the SteamCMD directories; a game-user hard link to a Woven-only file is refused by untrusted reads

Docker: `docker inspect` of a stack from `compose.example.yaml` shows `ReadonlyRootfs`, `CapDrop ALL`, `no-new-privileges` and user `65532:65532`.

### Scripted variants

The scripts are kept by the maintainers outside the repository (a local `owner-checks` folder, one directory per check); each prints PASS or FAIL and has a cleanup script to run afterwards, also on failure. Run them on a host without Gameweaver installed.

Ubuntu 24.04 (sudo, polkitd):

- Isolation: `bash 6-2/linux-isolation-check.sh`, then `linux-isolation-cleanup.sh`
- Update helper (also needs `dpkg-deb`): `bash 8-10/linux-update-helper-check.sh`, then `linux-update-helper-cleanup.sh`
- Deb packages, with `GW_PKG_OLD` and `GW_PKG_NEW` set to directories of packages built by `scripts/ci/package-nfpm.sh` with real binaries: `bash 8-5/linux-package-check.sh`, then `linux-package-cleanup.sh`

Rocky 10 (rpm): build the 1.2.0, 1.3.0 and helper packages from `crates/gw-update-helper/tests/fixtures/rpm/gameweaver-server.spec` (commands in its header), then run `sudo GW_REAL_PKG_KIND=rpm GW_REAL_PKG_OLD=<old> GW_REAL_PKG_NEW=<new> GW_REAL_PKG_HELPER=<helper> cargo test -p gw-update-helper --lib real_package_manager -- --ignored`

Windows 11 (elevated PowerShell, `powershell.exe -NoProfile -ExecutionPolicy Bypass -File <script>`): `4-4\woven-service-check.ps1` then `woven-service-cleanup.ps1`; `6-2\windows-isolation-check.ps1`, `6-3\windows-native-check.ps1`, `6-3\windows-native-cleanup.ps1`, `6-2\windows-isolation-cleanup.ps1` in this order; `8-10\windows-update-helper-check.ps1` then `windows-update-helper-cleanup.ps1`

After the update helper unit gained capability, network and kernel-interface restrictions, repeat a real update and rollback (the update helper and package checks) before release.
