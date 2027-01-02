# Install the server on Windows

Audience: people who install and run Gameweaver.

This page installs the Gameweaver server as a Windows service, from the release zip or with the setup program.

## Requirements

| Need | Detail |
| --- | --- |
| System | Windows 11 on x64 is tested. Windows on ARM may work but is not tested |
| Access | PowerShell 5.1 or 7 opened with **Run as administrator** |
| Port 7080 (TCP) | Web page and API. Listens on this machine only. Users reach it through a [reverse proxy](reverse-proxy.md) |
| Port 7443 (TCP) | Game hosts connect here. The installer can add the firewall rule |

## Install

1. [Download and check](download-and-verify.md) `gameweaver-server-<X.Y.Z>-x86_64-pc-windows-msvc.zip`
2. Unzip it and open an elevated PowerShell in that folder
3. Run:

   ```powershell
   .\install.ps1 -Component server
   ```

4. Answer the firewall question. Answer yes if game hosts are other machines

The script downloads the release again, checks the signature and installs it.

## Check that it works

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" service status
```

```powershell
curl.exe -fsS http://127.0.0.1:7080/healthz
```

The second command ends without an error.

## Next steps

1. [Create the first admin](getting-started.md)
2. Set up a [reverse proxy](reverse-proxy.md) with HTTPS
3. [Install Woven](install-woven.md) on your game hosts

## Install with the setup program

1. [Download and check](download-and-verify.md) `gameweaver-server-<X.Y.Z>-x86_64-setup.exe`. Keep `SHA256SUMS` and `SHA256SUMS.minisig2` in the same folder, so a later update can roll back
2. Run it. See [Windows warnings](download-and-verify.md#windows-warnings)
3. Choose the default folder and whether to open the firewall (off by default)

Pre-releases have no setup program. Use the zip.

Unattended install, from an elevated prompt:

```powershell
.\gameweaver-server-<X.Y.Z>-x86_64-setup.exe /S /FIREWALL=1
```

| Option | Does |
| --- | --- |
| `/S` | No windows |
| `/FIREWALL=1` | Adds the firewall rule for port 7443 |
| `/D=<folder>` | Another install folder. Must be last, without quotes. It must be new or empty, on a local drive, and only administrators may be able to change the folders above it. The server cannot update itself from another folder |
| `/ALLOWDOWNGRADE=1` | Allows an older version than the installed one |

Exit codes: 0 done, 2 newer version installed, 3 wrong Windows architecture, 5 a step failed, 6 another install (for example from `install.ps1`) or a folder that cannot be used, such as one with other files, 7 the service did not start.

## Options of install.ps1

| Option | Does |
| --- | --- |
| `-Version <X.Y.Z>` | Installs that release |
| `-ZipPath <zip>` | Installs your file. No signature is checked. Use it for development builds |
| `-Verifier <path to gw-verify.exe>` | Uses this signature checker. It must belong to the script's release |
| `-Minisign <path>` | Uses minisign 2.0 or newer |
| `-OpenFirewall` | Adds the firewall rule without asking |

The script downloads from GitHub. It uses GitLab only when GitHub gives no usable answer: no connection, a timeout, a broken download or an HTTP error. A failed check stops the install. See [troubleshooting](troubleshooting.md#an-install-fails).

## Where files live

| What | Location |
| --- | --- |
| Programs | `%ProgramFiles%\Gameweaver\Server` |
| Settings | `%ProgramData%\Gameweaver\server.toml`, see [configuration](configuration.md) |
| Key-encryption key | `%ProgramData%\Gameweaver\kek`. [Back it up](backup-and-recovery.md) |
| Data | `%ProgramData%\Gameweaver\data` |
| Logs | `%ProgramData%\Gameweaver\logs`, one file per day |

The service is `GameweaverServer`. Stop and start it from an elevated PowerShell:

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" service stop
```

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" service start
```

If the install stops because a file or folder belongs to another account, see [troubleshooting](troubleshooting.md#an-install-fails).

## Upgrade

Use **Admin > Updates** in the web page, see [updates](updates.md). To upgrade by hand, run the [install](#install) steps with the new release, or run the new setup program. Settings, key and data are kept.

## Uninstall

For a zip install, run this in the unzipped folder:

```powershell
.\uninstall.ps1 -Component server
```

Settings, key and data are kept. `-Purge` deletes them after asking.

For a setup install, use **Settings > Apps > Installed apps** and choose Gameweaver Server. It asks whether to delete settings, key and data. The default is to keep them. Files in the install folder that the setup did not install stay there.

Back to the [user guide](README.md).
