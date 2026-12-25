# Install the server on Linux

Audience: people who install and run Gameweaver.

This page installs the Gameweaver server as a systemd service, from the release tarball or from a `.deb` or `.rpm` package.

## Requirements

| Need | Detail |
| --- | --- |
| System | Linux with systemd. Ubuntu 24.04 LTS on x86_64 is tested. Debian, Rocky, RHEL, Fedora and aarch64 may work but are not tested |
| Access | `sudo` or root |
| polkit (`polkitd`) | Needed to update from the web page |
| Port 8080 (TCP) | Web page and API. Listens on this machine only. Users reach it through a [reverse proxy](reverse-proxy.md) |
| Port 7443 (TCP) | Game hosts connect here, so they must be able to reach it |

## Install

1. [Download and check](download-and-verify.md) `gameweaver-server-<X.Y.Z>-x86_64-unknown-linux-musl.tar.gz`
2. Unpack it:

   ```bash
   tar -xzf gameweaver-server-<X.Y.Z>-x86_64-unknown-linux-musl.tar.gz
   ```

3. Go into the folder:

   ```bash
   cd gameweaver-server-<X.Y.Z>-x86_64-unknown-linux-musl
   ```

4. Install:

   ```bash
   sudo sh install.sh server
   ```

The script says that no signature was checked. That is expected here, because you checked the tarball in step 1.

## Check that it works

```bash
sudo systemctl status gameweaver-server
```

The service is `active (running)`.

```bash
curl -fsS http://127.0.0.1:8080/healthz
```

The command ends without an error.

## Next steps

1. [Create the first admin](getting-started.md)
2. Set up a [reverse proxy](reverse-proxy.md) with HTTPS
3. [Install Woven](install-woven.md) on your game hosts

## Install from a .deb or .rpm package

1. [Download and check](download-and-verify.md) the server package and the `gameweaver-update-helper` package. Keep `SHA256SUMS` and `SHA256SUMS.minisig2` next to them
2. On RPM systems, [check the signing key](download-and-verify.md#check-an-rpm-signing-key) and import it:

   ```bash
   sudo rpm --import RPM-GPG-KEY-gameweaver
   ```

3. Install both packages. Debian and Ubuntu:

   ```bash
   sudo apt install ./gameweaver-update-helper-<X.Y.Z>-amd64.deb ./gameweaver-server-<X.Y.Z>-amd64.deb
   ```

   Rocky, RHEL and Fedora:

   ```bash
   sudo dnf install ./gameweaver-update-helper-<X.Y.Z>-x86_64.rpm ./gameweaver-server-<X.Y.Z>-x86_64.rpm
   ```

4. Edit `/etc/gameweaver/server.toml` if you need to, then start the server. The package does not start it:

   ```bash
   sudo systemctl start gameweaver-server
   ```

5. Keep the package, so a later update can roll back:

   ```bash
   sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component server --package ./gameweaver-server-<X.Y.Z>-amd64.deb --sums ./SHA256SUMS
   ```

Use one method per machine: package or tarball, not both.

## Other ways to run the script

Without the unpacked folder next to it, `install.sh` downloads its own release, checks it and installs it. Copy the script out of the tarball to another folder and run `sudo sh install.sh server`. This needs `curl` and `sha256sum`.

| Option | Does |
| --- | --- |
| `--version <X.Y.Z>` | Downloads and installs that release |
| `--from-file <tarball>` | Installs your file. No signature is checked. Use it for development builds |
| `--verifier <path>` | Uses this signature checker. It must belong to the script's release |
| `--minisign <path>` | Uses minisign 2.0 or newer |
| `--registry-base <url>` | Downloads from this address only: a GitLab generic package registry or a `.../releases/download` address |

The script downloads from GitHub. It uses GitLab only when GitHub gives no usable answer: no connection, a timeout, a broken download or an HTTP error. A failed check stops the install. See [troubleshooting](troubleshooting.md#an-install-fails).

## Where files live

| What | Location |
| --- | --- |
| Programs, tarball | `/opt/gameweaver`, with `gw-server` linked into `/usr/local/bin` |
| Programs, package | `/usr/bin/gw-server`, `/usr/libexec/gameweaver` |
| Settings | `/etc/gameweaver/server.toml`, see [configuration](configuration.md) |
| Key-encryption key | `/etc/gameweaver/kek`. [Back it up](backup-and-recovery.md) |
| Data | `/var/lib/gameweaver` |
| Logs | `journalctl -u gameweaver-server`, or the folder in `log.dir` |

Restart the server after you change the settings file:

```bash
sudo systemctl restart gameweaver-server
```

The service restarts a server that stops answering for 90 seconds.

## Upgrade

Use **Admin > Updates** in the web page, see [updates](updates.md). To upgrade by hand:

- Tarball: run the four [install](#install) steps with the new release
- Package: install the newer packages the same way, then run the `seed-package` command for the new package

Settings, key and data are kept.

## Uninstall

For a tarball install, run this in the unpacked folder:

```bash
sudo sh uninstall.sh server
```

Settings, key and data are kept. `--purge` deletes them after asking. `--dry-run` only shows what would be removed.

For a package install, use `apt remove` or `dnf remove`. Settings, key and data are kept.

Unsigned development `.rpm` packages cannot be updated from the web page on Fedora. Install them by hand with `dnf install`.

Back to the [user guide](README.md).
