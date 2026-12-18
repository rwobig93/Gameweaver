# Install Woven on a game host

Audience: people who install and run Gameweaver.

Woven (`gw-woven`) runs as a service on every game host. It connects out to the server, so the host needs no inbound ports. The installers and the enrolment command are coming soon; this page covers running and managing the service once the binary is installed.

Game servers run outside the Woven service, so stopping, restarting or updating Woven does not stop them.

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

This creates the `GameweaverWoven` service. It runs as the virtual account `NT SERVICE\GameweaverWoven`, not as LocalSystem, starts automatically after boot (delayed start), and restarts after a failure: after 10 s, then 30 s, then 60 s. It also creates `%ProgramData%\Gameweaver\Woven` with access for SYSTEM, Administrators and the Woven service only; Woven can read the config file but not change it.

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

## Run Woven in the foreground

For troubleshooting, run Woven in a terminal instead of as a service. It logs to the terminal; press Ctrl+C to stop it. Stop the service first.

```bash
gw-woven run --console
```

## Check the setup

`diagnose` prints the paths, the configuration, whether the host identity is protected, and whether the server address answers. It never prints keys or tokens, and it exits non-zero when a check fails.

```bash
gw-woven diagnose
```

On Windows run it from an elevated PowerShell, because only the service and Administrators can read the state folder.

## How the host identity is protected

Enrolment stores the host's private key, certificate and CA bundle in the `identity` folder of the state directory. On Linux the files are mode 0600 and owned by `gameweaver-woven`; on Windows only SYSTEM, Administrators and the Woven service can open them.

Woven checks this every time it starts. If another account can read the key, for example after a copy or a permission change, Woven refuses to start and names the file. Restore the permissions, for example:

```bash
sudo chmod 0600 /var/lib/gameweaver-woven/identity/client.key
```

Back to the [user guide](README.md).
