# Install Woven on a game host

Audience: people who install and run Gameweaver.

Woven (`gw-woven`) runs as a service on every game host. It connects out to the server, so the host needs no inbound ports. The installers are coming soon. This page covers enrolling a host with a token from the server, then running and managing the service once the binary is installed.

Game servers run outside the Woven service, so stopping, restarting or updating Woven does not stop them.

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
- `commands.linux` and `commands.windows` - the enrollment command for each system

The commands have this shape, with the values filled in for you:

```bash
gw-woven enroll --server <server> --token <token> --ca-sha256 <fingerprint>
```

On Windows the command starts with `gw-woven.exe`. Run it on the host with `sudo` on Linux, or from an elevated PowerShell on Windows, so the identity files go to the Woven service account. On Linux the `gameweaver-woven` account must exist first; enrollment stops if it does not.

A token on the command line can end up in the shell history. To keep it out, put the token in a file and use `--token-file` in place of `--token`, or leave both out and paste the token when asked. `--token-file -` reads it from standard input:

```bash
sudo gw-woven enroll --server <server> --token-file /root/woven-token --ca-sha256 <fingerprint>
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

The package installs the `gameweaver-woven.service` unit and the `gameweaver-woven` account; packages are coming soon. Woven runs as that account, never as root.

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
