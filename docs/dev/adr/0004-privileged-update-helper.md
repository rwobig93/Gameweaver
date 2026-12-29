# ADR 0004: Privileged update helper

Audience: developers and maintainers

- Status: accepted - the grants were proven in the ADR 0003 spike; the production helper is `crates/gw-update-helper`, and what needs root or an elevated Windows session is listed under [Not covered by automated tests](#not-covered-by-automated-tests)
- Date: 2026-12-19
- Scope: `gw-update-helper`, the `gameweaver-update@.service` unit and polkit rules, the Windows helper services, the update spool contract with the server and Woven

## Context

The server and Woven run as unprivileged service accounts (`gameweaver` and `gameweaver-woven` on Linux, `NT SERVICE\GameweaverServer` and `NT SERVICE\GameweaverWoven` on Windows). They cannot write their own binaries, run the package manager or restart themselves, but they decide when to update.

A compromised service must not be able to:

- install anything that is not a signed release newer than what is installed
- roll back to a version below the signed floor
- make the privileged side follow a link or write outside its own work dir
- start another component's helper, or any other privileged unit or service

## Decision

A separate binary, `gw-update-helper`, does every privileged step. The component starts it through a grant that names exactly one thing and passes no parameters. The helper reads the request from the component's spool, verifies everything again with its own embedded keys and trust state, applies the update, waits for health and rolls back on failure.

### Start mechanism

| OS | Mechanism | Grant |
| --- | --- | --- |
| Linux | `gameweaver-update@.service`, a root oneshot (`run --component %i`) | `60-gameweaver-update-server.rules` and `60-gameweaver-update-woven.rules`: `manage-units`, verb `start`, exactly `gameweaver-update@<component>.service`, exactly that component's account; transient-unit requests fall through (`NOT_HANDLED`) |
| Windows | `GameweaverUpdateServer` and `GameweaverUpdateWoven`, demand-start `LocalSystem` services | Service DACL `D:(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;LCRP;;;<component service SID>)`, applied with `%SystemRoot%\System32\sc.exe sdset` (argv, no shell) |

- The unit has no install section and `TimeoutStartSec=infinity`, because the helper bounds its own waits and must survive a long database restore. It sets `NoNewPrivileges`, `ProtectHome` and `PrivateTmp`, drops the capabilities the package scripts do not use, denies the network and the kernel interfaces, and scores "OK" in `systemd-analyze security` ([hardening report](../security/hardening-report.md))
- Tarball installs run `/opt/gameweaver/libexec/gw-update-helper`; the deb and rpm packages ship the unit with `ExecStart=` pointing at `/usr/libexec/gameweaver/gw-update-helper`
- The Windows service ignores its start arguments. The component service SID is `S-1-5-80-` followed by the SHA-1 of the upper-cased UTF-16LE service name, computed in `service_windows.rs`, so installing needs no account lookup
- The scheduled-task fallback was not needed: the SCM DACL mirrors the polkit rule, needs no stored credentials and SCM status is observable by installers and tests
- `gw-update-helper service install --component server|woven` creates or repoints the service and applies the DACL; `service uninstall` removes it

### Paths

| What | Linux | Windows |
| --- | --- | --- |
| Spool (read only for the helper) | `/var/lib/gameweaver/updates`, `/var/lib/gameweaver-woven/updates` | `%ProgramData%\Gameweaver\Server\updates`, `%ProgramData%\Gameweaver\Woven\updates` |
| Work dir (state, caches, attempt files, `helper.log`) | `/var/lib/gameweaver-update/<component>/`, root `0700` | `%ProgramData%\Gameweaver\UpdateHelper\<component>\`, SYSTEM and Administrators only |
| Published status | `/var/lib/gameweaver-update/status/<component>.json`, root, mode `0640`, group of the component account | `%ProgramData%\Gameweaver\UpdateHelper\status\<component>.json`, read for the component service SID only |
| Install kind | `/opt/gameweaver/install-kind` (tarball) or `/usr/lib/gameweaver/install-kind` (deb, rpm) | `%ProgramFiles%\Gameweaver\<Component>\install-kind` |

The authoritative trust state is `state.json` in the work dir. The published status is a copy for the component's pre-checks: rewriting it only misleads the component itself.

### Spool rules

The helper never writes, renames or deletes in the spool, and it reopens the spool on every poll.

- Linux: every path component is opened with `openat` from `/`. Links are followed only while every directory so far is root-owned and not group- or world-writable (so `/var/lib` on a merged-usr host still works); from the first directory anyone else controls, every component is opened with `O_NOFOLLOW`. Directories must be owned by root or the component account, and the spool itself by the component account
- Windows: every prefix is opened with `FILE_FLAG_OPEN_REPARSE_POINT` and without `FILE_SHARE_DELETE`, which pins the chain while the helper reads, and any reparse point is refused
- Files: opened through the pinned directory without following links (plus `O_NONBLOCK` on Linux, so a planted FIFO cannot block), and must be a regular file with one link, owned by the component account (Linux) or the component service SID, SYSTEM or Administrators (Windows), and at most 1 GiB
- File names in the request must be single plain names (`[A-Za-z0-9._+-]`, no leading or trailing dot)

### Request handling

1. Read `update-request.json`; a request for the other component, or one whose SHA-256 matches `last-request.json` (already handled), ends the run without changes
2. Read the install kind from the one existing `install-kind` file (no-follow, regular, one link, trusted owner, not group- or world-writable on Linux) and check it fits the compiled target. Request values never choose the kind or target
3. Record a `staged` attempt and write the `attempt.json` notes before any check, so every refusal is visible in the status
4. Apply: copy the manifest and signature into the work dir, verify (`gw_update::verify` with `Purpose::Update`), record trust, require the request's `to` to equal the manifest version, select the artifact with `artifact_for(component, kind, target)`, and stage it from the spool with `stage_reader` (size and SHA-256). Packages also stage `gameweaver-update-helper` by the manifest file name
5. Only then stop the component. `applied` is saved before the first change, so an interruption from here on resumes into the health wait or a rollback, never into "nothing changed"

### Apply and rollback per kind

| Kind | Apply | Rollback |
| --- | --- | --- |
| tarball | Extract into the work dir, swap `bin/<binary>`, `libexec/gw-shim` (Woven), `libexec/gw-update-helper` with `gw_update::swap`, replace `share/woven-bundle` (server) as a whole dir | Copy the cached files back the same way |
| zip | Swap `gw-<component>.exe` and `gw-shim.exe` (Woven), replace `woven-bundle\` (server), install the helper into `UpdateHelper\bin\<version>\` and repoint the service | Restore the cached files; the newer helper stays |
| deb, rpm | `dpkg -i` or `rpm -U` with the component package and the helper package in one call | Reinstall only the cached component package (`rpm -U --oldpackage` for rpm); the helper is never downgraded |
| nsis | Run the installer with `/S`, `TMP` and `TEMP` pointing at a fresh empty dir in the work dir, deleted afterward | Run the cached installer with `/S /ALLOWDOWNGRADE=1` |

- The previous version is cached before the first change: archives copy the live files and record a hash of the copy; packages reuse the package the last confirmed update installed or [`seed-package`](#seeding-the-installed-package) cached (`installed/` and `installed.json`), or take `previous-package` from the spool when its SHA-256 is listed in `previous-SHA256SUMS`, which must carry a valid release signature (`previous-SHA256SUMS.minisig2`), and its metadata name and version (deb, rpm) or file-name version (nsis) match. Without a cached previous package the update is refused before anything stops
- The helper has no network access (the `gw-update` `net` feature is off), so the package must already be in its cache or the component places these files in the spool. Woven never stages `previous-*` (a push from the server's bundle must not reach the internet), so Woven package installs rely on the cache; the server stages them best effort from the release server
- Bundle dirs are replaced as a whole: the new dir is written as `<dir>.gw-new`, the live dir moved aside and the new one renamed in, so a rollback restores the old bundle byte for byte
- On Windows zip, the helper removes other version dirs under `UpdateHelper\bin\` when it starts, retrying on the next start while one is in use

### Seeding the installed package

Owner decision (2026-12-20): every package install gets its rollback source at install time, so no later update needs the network. A maintainer script cannot read the package file it came from, so seeding happens in whatever installs the package with the file in hand, through `gw-update-helper seed-package` (root, or an elevated administrator on Windows):

```text
gw-update-helper seed-package --component server|woven --package <file>
                              (--sums SHA256SUMS | --bundle-manifest woven-bundle.json)
                              [--signature <file>]      default: the listing's path + .minisig2
```

1. Refused for tarball and zip installs (they cache the live files) and while an attempt is open
2. The signature of the listing must be valid for an embedded key the helper has not revoked: the release's `SHA256SUMS` (both components), or the server's `woven-bundle.json` (Woven only), which must also be for exactly the installed version and carry the `woven-<kind>-<target>` entry
3. The package is copied (at most 1 GiB) into `seed/` in the work dir and only the copy is checked: listed by SHA-256 (and size for a manifest entry), and package metadata naming the component's package at the installed version (deb, rpm) or a file name with that version ending in `.exe` (NSIS). The version is the installed binary's `version` output, the same value an apply records as `from`
4. The copy becomes `installed/installed-<version>.<deb|rpm|exe>` and `installed.json`, exactly what a confirmed update leaves, then `seed/` is removed. A state written for another install kind is saved with the new kind first, so the next run keeps the entry

Input paths come from the administrator's command line: a final link is not followed (`O_NOFOLLOW`, or `FILE_FLAG_OPEN_REPARSE_POINT` and a reparse point check), `O_NONBLOCK` keeps a FIFO from blocking, and the handle must be a regular file. File names in the cache are fixed by the helper. Who seeds:

| Install | Seeding |
| --- | --- |
| `install.sh --kind deb\|rpm`, from the server or an offline copy with `--bundle-manifest` | The script runs `seed-package --bundle-manifest` with the manifest it verified; a failure only warns and names the command |
| `install.sh --kind deb\|rpm --from-file` without a manifest, `apt install ./...`, `dnf install ./...`, hand upgrades | The administrator runs `seed-package --sums SHA256SUMS`; the postinst prints the command on a first install |
| A confirmed update or a rollback through the helper | `after_confirm` and `after_rollback` keep the installed package (unchanged) |
| NSIS installer | The setup runs the same command (`gw-update-helper.exe seed-package ... --package <setup.exe> --sums SHA256SUMS`, or `--bundle-manifest` for Woven) for itself when the signed listing is next to it or named by `/SEEDSUMS=` or `/SEEDMANIFEST=`; a failure only warns. A setup started by the helper skips it. Cache: `%ProgramData%\Gameweaver\UpdateHelper\<component>\installed\` |

Without a cache entry for the installed version and without `previous-*` in the spool, an apply is refused before anything stops with a message that names the `seed-package` command. Develop snapshots have no signed `SHA256SUMS`, so their packages cannot be seeded and package updates of a snapshot host are refused.

### Health and database restore

- After apply the helper starts the component and waits for `health.json` with the new version and a `confirmed_at` after the start. The default timeout is 120 s for the server and 360 s for Woven; the request may set `health_timeout_secs` (clamped to 30-1800 s) and `run --health-timeout-secs` overrides both
- On timeout, a component that stopped, or a failed apply, the helper rolls back. With a database snapshot in the request the attempt moves to `restoring` and the component starts on the old version, restores the snapshot and writes `restore.json`; the helper waits without a deadline while the component runs (a large restore can take longer than any health timeout) and gives up after the component has been stopped for 60 s. Health for the old version is then required after the restore
- A failed restore ends `failed`. Woven is then left stopped, because running the old binary against a newer database could damage local state
- The version that failed is added to `failed_versions`, so automatic installs skip it

### Rollback action

A `rollback` request restores the cached previous version without a manifest. It is refused, untouched, when nothing is cached, the cached version differs from `to`, that version is already installed, the cache no longer matches its recorded SHA-256, or `rollback_allowed` refuses the target because it is below the signed floor. The version rolled back from is recorded as failed. After any rollback the cache is cleared, so one cache entry is never applied twice.

### Recover mode

Every run first looks at the open attempt in `state.json`:

| Phase | Next step |
| --- | --- |
| `staged`, rollback action that already started restoring files | Redo the restore and finish the rollback |
| `staged`, otherwise | `interrupted`, nothing was changed |
| `applied` | Resume the health wait with the notes' timeout; roll back when it ends without health |
| `restoring` | Finish the rollback (restore report, then health) |

### Unsafe code

The helper crate has none. Handle-based ACLs (`gw_common::acl::apply_sddl`) and service hosting (`gw_common::service::run_dispatcher` and `register_stop_handler`) live in `gw-common`'s FFI-permitted modules; everything else uses `cap-std`, `rustix` and `windows-service`.

## Consequences

- The deb and rpm packages and the NSIS installer must install the helper package and unit (packaging work), and the installers must seed the installed package (`seed-package`), because the helper cannot download
- A component may place `previous-package` and its signed sums in the spool when the cache has no entry for the installed version, and must write `health.json` and `restore.json` as described
- A stuck component during a restore keeps the helper waiting; the component's own restore timeout bounds it
- Rollback reverts binaries and, with a snapshot, the database; anything written after the snapshot is lost by design

## Evidence

- Linux polkit and Windows SCM grants: [ADR 0003, Update helper](0003-persistent-game-processes.md#update-helper) (spike with a stand-in helper on Debian 13, Rocky 10 and Windows 11)
- Unprivileged tests in `crates/gw-update-helper`: apply, rollback and recover for every kind against a fake platform with a simulated component (`src/flow_tests.rs`); seeding (signed listings accepted and refused, a seeded deb and rpm rolling back, fixed cache names, links and directories refused); signed-manifest refusals with the `gw-update` test fixtures; link, junction and hard-link refusal; SID and SDDL construction; packaging text (`tests/it/packaging.rs`)

## Not covered by automated tests

These need root or an elevated Windows session; no automated test in the pipeline covers them ([how to verify after a change](../security/hardening-report.md#how-to-verify-after-a-change)):

- polkit denial for every other unit, verb and account with the production rules
- root-owned work dir and status file modes, real `dpkg` and `rpm` runs (the ignored `real_package_manager` test; rpm fixture source in `tests/fixtures/rpm/`)
- the production SCM DACL (the other component's SID and a standard user are refused) and the status file DACL
- the NSIS installer replacing the helper while it runs, and its `TMP` and `TEMP` (fixture source in `tests/fixtures/nsis/`)
- the owner of spool files written by the service's virtual account

## Options considered

| Option | Result |
| --- | --- |
| sudo rule for the service account | Rejected: argument filtering is fragile and the helper would take parameters |
| Scheduled task on Windows | Fallback only: needs Task Scheduler configuration and a restricted descriptor, and the service DACL was proven |
| Helper downloads the previous package | Rejected: keeps the root process offline; the signed `SHA256SUMS` gives the same guarantee for a spool copy |
| Downgrading the helper on rollback | Rejected: an older helper could lack revocations or fixes; helpers stay backward compatible with older components |
