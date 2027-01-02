# Linux packaging

Audience: contributors and maintainers.

The Linux tarball install is `packaging/linux/install.sh` and `uninstall.sh`, the systemd units in `packaging/systemd/` and the polkit rules in `packaging/linux/polkit/`. This page describes the tarball, the layout the scripts create, how they verify what they install and how to test them. The `.deb` and `.rpm` packages are described in [Deb and rpm packages](#deb-and-rpm-packages); they share the accounts, units and polkit rules but use the distribution paths (ADR 0004).

## Files

| Path | Role |
| --- | --- |
| `packaging/linux/install.sh` | POSIX sh: install, upgrade, server mode (`--server`) and enrollment after another install (`--enroll`) for Woven; forwards `--uninstall` to `uninstall.sh` |
| `packaging/linux/uninstall.sh` | Stops game server units (Woven), removes units, rules and binaries, `--purge` for data and accounts, `--dry-run` |
| `packaging/systemd/gameweaver-server.service` | Server unit: `Type=notify`, `WatchdogSec=90s`, hardened, no `ConfigurationDirectory=` |
| `packaging/systemd/*.service` scores | `systemd-analyze security --offline=yes` per unit: [hardening report](security/hardening-report.md) |
| `packaging/nfpm/{server,woven,update-helper}.yaml`, `packaging/nfpm/scripts/` | nfpm configs and maintainer scripts of the deb and rpm packages |
| `scripts/ci/package-nfpm.sh`, `scripts/ci/test-nfpm-packages.sh` | Builds the packages; builds and runs the package tests |
| `scripts/ci/package-tarball.sh` | Builds `gameweaver-<component>-<version>-<target>.tar.gz` and stamps `install.sh` |
| `scripts/ci/test-install-scripts.sh` | Unprivileged tests of both scripts and the packaging (see Tests) |
| `crates/gw-server/src/service/systemd.rs` | `READY=1`, the watchdog ping and `STOPPING=1` for the server unit |

## Tarball

One top directory `gameweaver-<component>-<version>-<target>/` with normalized owners, modes and mtimes (`SOURCE_DATE_EPOCH`), so the build is reproducible:

| Entry | Component |
| --- | --- |
| `bin/gw-<component>`, `libexec/gw-update-helper` | both |
| `libexec/gw-shim`, `systemd/gw-game@.service`, `gw-steam.socket`, `gw-steam@.service`, `polkit/50-gameweaver-woven.rules`, `tmpfiles.d/gameweaver-steam.conf` | Woven |
| `share/woven-bundle/` (the bundle dir, required) | server |
| `systemd/gameweaver-<component>.service`, `systemd/gameweaver-update@.service`, `polkit/60-gameweaver-update-<component>.rules`, `config/<component>.example.toml` | both |
| `install.sh` (stamped), `uninstall.sh`, `gw-verify` (this target's checker, used only while installing and never installed), `LICENSE`, `THIRD_PARTY_LICENSES.md` (generated license inventory, [release-builds.md](release-builds.md#third-party-licenses)), `README.txt` | both |

`package-tarball.sh` refuses a server tarball without `--woven-bundle`, a bundle whose manifest lists a missing file and, with `REQUIRE_SIGNED_BUNDLE=1`, one without `woven-bundle.json.minisig2`. The pipeline passes `GW_REGISTRY_PACKAGE` (`gameweaver`, `gameweaver-dev` or `gameweaver-dryrun`) and gets the registry base from `CI_API_V4_URL` and `CI_PROJECT_ID` (or `GW_REGISTRY_BASE`), so no host name lives in the repository. Tests substitute the keys with `GW_KEY_CURRENT_FILE` and `GW_KEY_NEXT_FILE`.

## Layout

| What | Path | Owner and mode |
| --- | --- | --- |
| Binaries | `/opt/gameweaver/bin/gw-server`, `gw-woven` (symlinks in `/usr/local/bin`) | root, 0755 |
| Helpers | `/opt/gameweaver/libexec/gw-shim`, `gw-update-helper` | root, 0755 |
| Install kind | `/opt/gameweaver/install-kind` containing `tarball` | root, 0644 |
| Server bundle | `/opt/gameweaver/share/woven-bundle/` | root; dirs 0755, files 0644 |
| Server config and key | `/etc/gameweaver/` (root:gameweaver 0750), `server.toml` (root:gameweaver 0640), `kek` (gameweaver 0400) | |
| Woven config | `/etc/gameweaver-woven/` (root:root 0755), `woven.toml` (root:gameweaver-woven 0640) | |
| State | `StateDirectory=` (`/var/lib/gameweaver`, `/var/lib/gameweaver-woven`) | the service account, 0700 |
| Game servers | `/srv/gameweaver-woven/servers` | gameweaver-woven:gameweaver-game, 2750 |

Accounts are system users without a login shell: `gameweaver` (server), `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam` (Woven). Neither unit has `ConfigurationDirectory=`: systemd 255 would chown it to the service and mount it writable, letting a compromised service rewrite its own key, URL or CA pin. The binary directories are root-owned so no service account can replace its own binaries.

Upgrades never overwrite `server.toml`, `woven.toml` or the key, replace every file by rename in its own directory (a running shim or server keeps its old inode), restart only the component's own unit and never stop `gw-game@*` instances. The bundle is staged as `woven-bundle.install-new` next to the live directory, the live one is renamed to `woven-bundle.install-old`, the new one is renamed in and the old one deleted, so the live directory never holds files of two bundles. The names differ from the helper's `.gw-new` swap so the two cannot collide.

`GW_INSTALL_ROOT=<dir>` puts every path under a prefix and skips accounts, ownership and systemd; it exists for the tests and a real install leaves it unset.

## Verification

`install.sh` is stamped by `package-tarball.sh` on single lines between `# stamp begin` and `# stamp end`, each ending in `# stamp:<name>`: the version, the registry package name and base, the two release public keys (the key line of each `.pub` file) and the SHA-256 and size of the `gw-verify` of both Linux targets. The x86_64 and aarch64 tarballs therefore carry byte-identical scripts, and the Woven bundle takes the bundled `install.sh` from the Woven tarball without stamping it again, and an unstamped script (the repository copy) refuses every download and every signature check.

The checker is chosen in this order, each candidate copied into the script's private `mktemp -d`, hashed there and used only when size and SHA-256 equal the stamped values: `--verifier`, `gw-verify` next to the script, in server mode the server's `verifier-<target>` entry, the script's own release on the registry (`gameweaver-verify-<version>-<target>`, never offline), then minisign 2.0 or newer (`--minisign` or `PATH`, version read from `minisign -v`), then the fail-closed message with the script version and, when read from the unverified manifest, the bundle version. It runs with an argument list; exit 126 (a `noexec` mount) retries once from `/var/tmp`.

Registry mode downloads `SHA256SUMS` and its `.minisig2`, verifies the signature, looks up the tarball by exact name, downloads it with a size cap and checks it with `sha256sum -c` before extracting. Extraction first lists the archive and refuses absolute paths, `..` and links. Develop snapshots are unsigned, so the signature download or check fails; install them with `--from-file`.

### Server mode

Preconditions run before any network contact: root, `curl` 7.55 or newer, `openssl`, `sha256sum`, a `--server` of the form `https://host:port` (a host name or IPv4 address; no credentials, path or query), a 64 hex `--ca-sha256`, a `--verifier` that matches the stamp and a `--minisign` that reports 2.0 or newer. Then:

1. `openssl s_client -showcerts` reads the chain the listener presents; the certificate whose SubjectPublicKeyInfo SHA-256 equals the pin becomes the only trust anchor of every later request (`curl --proto '=https' --tlsv1.3 --cacert`). No match stops the script before the token is read
2. The token comes from `GW_ENROLL_TOKEN` or a hidden prompt ([Enrollment token](#enrollment-token)) and is written to a 0600 header file in the private temp dir; requests use `curl -H @file`, so it is never on a command line
3. The manifest and its signature are fetched with size limits and verified before parsing. The parser accepts only the exact line format below; any other line, a scope other than `woven-bundle`, a duplicate key or an unsafe file name stops the script
4. `woven-<kind>-<target>` (and `update-helper-<kind>-<target>` for deb and rpm) is downloaded with a size cap and checked against the manifest's size and SHA-256 before installing. HTTP 401 prints one message for every refusal; 429 and 503 print the `Retry-After` time
5. For deb and rpm, after the package manager call, the update helper caches the Woven package as the rollback source, checked against the same verified manifest (see [Rollback source](#rollback-source))

### Enrollment after a release install

`--enroll https://host:port --ca-sha256 <hex>` installs Woven and then enrolls it. The download and its signature checks are those of the source in use (release, `--from-file` or an unpacked tarball); only `--server` is refused, because it already enrolls. `--no-enroll`, a missing `--ca-sha256` and the `server` component are refused too.

Before anything is downloaded or installed, the script checks the arguments, checks the listener's certificate chain against the pin (as in step 1 above, so `openssl` is required) and reads the token. A wrong pin, a malformed token or a missing terminal therefore changes nothing on the host. When the enrollment itself fails after the install, the script prints the `gw-woven enroll` command that retries only the enrollment.

### Enrollment token

The token comes from `GW_ENROLL_TOKEN` or a prompt on `/dev/tty` with echo off, never from an argument. The script takes it out of the environment before it starts any other program, turns `set -x` off at the top and hands it to `gw-woven enroll --token-file -` on standard input. `sudo` does not pass `GW_ENROLL_TOKEN` on by default, so the copied command prompts.

`gw-woven enroll` without a token also asks with echo off, on Linux and Windows. Where echo cannot be turned off (for example Git Bash's mintty), it stops and asks for `--token-file`.

### Manifest line format

The release pipeline writes the bundle manifest in exactly this shape, one artifact per line, because `install.sh` parses it with `awk` after the signature verified:

```text
{
  "schema": 1,
  "product": "gameweaver",
  "scope": "woven-bundle",
  "channel": "stable",
  "version": "1.3.0",
  "released_at": "2026-12-01T00:00:00Z",
  "min_version_allowed": "1.0.0",
  "notes_url": "https://example.invalid/notes",
  "artifacts": {
    "woven-tarball-x86_64-unknown-linux-musl": { "url": "gameweaver-woven-1.3.0-x86_64-unknown-linux-musl.tar.gz", "sha256": "<64 hex>", "size": 123 },
    "verifier-x86_64-unknown-linux-musl": { "url": "gw-verify-x86_64-unknown-linux-musl", "sha256": "<64 hex>", "size": 456 }
  }
}
```

`notes_url` is optional, every entry but the last ends in a comma and `url` is a bare file name (`[A-Za-z0-9._+-]`, not starting with a dot). A change to this shape needs the same change in `parse_manifest` and the tests.

## Deb and rpm packages

Three packages per architecture, built by `scripts/ci/package-nfpm.sh <server|woven|update-helper> <x86_64|aarch64> <version>` (nfpm, the version pinned in `ci/tool-versions.env`):

| Package | Contents |
| --- | --- |
| `gameweaver-update-helper` | `/usr/libexec/gameweaver/gw-update-helper`, `gameweaver-update@.service`, `/usr/lib/gameweaver/install-kind` (`deb` or `rpm`) |
| `gameweaver-woven` | `/usr/bin/gw-woven`, `/usr/libexec/gameweaver/gw-shim`, the four Woven units, `/usr/lib/tmpfiles.d/gameweaver-steam.conf`, the polkit rules `50-gameweaver-woven` and `60-gameweaver-update-woven`, the config `/etc/gameweaver-woven/woven.toml` |
| `gameweaver-server` | `/usr/bin/gw-server`, `gameweaver-server.service`, the polkit rule `60-gameweaver-update-server`, `/etc/gameweaver/server.toml` (rpm; deb ships `/usr/share/gameweaver/server.example.toml`), the bundle in `/usr/share/gameweaver/woven-bundle/` |

Differences from the tarball:

- Binaries are in `/usr/bin` and `/usr/libexec/gameweaver`, the distribution convention for packaged software; the tarball keeps its own tree in `/opt/gameweaver`. The units are the tarball's units with only their `ExecStart=` lines rewritten (the script fails if any other non-comment line still names `/opt/gameweaver`). Woven finds `gw-shim` at the packaged path (`crates/gw-shim/src/placement.rs`) and the helper unit names the packaged helper (ADR 0004)
- Polkit rules go to `/usr/share/polkit-1/rules.d/` (read by polkit 0.106 and later; Ubuntu 24.04 has 124), not `/etc`, so an administrator's edit does not become a conffile prompt for a security rule
- A config is `config|noreplace` (dpkg conffile, `%config(noreplace)`), shipped root:root 0640 and given its group by the postinst, because the service groups do not exist while files unpack. rpm keeps an edited config as `.rpmsave` on erase; dpkg keeps it on remove and deletes it on purge
- The deb `server.toml` is not a conffile: when the packaged content of an edited conffile changes, dpkg stops to ask, and the update helper's `dpkg -i` then fails. The server postinst writes it from the example when it is missing, or when it still matches the checksum dpkg recorded for the conffile of an earlier package; the purge removes it. rpm never asks, so it stays a config file there. Keep this in mind before changing `woven.example.toml`, which is still a deb conffile
- The helper is its own package because it, its template unit and `install-kind` are shared by both components; the server and Woven packages depend on `gameweaver-update-helper (>= <own version>)`, so a newer helper from the other component's update satisfies it, and a rollback of one component keeps the newer helper
- Pre-release versions map `1.3.0-rc.1` to `1.3.0~rc.1` (deb version; rpm Version with Release `1`), which sorts before `1.3.0`; the helper maps it back to semver. The pre-release part may not contain a hyphen
- The server package installs the bundle as regular package files (root 0644, directories 0755), so a package upgrade or rollback replaces binary and bundle together and no script touches it. The bundle is the tarball's, with the same checks in `package-nfpm.sh`
- Dependencies: `systemd`; `passwd` (deb) or `shadow-utils` (rpm) for `useradd`; Woven also needs `polkitd | policykit-1` (deb) or `polkit` (rpm) and recommends the 32-bit libraries SteamCMD needs (`lib32gcc-s1`, `lib32stdc++6`; `glibc(x86-32)`, `libstdc++(x86-32)`). The server only recommends polkit, as `install.sh` only warns

Maintainer scripts (`packaging/nfpm/scripts/`) are POSIX sh, idempotent, download nothing and tell deb and rpm calls apart by their arguments. `common.sh` is inlined into each script by `package-nfpm.sh` and mirrors `add_account` and `ensure_dir` of `install.sh`, so both installs create the same accounts and directories.

| When | Server | Woven |
| --- | --- | --- |
| First install | create `gameweaver`, fix config ownership, create the key-encryption key, `daemon-reload`, enable the unit without starting it, print the next steps and the `seed-package` command | create the three accounts and the group membership, fix config ownership, create `/srv/gameweaver-woven/servers`, tmpfiles, enable `gw-steam.socket` (started) and `gameweaver-woven` (not started), print the enroll hint (the command `install.sh` prints) and the `seed-package` command |
| Upgrade or downgrade | `daemon-reload`, `try-restart gameweaver-server` | `daemon-reload`, `try-restart gameweaver-woven`; `gw-game@*` instances are never touched |
| Removal | stop and disable the unit | stop every `gw-game@*` instance (listed first), Woven and the Steam units, disable |
| After removal | `daemon-reload` | `daemon-reload` |

Configuration, the key, data and the accounts stay after removal, and after `apt purge` except the conffiles and `server.toml`. A package on a host that also has a tarball install is not supported: both write an `install-kind` file and the helper refuses an ambiguous kind.

### Inputs for the pipeline

`package-nfpm.sh` needs a built `target/<arch>-unknown-linux-musl/release` (or `--bin-dir`), `nfpm` on `PATH`, `--woven-bundle` for the server, and the environment `GW_HOMEPAGE` (the project URL, `CI_PROJECT_URL`), `GW_MAINTAINER` (default a placeholder address), `SOURCE_DATE_EPOCH` and `REQUIRE_SIGNED_BUNDLE` as in `package-tarball.sh`. It writes `gameweaver-<component>-<version>-<arch>.<deb|rpm>` with `<arch>` `amd64` or `arm64` for deb and `x86_64` or `aarch64` for rpm (no `~` in the names, so they fit the bundle manifest's file name rule). Build the helper and Woven packages first: they are bundle inputs of the server package. Deb packages are not signed; their integrity is the signed `SHA256SUMS` and the bundle manifest. Repository signing (apt `Release` signature) belongs with a future apt repository. rpm 6 (Fedora) refuses unsigned packages for `rpm -U` unless `--nosignature` is given; rpm 4 on Rocky and RHEL accepts them. Owner decision (2026-12-20): release rpm packages are GPG-signed in the release pipeline (see Rpm signatures) and the helper keeps rpm signature checks on: it never passes `--nosignature` (`RPM_SKIP_SIGNATURE_CHECK` in `crates/gw-update-helper/src/platform.rs` stays `false`). Develop snapshots stay unsigned, so rpm 6 refuses them for helper updates; install them by hand.

The helper installs the helper package together with the component package only when the staged helper version is newer than the installed one (`dpkg-query` or `rpm -q`, compared as semver, so `~rc` sorts before the release). rpm 6 fails with "already installed" on an equal version, and `dpkg -i` would downgrade a newer helper left by the other component's update.

### Rpm signatures

With `GW_RPM_SIGNING_KEY` set (base64 of the ASCII-armored secret key) `package-nfpm.sh` decodes it into a temporary directory (0700, file 0600, deleted on exit, never echoed), adds `rpm.signature.key_file` to the rendered nfpm config and passes `GW_RPM_SIGNING_PASSPHRASE` as `NFPM_RPM_PASSPHRASE`. `REQUIRE_SIGNED_RPM=1` fails without a key; the release rpm jobs set it ([release-builds.md](release-builds.md#rpm-signing)). nfpm writes OpenPGP V4 RSA/SHA256 header signatures, which rpm 4 and rpm 6 check

Every rpm ships the public key from `keys/rpm-signing.asc` (`GW_RPM_PUBLIC_KEY_FILE` overrides it for tests) as `/usr/share/gameweaver/rpm-gpg/gameweaver-<component>.asc`, and its `%post` imports it on a first install so the helper's later `rpm -U` runs can check the next release. rpm holds its keyring lock for the whole transaction (rpm 6 refuses an import from `%post` and `%posttrans`), so the script starts one detached `rpmkeys --import` per transaction (marker `/run/gameweaver-rpm-key-import`) that retries every second for up to ten minutes and stops at the first success. While it imports it holds the keyring lock for a moment, so an rpm command started in the same second can fail with "can't create keyring lock"; run it again. Upgrades import nothing: before a release signed with a new rpm key, admins must import that key (`rpm --import`), so announce it in the upgrade notes of the release before. A first install from a file therefore needs no key, and `dnf` installs it with a warning that it skipped the OpenPGP check. Users who want the check on the first install import `RPM-GPG-KEY-gameweaver` from the release first ([install-server-linux.md](../user/install-server-linux.md#install-from-a-deb-or-rpm-package))

### Rollback source

The helper rolls a package update back by reinstalling the installed package, and it never downloads, so every package install keeps that package in the helper's work dir (`installed/installed-<version>.<deb|rpm>`), verified by `gw-update-helper seed-package` ([ADR 0004](adr/0004-privileged-update-helper.md#seeding-the-installed-package)). A maintainer script never sees the package file, so:

- `install.sh --kind deb|rpm` (server mode, or `--from-file` with `--bundle-manifest`) runs `/usr/libexec/gameweaver/gw-update-helper seed-package --component woven --package <file> --bundle-manifest <verified manifest>` after the package manager call. A failed seed only warns, because the packages are installed; `--from-file` without a manifest skips it with the same warning. Both name the command to run
- The server and Woven postinst print the `seed-package --sums SHA256SUMS` command on a first install, for hand installs
- After a confirmed update the helper keeps the package it installed; after a rollback, the restored one

Without an entry for the installed version the helper refuses a package update before stopping anything, and the refusal names the command.

### Package lint results

`lintian` reports no errors for the three deb packages. Accepted warnings: `non-standard-file-perm` for the 0640 configs (they may hold a database URL), `maintainer-script-calls-systemctl` (the scripts call `systemctl` directly instead of debhelper snippets), `command-with-path-in-maintainer-script`, `no-manual-page`, nfpm's changelog naming warnings for a native package, and `broken-gz` for a bundle file that is not a real archive (test bundles only; the real bundle carries tarballs, `.deb` and `.rpm` files and executables, which are expected). `rpmlint` 2.9 reports `non-readable` for the same 0640 configs (accepted), `tmpfile-not-in-filelist` for the SteamCMD directories (systemd-tmpfiles creates them from the shipped file), `dangerous-command-in-%post` for the scripts' `chown`, and warnings for the missing manual page, documentation and URL; `no-binary` appears only with the shell script stand-ins of the tests.

## Server unit and readiness

`gameweaver-server.service` is `Type=notify` with `NotifyAccess=main`. `service::systemd::start` runs after the Woven listener is bound: it sends `READY=1`, pings the watchdog at half of `WATCHDOG_USEC` from a task on the Tokio runtime (so a hung runtime is restarted) and sends `STOPPING=1` when the shutdown token is canceled. Outside systemd and on other platforms it does nothing. `TimeoutStartSec=30min` covers boot work such as restoring a database after a rolled back update; the update helper (ADR 0004) stops and starts the unit, never an exit code. The unit leaves out `ProtectProc=` and `PrivateUsers=` for the same reasons as the Woven unit: the self-update pre-checks and the helper start use the system D-Bus.

## Tests

- `scripts/ci/test-install-scripts.sh`: builds fake releases with `package-tarball.sh` (stand-in binaries and a stand-in checker whose signature is the file's SHA-256), then covers stamps, reproducibility, bundle checks, layout, modes (skipped where the file system keeps none), upgrade keeping config, bundle swap, unpacked-directory install, uninstall and purge, offline manifest checks (tampered file, bad signature, unexpected line, other scope), checker pinning (a checker with another hash never runs), the registry flow with the download stubbed, the rollback seed of a package install (the helper gets the package and the verified manifest; a failed or skipped seed only warns and names the command), and, with `openssl` and `curl`, server mode against `openssl s_server`: wrong pin, matching checker, another release's checker, `--minisign`, tampered artifact and manifest, token never in output, and `--enroll` after a release install (refused combinations, wrong pin and missing terminal changing nothing, the retry hint, the token in no process argument or child environment, and the prompt on a pseudo terminal when `script` from util-linux is installed). Run it on Ubuntu to match dash and mawk:

  ```bash
  docker run --rm -v "$PWD:/w:ro" ubuntu:24.04 bash -c 'apt-get update -qq && apt-get install -y -qq curl openssl >/dev/null && bash /w/scripts/ci/test-install-scripts.sh'
  ```

- `scripts/ci/test-nfpm-packages.sh` (modes `build`, `deb`, `rpm`, `lint`): builds packages of three versions with stand-in binaries and a stand-in bundle, then in Ubuntu 24.04 installs with apt, upgrades and downgrades with `dpkg -i` as the helper does (config and key kept, bundle replaced, newer helper kept, a running process untouched, no file in two packages), removes and purges; the rpm mode does the same in Fedora with packages signed by a throwaway GPG key (mode `keys` makes it and a foreign key): `rpm -K` fails before the first install and passes after it, every later `rpm -U` checks the signature, and a package signed by the foreign key is refused. No systemd runs in the containers, so no automated test covers enabling, restarting or the polkit decisions ([how to verify](security/hardening-report.md#how-to-verify-after-a-change)). The pipeline runs these as `test:install-scripts` and `test:nfpm-keys`, `test:nfpm-build`, `test:nfpm-deb` and `test:nfpm-rpm` ([CI](ci.md#package-tests)). The docker commands are in the script header
- `shellcheck -s sh packaging/linux/install.sh packaging/linux/uninstall.sh packaging/nfpm/scripts/*.sh` and `shellcheck -x -s bash scripts/ci/package-tarball.sh scripts/ci/test-install-scripts.sh scripts/ci/package-nfpm.sh scripts/ci/test-nfpm-packages.sh`
- `cargo test -p gw-server --lib service::systemd` for the watchdog interval

Real installs (accounts, ownership, systemd, polkit, update and rollback, server mode against a real server) have no automated test because they need root and systemd ([how to verify](security/hardening-report.md#how-to-verify-after-a-change)).
