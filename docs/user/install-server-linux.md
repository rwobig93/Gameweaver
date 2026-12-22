# Install the server on Linux

Audience: people who install and run Gameweaver.

This page installs the Gameweaver server as a systemd service from the release tarball or from a `.deb` or `.rpm` package (see [Install from a package](#install-from-a-deb-or-rpm-package)). Ubuntu 24.04 LTS on x86_64 is the tested platform. Other systemd distributions (Debian, Rocky/RHEL/EL, Fedora) and aarch64 are built and may work, but they are not tested. You need root (for example `sudo`), systemd and, for updating from the web app, polkit (`polkitd`).

The tarball also carries the signed Woven installers of the same release, so hosts can install and update Woven from this server. That makes the server download larger than the server binary alone; see [install Woven](install-woven.md#install-woven-from-the-server).

## Requirements and ports

| Need | Detail |
| --- | --- |
| System | Linux with systemd; Ubuntu 24.04 LTS on x86_64 is tested |
| Access | root (for example `sudo`); `curl` 7.55 or newer, `openssl` and `sha256sum` when the script downloads the release |
| Port 8080 (TCP) | The web interface and API. It listens on loopback only; open it to users through a [reverse proxy](reverse-proxy.md) with TLS (443), not directly |
| Port 7443 (TCP) | The Woven listener. Hosts connect to it, so it must be reachable from every host (`woven.bind` and `woven.public_host` in [configuration](configuration.md)) |

Plain HTTP carries sign-in cookies and passwords in the clear. Use it only on the same machine, until the proxy is in place.

## Download and check the release

Release files are published in the project's generic package registry, as `<registry>/gameweaver/<version>/<file>`, where `<registry>` is the project's `.../api/v4/projects/<project id>/packages/generic` address on your GitLab server. `install.sh` has this address stamped in, so a script from a release downloads that release without any option.

For example, the x86_64 tarball of version 0.1.0 is `https://<gitlab-host>/api/v4/projects/<project id>/packages/generic/gameweaver/0.1.0/gameweaver-server-0.1.0-x86_64-unknown-linux-musl.tar.gz`. Each version also has a release page in the project, under **Deploy > Releases**, named `Gameweaver <version>` on the tag `v<version>`, with the release notes and a link to every file. `https://<gitlab-host>/<project path>/-/releases/permalink/latest/downloads/<file>` always points at the newest release's copy of a file.

The release page offers one tarball per system, `gameweaver-server-<version>-x86_64-unknown-linux-musl.tar.gz` or `...-aarch64-unknown-linux-musl.tar.gz`, with `SHA256SUMS` and `SHA256SUMS.minisig2` next to it, and the release's signature checker `gameweaver-verify-<version>-<target>`.

`install.sh` checks all of this for you when it downloads the release itself. To check by hand:

```bash
sha256sum --check --ignore-missing SHA256SUMS
```

```bash
chmod +x gameweaver-verify-<version>-x86_64-unknown-linux-musl
./gameweaver-verify-<version>-x86_64-unknown-linux-musl verify SHA256SUMS SHA256SUMS.minisig2
```

The checker has the release keys built in and takes no key option; it prints the signer's key id and exits with 0 when the signature is valid. `minisign` 2.0 or newer works as an independent check with the key in the project's `keys` folder (`minisign -V -m SHA256SUMS -x SHA256SUMS.minisig2 -p release-signing.pub`); older versions cannot read `.minisig2` files. The hash check is only worth trusting once the signature is valid.

## Install

Unpack the tarball and run the script from inside it:

```bash
tar -xzf gameweaver-server-<version>-x86_64-unknown-linux-musl.tar.gz
cd gameweaver-server-<version>-x86_64-unknown-linux-musl
sudo sh install.sh server
```

Run from the unpacked directory, the script installs that directory as it is and says that no signature was checked, so check the tarball first as above. To let the script download the release again and verify it (the script and its checker belong to one release, so nothing else is needed), run `install.sh` on its own, outside the unpacked directory:

```bash
sudo sh install.sh server
```

Other forms:

| Command | Does |
| --- | --- |
| `sudo sh install.sh server --version <X>` | Installs release X, checked with this script's own release checker |
| `sudo sh install.sh server --from-file <tarball>` | Installs a tarball you already have, as given; nothing checks its signature and the script says so. Use it for development snapshots, which are unsigned |
| `--verifier <path>` | Names a `gw-verify` of the script's release; used only when its SHA-256 equals the value stamped into the script |
| `--minisign <path>` | Names minisign 2.0 or newer; used when no matching checker is available |
| `--registry-base <url>` | Downloads from another registry address |

The script, in order:

1. Checks the system and the signature of `SHA256SUMS`, then the tarball's hash; a mismatch stops it before anything is installed
2. Creates the system account `gameweaver` (no login shell) when it is missing
3. Installs the binaries, the update helper, the units and the update polkit rule
4. Writes `/etc/gameweaver/server.toml` from the example when none exists, and creates the key-encryption key `/etc/gameweaver/kek` when none exists
5. Places the Woven bundle
6. Enables and starts `gameweaver-server`

Open `http://127.0.0.1:8080` on the same machine. The first-run setup token is in `/var/lib/gameweaver/setup-token`; [getting started](getting-started.md) walks through the token, the first admin and the email (SMTP) setup. The web port listens on loopback only: put a TLS reverse proxy in front before other people reach the server (see [reverse proxy](reverse-proxy.md)) or turn on the built-in TLS in [configuration](configuration.md). Hosts connect to the Woven port (TCP 7443 by default), which must be reachable from them.

### Where files live

| What | Location | Who can change it |
| --- | --- | --- |
| Program files | `/opt/gameweaver/bin/gw-server` (linked from `/usr/local/bin`), `/opt/gameweaver/libexec/gw-update-helper`, `/opt/gameweaver/install-kind` | root; the service account cannot write them |
| Woven bundle | `/opt/gameweaver/share/woven-bundle/` | root; replaced as a whole folder on install, update and rollback |
| Configuration | `/etc/gameweaver/server.toml` | root; the service can only read it |
| Key-encryption key | `/etc/gameweaver/kek` | read-only to the service, mode 0400. Back it up apart from database backups, see [security](security.md) |
| Data (database, backups, generated certificates, update spool) | `/var/lib/gameweaver` | the service |
| Logs | the journal (`journalctl -u gameweaver-server`), or `/var/log/gameweaver` when `log.dir` is set | the service |

Because the service account cannot write its program folder, configuration or key, a compromised server cannot replace its binaries or change its own key. Check it:

```bash
sudo -u gameweaver test -w /opt/gameweaver/bin || echo "not writable"
```

Manage the service with systemd:

```bash
sudo systemctl status gameweaver-server
```

```bash
sudo systemctl restart gameweaver-server
```

The unit tells systemd when the server is ready and keeps a watchdog: a server that stops answering for 90 seconds is restarted. Updates stop and start the unit through the update helper; see [updates](updates.md).

## Install from a .deb or .rpm package

The release also offers packages for Debian-family and RPM-family systems: `gameweaver-server-<version>-amd64.deb` or `-arm64.deb` and `gameweaver-server-<version>-x86_64.rpm` or `-aarch64.rpm`, plus `gameweaver-update-helper-<version>-<arch>.<deb|rpm>`, which the server package needs. Ubuntu 24.04 on x86_64 is the tested platform; the rpm and arm64 packages are built and linted but not tested. Check the files against the release's signed `SHA256SUMS` as described [above](#download-and-check-the-release) and keep `SHA256SUMS` and `SHA256SUMS.minisig2` next to them for the rollback step below. The `.deb` packages are not signed; release `.rpm` packages are GPG-signed, and development snapshots stay unsigned.

On an RPM-family system, import the release's rpm signing key first so `dnf` checks the signatures of the first install too. `RPM-GPG-KEY-gameweaver` is listed in `SHA256SUMS`, so check it with the other files; its fingerprint is `C97C 0EA2 7FFD 3905 E5EF  8E1A 6AE0 C302 FC40 B443`:

```bash
sudo rpm --import RPM-GPG-KEY-gameweaver
rpm -K gameweaver-update-helper-<version>-x86_64.rpm gameweaver-server-<version>-x86_64.rpm
```

`rpm -K` must print `digests signatures OK` for each package. Without the import, the packages import the key themselves just after they install, so later updates are checked either way

```bash
sudo apt install ./gameweaver-update-helper-<version>-amd64.deb ./gameweaver-server-<version>-amd64.deb
```

```bash
sudo dnf install ./gameweaver-update-helper-<version>-x86_64.rpm ./gameweaver-server-<version>-x86_64.rpm
```

The package creates the `gameweaver` account, writes `/etc/gameweaver/server.toml` and the key-encryption key `/etc/gameweaver/kek`, and enables `gameweaver-server` without starting it, so you can edit the configuration first:

```bash
sudo systemctl start gameweaver-server
```

So that an update from **Admin > Updates** can roll back without downloading anything, keep the installed package for the update helper (it checks the package against the signed `SHA256SUMS` first; see [updates](updates.md#keep-the-installed-package-for-rollbacks)):

```bash
sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component server --package ./gameweaver-server-<version>-amd64.deb --sums ./SHA256SUMS
```

The layout matches the tarball install except that programs live in `/usr/bin` (`gw-server`) and `/usr/libexec/gameweaver` (the update helper), the install kind in `/usr/lib/gameweaver/install-kind` and the Woven bundle in `/usr/share/gameweaver/woven-bundle/`. Configuration, key and data are in the same places as in the table above. The package manager owns the program files, so do not mix a package and a tarball install on one host.

Upgrade by installing the newer packages the same way (`apt install ./...` or `dnf upgrade ./...`), or from **Admin > Updates**, which runs the package manager through the update helper. An upgrade keeps an edited `server.toml` and the key, replaces the bundle with the new release's and restarts the server. After upgrading by hand, run the `seed-package` command again with the new package; updates from **Admin > Updates** keep it themselves. Removing the packages (`apt remove`, `dnf remove`) stops the service and keeps configuration, key, data and the `gameweaver` account; an edited `server.toml` stays as `server.toml.rpmsave` after an rpm removal. The update helper always lets rpm check package signatures and never adds `--nosignature`. On Fedora, `rpm -U` and updates from **Admin > Updates** therefore refuse unsigned packages (development snapshots); install those by hand with `dnf install ./...`, which asks nothing for local files, or `rpm -U --nosignature`.

## Upgrade

Run the install command again with the new release. An upgrade never overwrites `server.toml` or the key, replaces binaries by rename, replaces the Woven bundle folder as a whole (the new folder is staged next to the old one and renamed in, so files of two bundles are never mixed) and restarts the server. A server with the update feature on can also update itself from **Admin > Updates**.

## Uninstall

```bash
sudo sh uninstall.sh server
```

This stops and removes the service, units, rules, binaries and bundle, and keeps the configuration, key and data. Add `--purge` to delete them and the `gameweaver` account too; the script lists what it deletes and asks first (`--yes` skips the question). Without the key file, the encrypted secrets in a database backup cannot be read. `--dry-run` prints what would be removed. The script is in the tarball; `install.sh server --uninstall` runs it when it sits next to it.

## Troubleshooting

- "run as root": use `sudo`
- "the signature of SHA256SUMS is not valid" or a hash mismatch: the download is damaged or was changed; download it again and do not install it
- "no way to check the release signature": the script has no checker of its own release. Put `gw-verify` from the tarball next to the script, pass `--verifier`, install minisign 2.0 or newer, or allow outbound access to the release registry
- The service stops right after it starts: `journalctl -u gameweaver-server -n 50`. A missing or unreadable key file is the usual reason
- Other problems: [troubleshooting](troubleshooting.md)

Back to the [user guide](README.md).
