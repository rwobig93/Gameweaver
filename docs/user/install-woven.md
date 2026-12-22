# Install Woven on a game host

Audience: people who install and run Gameweaver.

Woven (`gw-woven`) runs as a service on every game host. It connects out to the server, so the host needs no inbound ports. On Windows the `install.ps1` script from the release zip installs it (see [Install Woven on Windows](#install-woven-on-windows)); the Linux tarball is installed with `install.sh` (see [Install Woven on Linux](#install-woven-on-linux)) and Debian- and RPM-family hosts can use the packages (see [Install Woven from a package](#install-woven-from-a-package)); on Windows you can also use the guided setup program (see [Install Woven with the setup program](#install-woven-with-the-setup-program)). This page covers installing and enrolling a host with a token from the server, then running and managing the service.

Game servers run outside the Woven service, so stopping, restarting or updating Woven does not stop them.

## Before you install

| Need | Detail |
| --- | --- |
| System | Ubuntu 24.04 LTS on x86_64 and Windows 11 on x64 are tested; other systemd distributions, aarch64 and Windows on ARM are best effort |
| Access | root on Linux, an elevated PowerShell on Windows |
| Network | An outbound connection from the host to the server's Woven port (TCP 7443 by default). The host needs no inbound ports for Woven itself |
| Game ports | Open the ports of your game servers in the host's firewall yourself; Gameweaver never changes a firewall. The server's port test lists the commands (see [game servers](game-servers.md#ports-and-firewall)) |
| Steam games on Linux | SteamCMD needs 32-bit libraries; see [game servers](game-servers.md) (error `steamcmd_missing_libraries`) for the packages |
| Minecraft and other Java games | Java on the host; Woven does not bundle it (see [manual games](manual-games.md#example-minecraft-java-edition)) |

## Enroll a host

Enrollment connects a host to the server. An account with the `host.enroll` permission creates a one-time token on the server, and the host trades that token for its own certificate with `gw-woven enroll`.

Before you create a token, set `woven.public_host` in the [server configuration](configuration.md) to the name hosts use to reach the server. Without it, and without a public URL to fall back on, creating a token fails with `woven_public_host_unset`. Hosts connect to the Woven listener (`woven.bind`, port 7443 by default), so that port must be reachable from the host.

In the web app, open **Hosts** and choose **Add host**; the dialog creates the token, shows the commands to copy and waits for the host to connect (see [hosts](hosts.md)). The same token can be created through the API with `POST /api/v1/hosts/enrollments`. It asks for a fresh second factor (`auth.stepup.hosts`). The body is optional:

| Field | Meaning |
| --- | --- |
| `label` | Up to 64 characters; becomes the host's name. The host's own name is used when empty |
| `ttl_minutes` | How long the token works, 1 to 1440; 30 when omitted |

The response is shown once and is not stored in readable form, so copy it before you leave. It holds:

- `token` - 64 hex characters that work once
- `expires_at` - the token is refused at or after this time
- `server_url` - where the host reaches the server
- `ca_sha256` - the fingerprint of the server's Woven certificate authority; the host trusts the server only when its certificate chains to this key
- `commands.linux` (tarball or `install.sh`), `commands.linux_package` (deb or rpm package) and `commands.windows` - the enrollment command for each install

The commands have this shape, with the values filled in for you:

```bash
/opt/gameweaver/bin/gw-woven enroll --server <server> --token <token> --ca-sha256 <fingerprint>
```

On Windows the command starts with `& "$env:ProgramFiles\Gameweaver\Woven\gw-woven.exe"`, the path `install.ps1` installs to. Run it on the host with `sudo` on Linux, or from an elevated PowerShell on Windows, so the identity files go to the Woven service account. On Linux the `gameweaver-woven` account must exist first; enrollment stops if it does not.

A token on the command line can end up in the shell history. To keep it out, put the token in a file and use `--token-file` in place of `--token`, or leave both out and paste the token when asked. `--token-file -` reads it from standard input:

```bash
sudo /opt/gameweaver/bin/gw-woven enroll --server <server> --token-file /root/woven-token --ca-sha256 <fingerprint>
```

Delete the token file afterwards; Woven never stores the token.

Woven checks the server's certificate authority against `--ca-sha256` before it sends anything, so a wrong fingerprint or a server in the middle never sees the token. On success it prints the host's id and the server:

```text
Enrolled as host 0193f1c2-... with https://gw.example.test:7443
```

A running Woven service picks the new identity up within 10 seconds and connects; otherwise start it with `gw-woven service start`. A host that is already enrolled refuses to enroll again; add `--force` to replace its identity, then remove the old host on the server. If enrollment or the connection fails, see [troubleshooting](troubleshooting.md).

Keep the token private until it is used. A token that is wrong, already used, expired or created by a disabled account is refused with the same `enrollment refused` answer, so a failed attempt tells nothing about the token. One account can have at most 20 unused tokens; past that, creating another fails with `enroll_token_limit` until some expire.

After enrollment the host holds a certificate that is valid for 90 days. Woven asks the server for a new one, with a new key, once two thirds of that time has passed; the old certificate stays valid until it expires.

### Disable or remove a host

An account with `host.manage` on the host can cut it off:

- Disable (`POST /api/v1/hosts/<id>/disable`) revokes the host's certificates and closes its connection. A disabled host cannot reconnect and must be enrolled again with a new token.
- Remove (`DELETE /api/v1/hosts/<id>`) does the same, then deletes the host and the grants on it. It asks for a fresh second factor (`auth.stepup.hosts`).

Revocation takes effect at once, even though the host's certificate has not expired.

Creating a token, enrollment, renewal, disabling and removing a host are all recorded in the [audit log](audit.md). Tokens never appear in it.

## Install Woven from the server

Every server carries the signed Woven installers of its own release, so a new host can install Woven straight from the server instead of the release page. After you create a token, the **Add host** dialog shows a **From this server** section for Linux and Windows with two methods. Both need `host.enroll` and the server's Woven bundle to be verified; otherwise the section says why it is unavailable (see [updates](updates.md#woven-updates-for-hosts)).

`install.sh` (Linux) and `install.ps1` (Windows) work as described here. `install.sh` needs root, `curl` 7.55 or newer, `openssl` and `sha256sum` on the host; Ubuntu 24.04 has all of them.

### Install script

Download the install script (`install.sh` or `install.ps1`) from the dialog, copy it to the host and run the command the dialog shows. It names the server and the fingerprint of the server's certificate authority, never the token:

```bash
sudo sh install.sh woven --server https://gw.example.test:7443 --ca-sha256 <fingerprint>
```

```powershell
.\install.ps1 -Component woven -Server https://gw.example.test:7443 -CaSha256 <fingerprint>
```

Add `--kind deb` or `--kind rpm` (`-Kind nsis` on Windows, which runs the guided setup silently) for a package install (the script installs the Woven and update helper packages in one `apt-get` or `dnf` call, which needs polkit from the configured repositories, then has the update helper keep the verified Woven package so later updates can [roll back](updates.md#keep-the-installed-package-for-rollbacks)); `-Kind zip` is the default on Windows. With `-Kind nsis` the setup also keeps the verified Woven setup for rollbacks, from the manifest the script checked. The script asks for the one-time token with a hidden prompt; for unattended runs set `GW_ENROLL_TOKEN` instead. The token is never a parameter, so it does not appear in the process list, the console or a transcript; `-NoEnroll` (`--no-enroll` on Linux) installs without enrolling and `-Yes` (`--yes`) skips the confirmation. It then:

1. Connects to the Woven listener over TLS 1.3 and checks that the server's certificate chains to a certificate authority with the fingerprint (and matches the host name) before it sends the token. Windows PowerShell 5.1 and PowerShell 7 both work
2. Downloads the signed bundle manifest (`woven-bundle.json` and `woven-bundle.json.minisig2`), the signature checker and the package from `GET /woven/v1/install/files/<name>`, sending the token only in the `Authorization` header
3. Checks the manifest signature with its own built-in release keys, and the size and SHA-256 of the package, before it installs anything
4. Enrolls the host, which uses up the token

Downloads do not use up the token: it still enrolls exactly one host and keeps its lifetime. One token allows at most 32 download requests (a full run makes four to six); after that the server answers as for a used token. Each address may make 30 download requests a minute.

No minisign is needed. On Linux, `--verifier <path>` names a checker and `--minisign <path>` minisign 2.0 or newer. The script checks signatures with the checker (`gw-verify`) bundled with the same server, and runs it only when its SHA-256 matches the value stamped into the script. A script from another release cannot use this server's checker: it fetches its own release's checker from the internet, or uses minisign 2.0 or newer when installed, and otherwise stops with a version-mismatch message. Download the script from the same dialog to avoid that.

### Offline copy

For a host without access to the server's Woven port, pick **Offline copy**. Download the package for the host's install kind and system, the install script, the checker for that system and both manifest files, put them in one folder on the host and run the command shown, for example:

```bash
sudo sh install.sh woven --from-file gameweaver-woven-1.3.0-x86_64-unknown-linux-musl.tar.gz --bundle-manifest woven-bundle.json --server https://gw.example.test:7443 --ca-sha256 <fingerprint>
```

The dialog lists the SHA-256 of each file so you can compare them after copying. On Linux the script finds the file in the signed manifest by its size and SHA-256 and refuses a file that has no entry; with `--server` and `--ca-sha256` it enrolls afterwards, without them it only installs. A `.deb` or `.rpm` also needs `--helper-file <update helper package>` from the same bundle; the update helper then keeps the package for rollbacks, checked against the same manifest. Without `--bundle-manifest` the script installs the package as given and tells you the command that keeps it.

### Which script to trust

The script checks the packages it installs, but the script itself is only as trustworthy as where it came from. A script downloaded from a server that an attacker controls could be altered. When you do not trust the server, download the script from the release page and check it against the release's signed `SHA256SUMS` instead.

## Install Woven on Linux

Ubuntu 24.04 LTS on x86_64 is the tested platform; other systemd distributions and aarch64 are best effort. The tarball installer needs root, systemd and polkit (`polkitd`). To install from the server instead, see [Install Woven from the server](#install-woven-from-the-server). To install from the release, download `gameweaver-woven-<version>-<target>.tar.gz`, `SHA256SUMS` and `SHA256SUMS.minisig2` and check them as described for the server in [install the server on Linux](install-server-linux.md#download-and-check-the-release), then:

```bash
tar -xzf gameweaver-woven-<version>-x86_64-unknown-linux-musl.tar.gz
cd gameweaver-woven-<version>-x86_64-unknown-linux-musl
sudo sh install.sh woven
```

Run on its own, outside the unpacked folder, `sudo sh install.sh woven` downloads the release and verifies it; `--version <X>` picks another release and `--from-file <tarball>` installs a file as given (nothing checks its signature, and the script says so). The script:

1. Creates the accounts `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam` (no login shell) and adds `gameweaver-woven` to the group `gameweaver-game`
2. Installs `gw-woven`, `gw-shim` and the update helper below `/opt/gameweaver` (root owned, never writable by the service accounts), links `gw-woven` into `/usr/local/bin` and writes `/opt/gameweaver/install-kind`
3. Installs the units `gameweaver-woven.service`, `gw-game@.service`, `gw-steam.socket` and `gw-steam@.service`, the update helper unit, and the polkit rules that let Woven manage only `gw-game@` units and start only its own update helper
4. Writes `/etc/gameweaver-woven/woven.toml` from the example when none exists (root owns the folder; Woven can read the file but never change it) and creates `/srv/gameweaver-woven/servers`
5. Enables and starts `gameweaver-woven` and `gw-steam.socket`

Then enroll the host with the command from the server's **Add host** dialog (**Installed from** set to **Tarball or install script**); it starts with `/opt/gameweaver/bin/gw-woven` and needs `sudo`. Upgrading is running the script again with the new tarball: it keeps `woven.toml`, replaces binaries by rename and restarts only `gameweaver-woven`. Game servers run in their own `gw-game@` units and keep running with the same process. Remove Woven with the `uninstall.sh` from the tarball:

```bash
sudo sh uninstall.sh woven
```

It lists the running game server units, asks before stopping them, removes the units, rules and binaries, and keeps data and configuration. `--purge` also deletes data, the game servers folder, configuration and the three accounts after listing them and asking (`--yes` skips the questions); `--dry-run` only prints what would be removed.

## Install Woven from a package

For Ubuntu 24.04 and other Debian- or RPM-family hosts, the release offers `gameweaver-woven-<version>-<arch>.deb` or `.rpm` and the matching `gameweaver-update-helper` package (the same file the server package needs). Ubuntu 24.04 on x86_64 is the tested platform; rpm and arm64 packages are best effort. Check the files against the release's signed `SHA256SUMS` first (see [install the server on Linux](install-server-linux.md#download-and-check-the-release)) and keep `SHA256SUMS` and `SHA256SUMS.minisig2` next to them; the `.deb` packages are not signed, release `.rpm` packages are to be GPG-signed. Woven needs `polkitd`, which the package pulls in.

```bash
sudo apt install ./gameweaver-update-helper-<version>-amd64.deb ./gameweaver-woven-<version>-amd64.deb
```

```bash
sudo dnf install ./gameweaver-update-helper-<version>-x86_64.rpm ./gameweaver-woven-<version>-x86_64.rpm
```

A server also carries these packages for its release, so [Install Woven from the server](#install-woven-from-the-server) with `--kind deb` or `--kind rpm` does the download, the check and this install in one step.

The package creates the accounts `gameweaver-woven`, `gameweaver-game` and `gameweaver-steam`, the configuration `/etc/gameweaver-woven/woven.toml` and `/srv/gameweaver-woven/servers`, and enables `gameweaver-woven` without starting it. Enroll the host with the command from the server's **Add host** dialog, choosing **deb or rpm package** under **Installed from** so the command starts with `/usr/bin/gw-woven`, then start the service:

```bash
sudo /usr/bin/gw-woven enroll --server <url> --ca-sha256 <fingerprint>
sudo systemctl start gameweaver-woven
```

So that Woven updates from the server can roll back, keep the installed package for the update helper, which checks it against the signed `SHA256SUMS` first (`install.sh --kind deb|rpm` does this for you; see [updates](updates.md#keep-the-installed-package-for-rollbacks)):

```bash
sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component woven --package ./gameweaver-woven-<version>-amd64.deb --sums ./SHA256SUMS
```

Run it again after upgrading the packages by hand.

Programs live in `/usr/bin/gw-woven` and `/usr/libexec/gameweaver`; everything else is where [Where Woven keeps its files](#where-woven-keeps-its-files) says. Upgrading (installing the newer packages, or from the server's **Admin > Updates**) keeps `woven.toml`, restarts only `gameweaver-woven` and leaves game servers running with the same process. Removing the packages stops Woven and, after listing them, every running game server unit; configuration, data and the accounts stay. Do not mix a package and a tarball install on one host.

## Install Woven on Windows

Windows 11 on x64 is the tested platform; Windows on ARM is built and best effort. Use an elevated Windows PowerShell 5.1 or PowerShell 7 prompt. Binaries are not code signed: read [the SmartScreen, hash and signature checks](install-server-windows.md#download-and-check-the-release) before you run anything, and the notes there on Smart App Control and application control.

Unzip `gameweaver-woven-<version>-<target>.zip` and run from that folder:

```powershell
.\install.ps1 -Component woven
```

`-ZipPath <zip>` installs a zip you already have, as given and without a signature check, which is how a development build is installed. To install from your own server instead, with the command and fingerprint the **Add host** dialog shows, see [Install Woven from the server](#install-woven-from-the-server).

The script installs `gw-woven.exe`, `gw-shim.exe` and the update helper into `%ProgramFiles%\Gameweaver\Woven` and registers the `GameweaverWoven` service. It also:

- creates the local accounts `gameweaver-game` and `gameweaver-steam` with random passwords that are never shown, and grants them the "Log on as a batch job" right
- grants Woven's service account the two rights it needs to start processes as the game account, "Replace a process level token" and "Adjust memory quotas for a process"
- runs `gw-woven service prepare`, which creates and secures the game account's folders and stores the two passwords encrypted for this computer in `%ProgramData%\Gameweaver\Woven\state`
- starts the service

The service account has read and execute access to the install folder and nothing more, so a compromised Woven cannot replace its own program files. Then enroll the host with the command from the **Add host** dialog.

Upgrade by running the script again with the new release. It stops only the Woven service, replaces the program files, adds the new update helper beside the old one and starts the service again. Running game servers keep running with the same process ids, because their supervisors run from their own copies of `gw-shim.exe` in the Woven state folder. Configuration, host identity and accounts are kept.

Remove it with `uninstall.ps1`:

```powershell
.\uninstall.ps1 -Component woven
```

The script lists the game server processes it finds below `%ProgramData%\Gameweaver\Woven` and stops them after asking (`-Force` skips the question), then removes both services and the program files. Data and the host identity are kept; `-Purge` also deletes `%ProgramData%\Gameweaver\Woven`, including every game server's files, and the two accounts. Back up what you want to keep first.

## Install Woven with the setup program

Each release offers `gameweaver-woven-<version>-x86_64-setup.exe` (`-aarch64-setup.exe` for Windows on ARM, best effort) next to the zips; the server also serves it to new hosts (see [Install Woven from the server](#install-woven-from-the-server)). It installs what `install.ps1` installs: the program files below `%ProgramFiles%\Gameweaver\Woven`, the `GameweaverWoven` service, the update helper service and the `gameweaver-game` and `gameweaver-steam` accounts. Pre-releases have no setup program; use the zip.

Check the setup file against `SHA256SUMS` and the signature first, as [the server page](install-server-windows.md#download-and-check-the-release) describes for the zip. The file is unsigned, so SmartScreen shows "Windows protected your PC": choose **More info** and then **Run anyway** once the checks passed. Windows asks for administrator approval.

Run it by double-clicking, or unattended from an elevated prompt:

```powershell
.\gameweaver-woven-<version>-x86_64-setup.exe /S
```

`/D=<folder>` (last option, no quotes) names another install folder, which stops the update helper from updating Woven; keep the default. Exit codes: 0 done, 2 an older version than the installed one, 3 the wrong Windows architecture, 5 a failed step, 6 another install in that folder (for example one made with `install.ps1`), 7 the service did not start. Then enroll the host with the command from the **Add host** dialog.

**Upgrade** by running a newer setup file. It stops only the Woven service, replaces the program files, adds the new update helper beside the old one and starts the service; game servers keep running with the same process ids. A setup older than the installed version is refused unless you add `/ALLOWDOWNGRADE=1`. To let the next update roll back, keep `SHA256SUMS` and `SHA256SUMS.minisig2` in the setup file's folder (or name the server's signed `woven-bundle.json` with `/SEEDMANIFEST=<path>`): the setup has the update helper keep itself as the rollback source, see [updates](updates.md#keep-the-installed-package-for-rollbacks).

**Uninstall** from **Settings > Apps > Installed apps** (Gameweaver Woven) or `%ProgramFiles%\Gameweaver\Woven\uninstall.exe`. If game servers are running it lists them and stops them only after you confirm; `uninstall.exe /S` refuses to continue unless you add `/STOPSERVERS=1`. The configuration, host identity and game servers' files stay unless you agree to delete them (`/S /PURGE=1` unattended), which also removes the two accounts.

## Update Woven

By default a host updates to the Woven version bundled with the server, so the hosts and the server need no internet access for it. An admin can set `updates.woven_source` to `release` to follow the latest release instead, turn on the release fallback for hosts the bundle cannot serve, and turn on automatic updates. Updates keep game servers running. See [updates](updates.md#woven-updates-for-hosts) and [hosts](hosts.md).

## Where Woven keeps its files

| What | Linux | Windows |
| --- | --- | --- |
| Config file | `/etc/gameweaver-woven/woven.toml` | `%ProgramData%\Gameweaver\Woven\woven.toml` |
| State and host identity | `/var/lib/gameweaver-woven` | `%ProgramData%\Gameweaver\Woven\state` |
| Logs | the journal (`journalctl -u gameweaver-woven`) | `%ProgramData%\Gameweaver\Woven\logs`, one file per day, 14 kept |
| Game servers (default) | `/srv/gameweaver-woven/servers` | `%ProgramData%\Gameweaver\Woven\servers` |
| Backups (default) | `/var/lib/gameweaver-woven/backups` | `%ProgramData%\Gameweaver\Woven\backups` |

Woven reads the config file at start-up and never writes it. Every key is optional; the commented reference is [woven.example.toml](../../crates/gw-woven/config/woven.example.toml). An unknown key or an invalid value stops Woven with the key name in the error.

## Manage the service on Linux

The installer (the tarball's `install.sh`, or a package) installs the `gameweaver-woven.service` unit and the `gameweaver-woven` account. Woven runs as that account, never as root.

Start the service:

```bash
sudo systemctl enable --now gameweaver-woven
```

Stop it:

```bash
sudo systemctl stop gameweaver-woven
```

Show its state:

```bash
gw-woven service status
```

`gw-woven service start|stop|status` call `systemctl` for you. Read the log:

```bash
journalctl -u gameweaver-woven
```

Keep the config file owned by root and readable by the service only:

```bash
sudo chown root:gameweaver-woven /etc/gameweaver-woven/woven.toml
```

```bash
sudo chmod 0640 /etc/gameweaver-woven/woven.toml
```

The unit is sandboxed: Woven cannot write `/etc`, `/usr` or `/opt`, has no capabilities and writes no core dumps.

## Manage the service on Windows

Run these commands from an elevated PowerShell, using `gw-woven.exe` from its installed location under `Program Files`. The service runs that exact file, so keep it in a folder only administrators can change.

Register the service:

```powershell
gw-woven service install
```

This creates the `GameweaverWoven` service. It runs as the virtual account `NT SERVICE\GameweaverWoven`, not as LocalSystem, starts automatically after boot (delayed start), and restarts after a failure: after 10 s, then 30 s, then 60 s. When Windows shuts down, the service gets up to 3 minutes to stop the game servers gracefully first. A service registered by an older version gets this only after `gw-woven service uninstall` and `install` again. It also creates `%ProgramData%\Gameweaver\Woven` with access for SYSTEM, Administrators and the Woven service only; Woven can read the config file but not change it.

If `%ProgramData%\Gameweaver` or `%ProgramData%\Gameweaver\Woven` already exists and is owned by an account other than SYSTEM or Administrators, the install stops. Remove the folder, or take ownership of it as an administrator, then run the install again.

Start the service and wait until it runs:

```powershell
gw-woven service start
```

Stop it and wait until it stopped:

```powershell
gw-woven service stop
```

Show its state, account and binary:

```powershell
gw-woven service status
```

Remove the service:

```powershell
gw-woven service uninstall
```

Uninstall stops and removes the service but keeps `%ProgramData%\Gameweaver\Woven`, including the host identity, so a reinstall reconnects as the same host.

`gw-woven service prepare` is part of the install: it reads the two account passwords from standard input and sets up the game account's folders. Run it by hand only on a development host.

Stopping the service does not stop game servers; they keep running and Woven re-attaches to them when it starts again.

## Accounts for game servers

Game servers never run as Woven's account; see [how game servers are isolated](security.md#how-game-servers-are-isolated). The installer sets this up; on a development host do it by hand.

| Created | Linux | Windows |
| --- | --- | --- |
| Game account | system user and group `gameweaver-game`, no login | local user `gameweaver-game` with a generated password and the "Log on as a batch job" right |
| Woven's grants | member of `gameweaver-game`; a polkit rule allowing start, stop and kill of `gw-game@<server>.service` only | "Replace a process level token" and "Adjust memory quotas for a process"; the game password, encrypted for this computer, in the state folder |
| Unit and supervisor | `gw-game@.service` in `/etc/systemd/system`, `gw-shim` in `/opt/gameweaver/libexec` | `gw-shim.exe` next to `gw-woven.exe`; Woven copies it into `runtime\shim` |
| Folders | servers folder owned by Woven, group `gameweaver-game`, mode 2750 | servers, backups and `runtime` folders with their own permissions |
| SteamCMD | system user `gameweaver-steam` (its unit adds the `gameweaver-game` group), `gw-steam.socket` and `gw-steam@.service`, and `/var/lib/gameweaver-steam` from `gameweaver-steam.conf` in `tmpfiles.d` | local user `gameweaver-steam` with a generated password and "Log on as a batch job"; its folders and an entry on the servers folder (`prepare_steam_layout`) |

Woven runs a game's Java, PowerShell or bash launcher only from an absolute path, never by searching `PATH`. The defaults are `/usr/bin/java`, `/usr/bin/pwsh` and `/usr/bin/bash` on Linux and Windows PowerShell on Windows; set others in `woven.toml`:

```toml
[runtime.interpreters]
java = "C:/Program Files/Eclipse Adoptium/jdk-21/bin/java.exe"
```

### Set up a Linux host by hand

Run from a checkout with the built `gw-shim`:

```bash
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin gameweaver-game
sudo usermod -aG gameweaver-game gameweaver-woven
sudo install -D -m 0755 target/release/gw-shim /opt/gameweaver/libexec/gw-shim
sudo install -m 0644 packaging/systemd/gw-game@.service /etc/systemd/system/gw-game@.service
sudo install -m 0644 packaging/linux/polkit/50-gameweaver-woven.rules /etc/polkit-1/rules.d/50-gameweaver-woven.rules
sudo install -d -m 0755 /srv/gameweaver-woven
sudo install -d -o gameweaver-woven -g gameweaver-game -m 2750 /srv/gameweaver-woven/servers
sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin gameweaver-steam
sudo install -m 0644 packaging/systemd/gw-steam.socket packaging/systemd/gw-steam@.service /etc/systemd/system/
sudo install -m 0644 packaging/linux/tmpfiles.d/gameweaver-steam.conf /etc/tmpfiles.d/gameweaver-steam.conf
sudo systemd-tmpfiles --create /etc/tmpfiles.d/gameweaver-steam.conf
sudo systemctl daemon-reload
sudo systemctl restart gameweaver-woven
```

Then enable the SteamCMD socket, which Woven connects to for every Steam download:

```bash
sudo systemctl enable --now gw-steam.socket
```

`systemctl restart` picks up the new group. Check that the template loads:

```bash
systemd-analyze verify /etc/systemd/system/gw-game@.service
```

Change limits for every server, or for one server, with a drop-in, then reload:

```bash
sudo systemctl edit gw-game@.service
```

```ini
[Service]
MemoryMax=8G
CPUQuota=400%
TimeoutStopSec=150s
```

`TimeoutStopSec` must be at least the longest stop timeout of any server plus 15 s; Woven refuses to start a server that does not fit and names this setting. A servers folder outside `/srv/gameweaver-woven` also needs `ReadWritePaths=` in drop-ins for `gw-game@.service`, `gw-steam@.service` and `gameweaver-woven.service`.

### Set up a Windows host by hand

The installer creates the account, grants the rights, stores the password and sets the folder permissions. Woven cannot start game servers until that is done; there is no manual equivalent for storing the password yet.

## Run Woven in the foreground

For troubleshooting, run Woven in a terminal instead of as a service. It logs to the terminal; press Ctrl+C to stop it. Stop the service first.

```bash
gw-woven run --console
```

## Check the setup

`diagnose` prints the paths, the configuration, whether the host identity is protected, the enrolled server and certificate, whether the server accepts the host, and the state of its connection. It never prints keys or tokens, and it exits non-zero when a check fails.

```bash
gw-woven diagnose
```

On Windows run it from an elevated PowerShell, because only the service and Administrators can read the state folder. For what each check means and how to fix a failed one, see [troubleshooting](troubleshooting.md).

## How the host identity is protected

Enrollment stores the host's private key, certificate and CA bundle in the `identity` folder of the state directory. On Linux the files are mode 0600 and owned by `gameweaver-woven`; on Windows only SYSTEM, Administrators and the Woven service can open them.

Woven checks this every time it starts. If another account can read the key, for example after a copy or a permission change, Woven refuses to start and names the file. Restore the permissions, for example:

```bash
sudo chmod 0600 /var/lib/gameweaver-woven/identity/client.key
```

Back to the [user guide](README.md).
