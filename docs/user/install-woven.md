# Install Woven on a game host

Audience: people who install and run Gameweaver.

Woven (`gw-woven`) is the service that runs your game servers. Install it on every game host. Game servers keep running when Woven stops, restarts or updates.

## Requirements

| Need | Detail |
| --- | --- |
| System | Ubuntu 24.04 LTS on x86_64 and Windows 11 on x64 are tested. Other systemd systems, aarch64 and Windows on ARM may work |
| Access | root on Linux, an elevated PowerShell on Windows |
| Linux tools | polkit (`polkitd`). The install script also needs `curl` 7.55 or newer, `openssl` and `sha256sum` |
| Network | The host connects out to the server on port 7443 (TCP). It needs no inbound port for Woven |
| Game ports | Open them in the host's firewall yourself. The server's port test lists the commands, see [game servers](game-servers.md#ports-and-firewall) |
| Steam games on Linux | SteamCMD needs 32-bit libraries, see [when an install fails](steam.md#when-an-install-fails) |
| Java games | Install Java on the host, see [manual games](manual-games.md#example-minecraft-java-edition) |

On Windows Server, leave the folder with the game servers out of [Data Deduplication](#data-deduplication-on-windows-server).

On the server, `woven.public_host` must be the name your hosts use to reach it, see [configuration](configuration.md).

## Install Woven with one command

This is the shortest way. **Hosts > Add host** gives you one command that downloads Woven, installs it and configures it, including [enrolling](#enroll-a-host) the host. The command installs the same version as your server.

The dialog has two tabs:

| Tab | The new host downloads from | Use it when |
| --- | --- | --- |
| **From this server** | Your server, on port 7443 | The host needs no internet access |
| **From GitHub or GitLab** | The public release of your server's version | The host can reach GitHub or GitLab, or runs Windows 10 or Server 2019 |

The setting `updates.woven_source` decides which tab is shown first: `server` the first one, `release` the second. Both tabs install your server's version.

1. In the web page open **Hosts**, choose **Add host**, then **Create token**
2. Choose a tab, then **Linux** or **Windows**. On the second tab also choose **GitHub** or **GitLab** under **Download from**
3. Copy the **Install command** and run it on the new host. On Linux, as a user who can use `sudo`. On Windows, in an elevated PowerShell (**Run as administrator**)
4. When the script asks for the enrollment token, copy the **one-time token** from the dialog and paste it. The prompt is hidden
5. Wait for **Connected** in the dialog

![Add host dialog with a new token and the command to run](../images/screenshots/admin-add-host.png)

The command does not contain the token, so the token does not end up in your shell history. The command checks the install script before it runs it, and the script checks the server's certificate authority before it sends the token.

On a Linux system without `sudo`, run the command as root and remove the word `sudo` from it.

### GitHub or GitLab

Both commands download the install script of your server's version and check it in the same way.

| Choice | Release files come from |
| --- | --- |
| **GitHub** | GitHub. The script uses GitLab when GitHub gives no usable answer |
| **GitLab** | GitLab only |

Releases carry the install script from version 0.3.0 on. A development build of the server offers no release command. For a short time after a new release, the GitHub download can be missing; choose **GitLab** then.

### When there is no command

| Case | What to do |
| --- | --- |
| Windows 10 or Server 2019 | **From this server** does not work: the system's `curl` has no TLS 1.3. Use **From GitHub or GitLab**. It should work there, but is untested |
| The server's address is an IPv6 address | There is no one-line command. Set `woven.public_host` to a host name or IPv4 address, or [install from a release](#install-from-a-release) and [enroll by hand](#enroll-a-host) |
| The server is still verifying its Woven bundle | Close the dialog and create a new token in a minute |
| The server has no verified Woven bundle | Use [other ways to install](#install-from-a-release) |

If the token expired or the enrollment failed, see [when the one-line command fails](troubleshooting.md#the-one-line-install-command-fails).

## Install with a downloaded script

Use this to choose packages or the setup program, or to copy the files yourself. In **Hosts > Add host**, create a token and open **Other ways to install**. Under **Download from this server**:

1. Pick the **Method** and the **Install kind**
2. Download `install.sh` (Linux) or `install.ps1` (Windows) and copy it to the host
3. Run the command the dialog shows. Linux:

   ```bash
   sudo sh install.sh woven --server https://gw.example.test:7443 --ca-sha256 <fingerprint>
   ```

   Windows, in an elevated PowerShell:

   ```powershell
   .\install.ps1 -Component woven -Server https://gw.example.test:7443 -CaSha256 <fingerprint>
   ```

4. Paste the token when the script asks for it

The script checks the server's certificate authority before it sends the token. Then it checks the signature and hash of the package, installs it and enrolls the host. This does not work on Windows 10 or Server 2019, for the same TLS reason.

| Option | Does |
| --- | --- |
| `--kind deb` or `--kind rpm` | Installs packages instead of the tarball |
| `-Kind nsis` | Runs the Windows setup program. The default is `zip` |
| `--yes`, `-Yes` | Does not ask for confirmation |
| `--no-enroll`, `-NoEnroll` | Installs only |
| `GW_ENROLL_TOKEN` (environment variable) | Gives the token in unattended runs |

Download the script from the same server you install from. A script from another version looks for its own signature checker on GitHub, then GitLab, and stops if it has none.

If you do not trust the server, do not use its script. Use the script from a [checked release](download-and-verify.md) tarball or zip.

### Offline copy

For a host that cannot reach the server, choose **Offline copy** as the method. Download every file it lists into one folder on the host and run the command it shows, for example:

```bash
sudo sh install.sh woven --from-file gameweaver-woven-<X.Y.Z>-x86_64-unknown-linux-musl.tar.gz --bundle-manifest woven-bundle.json --server https://gw.example.test:7443 --ca-sha256 <fingerprint>
```

For `.deb` or `.rpm`, add `--helper-file <update helper package>`.

## Check that it works

The host shows as online in **Hosts**. On the host, Linux:

```bash
sudo gw-woven diagnose
```

Windows, in an elevated PowerShell:

```powershell
& "$env:ProgramFiles\Gameweaver\Woven\gw-woven.exe" diagnose
```

If a check fails, see [troubleshooting](troubleshooting.md#the-host-does-not-connect).

Next step: [create your first game server](first-game-server.md).

## Enroll a host

The one-line command and the install script do this for you. Do it by hand after a release, package or setup install.

1. In **Hosts > Add host**, create a token, open **Other ways to install** and copy the **Enroll command** for your kind of install
2. Run it on the host, as root or with `sudo` on Linux, or in an elevated PowerShell on Windows. For example, after a tarball install:

   ```bash
   sudo /opt/gameweaver/bin/gw-woven enroll --server https://gw.example.test:7443 --ca-sha256 <fingerprint>
   ```

3. Paste the token when it asks for it

On success it prints `Enrolled as host ... with https://...`. A running service connects within 10 seconds. A stopped one needs to be started.

- A token works once, for 30 minutes by default. Keep it private
- The command does not contain the token. For unattended runs, use `--token-file <file>` and delete the file afterward
- To enroll a host again, add `--force`, then remove the old host on the server

Scripts can create tokens with `POST /api/v1/hosts/enrollments`, see [using the API](api.md).

### Disable or remove a host

You need `host.manage` on the host. Disable revokes the host's certificate at once. Remove also deletes the host and its grants. Either way, enroll again with a new token to bring it back. See [hosts](hosts.md).

## Install from a release

Use these when you do not use the one-line command or the server's script. [Download and check](download-and-verify.md) the files first, then [enroll the host](#enroll-a-host).

### Install Woven on Linux

```bash
tar -xzf gameweaver-woven-<X.Y.Z>-x86_64-unknown-linux-musl.tar.gz
```

```bash
cd gameweaver-woven-<X.Y.Z>-x86_64-unknown-linux-musl
```

```bash
sudo sh install.sh woven
```

The script says that no signature was checked. That is expected, because you checked the tarball.

Without the unpacked folder next to it, `install.sh woven` downloads its own release and checks it. It takes the [same options as for the server](install-server-linux.md#other-ways-to-run-the-script).

### Install Woven from a package

1. Download the `gameweaver-woven` and `gameweaver-update-helper` packages. Keep `SHA256SUMS` and `SHA256SUMS.minisig2` next to them
2. Install both. Debian and Ubuntu:

   ```bash
   sudo apt install ./gameweaver-update-helper-<X.Y.Z>-amd64.deb ./gameweaver-woven-<X.Y.Z>-amd64.deb
   ```

   Rocky, RHEL and Fedora:

   ```bash
   sudo dnf install ./gameweaver-update-helper-<X.Y.Z>-x86_64.rpm ./gameweaver-woven-<X.Y.Z>-x86_64.rpm
   ```

3. [Enroll the host](#enroll-a-host). The command starts with `/usr/bin/gw-woven`
4. Start the service:

   ```bash
   sudo systemctl start gameweaver-woven
   ```

5. Keep the package, so a later update can roll back:

   ```bash
   sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component woven --package ./gameweaver-woven-<X.Y.Z>-amd64.deb --sums ./SHA256SUMS
   ```

Use one method per host: package or tarball, not both.

### Install Woven on Windows

1. Unzip `gameweaver-woven-<X.Y.Z>-x86_64-pc-windows-msvc.zip`
2. Open an elevated PowerShell in that folder and run:

   ```powershell
   .\install.ps1 -Component woven
   ```

3. [Enroll the host](#enroll-a-host)

The script installs the `GameweaverWoven` service and the accounts `gameweaver-game` and `gameweaver-steam` that game servers run as. `-ZipPath <zip>` installs your file without a signature check.

### Install Woven with the setup program

1. Keep `SHA256SUMS` and `SHA256SUMS.minisig2` in the same folder as the setup file, so a later update can roll back
2. Run `gameweaver-woven-<X.Y.Z>-x86_64-setup.exe`, see [Windows warnings](download-and-verify.md#windows-warnings). For an unattended install:

   ```powershell
   .\gameweaver-woven-<X.Y.Z>-x86_64-setup.exe /S
   ```

3. [Enroll the host](#enroll-a-host)

The [options and exit codes](install-server-windows.md#install-with-the-setup-program) match the server's setup program, without `/FIREWALL`. `/SEEDMANIFEST=<path to woven-bundle.json>` can be used for rollbacks in place of `SHA256SUMS`.

## Update Woven

Update from the web page, see [Woven updates for hosts](updates.md#woven-updates-for-hosts). By default hosts get the version that comes with the server, so they need no internet access.

To update by hand, run the same install method with the new release. Settings, host identity and game servers are kept, and game servers keep running.

## Uninstall

Linux tarball, in the unpacked folder:

```bash
sudo sh uninstall.sh woven
```

Windows zip, in the unzipped folder:

```powershell
.\uninstall.ps1 -Component woven
```

Both list running game servers and ask before they stop them. Data and the host identity are kept. `--purge` (Linux) or `-Purge` (Windows) also deletes them, including every game server's files. Back up what you want to keep first.

For a package install, use `apt remove` or `dnf remove`. For a setup install, use **Settings > Apps > Installed apps**. Unattended, `uninstall.exe /S /STOPSERVERS=1` stops running game servers, and `/PURGE=1` deletes data.

## Manage the service

| Task | Linux | Windows, elevated PowerShell |
| --- | --- | --- |
| Start | `sudo systemctl start gameweaver-woven` | `Start-Service GameweaverWoven` |
| Stop | `sudo systemctl stop gameweaver-woven` | `Stop-Service GameweaverWoven` |
| State | `gw-woven service status` | `Get-Service GameweaverWoven` |
| Log | `journalctl -u gameweaver-woven` | files in `%ProgramData%\Gameweaver\Woven\logs` |

Stopping Woven does not stop game servers.

To watch Woven in a terminal, stop the service, then run `gw-woven run --console` and press Ctrl+C to end it.

## Where Woven keeps its files

| What | Linux | Windows |
| --- | --- | --- |
| Settings file | `/etc/gameweaver-woven/woven.toml` | `%ProgramData%\Gameweaver\Woven\woven.toml` |
| State and host identity | `/var/lib/gameweaver-woven` | `%ProgramData%\Gameweaver\Woven\state` |
| Game servers | `/srv/gameweaver-woven/servers` | `%ProgramData%\Gameweaver\Woven\servers` |
| Backups | `/var/lib/gameweaver-woven/backups` | `%ProgramData%\Gameweaver\Woven\backups` |

Restart Woven after you change the settings file. Every key is optional, see [woven.example.toml](../../crates/gw-woven/config/woven.example.toml).

A game that needs Java, .NET, PowerShell or bash uses a full path. The defaults are `/usr/bin/java`, `/usr/bin/dotnet`, `/usr/bin/pwsh`, `/usr/bin/bash`, and on Windows its PowerShell and `C:\Program Files\dotnet\dotnet.exe`. To change one:

```toml
[runtime.interpreters]
java = "C:/Program Files/Eclipse Adoptium/jdk-21/bin/java.exe"
```

To give game servers more or less memory and CPU on Linux, run `sudo systemctl edit gw-game@.service` and add:

```ini
[Service]
MemoryMax=8G
CPUQuota=400%
```

### Data Deduplication on Windows Server

Data Deduplication is a feature of Windows Server that you turn on per volume. It replaces the content of files with a pointer, by default once they are 3 days old. Gameweaver cannot read such files yet: backups leave them out and the file manager does not open them. Woven before 0.5.0 also deletes them at every Steam install and update, with the saves among them.

If the volume of your game servers uses it, leave their folder out:

1. Update Woven to 0.5.0 or newer
2. Show the folders that are left out already:

   ```powershell
   Get-DedupVolume -Volume "D:" | Select-Object -ExpandProperty ExcludeFolder
   ```

3. Set the new list. It replaces the old one, so name the folders from step 2 again:

   ```powershell
   Set-DedupVolume -Volume "D:" -ExcludeFolder "D:\GameServers","D:\<folder from step 2>"
   ```

4. Stop the game servers and restore the files that are deduplicated already. Leaving the folder out does not do that. The volume needs enough free space for their full size:

   ```powershell
   Get-ChildItem "D:\GameServers" -Recurse -Force -Attributes '!Directory+ReparsePoint' | ForEach-Object { Expand-DedupFile -Path $_.FullName }
   ```

5. Start the game servers and make a new backup

## How the host identity is protected

The host keeps a private key and a certificate in the `identity` folder of the state directory. Only Woven and administrators can read them. Woven renews the certificate by itself. It lasts 90 days.

If another account can read the key, Woven does not start and names the file. Restore the permissions, for example:

```bash
sudo chmod 0600 /var/lib/gameweaver-woven/identity/client.key
```

Back to the [user guide](README.md).
