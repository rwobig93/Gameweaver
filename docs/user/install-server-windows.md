# Install the server on Windows

Audience: people who install and run Gameweaver.

This page installs the Gameweaver server as a Windows service from the release zip. Windows 11 on x64 is the tested platform. Windows on ARM is built and may work, but it is not tested. You need an elevated Windows PowerShell 5.1 or PowerShell 7 prompt (Run as administrator).

## Requirements and ports

| Need | Detail |
| --- | --- |
| System | Windows 11 on x64 is tested; Windows on ARM is best effort |
| Access | An elevated PowerShell (Run as administrator) |
| Port 8080 (TCP) | The web interface and API. It listens on loopback only; open it to users through a [reverse proxy](reverse-proxy.md) with TLS (443), not directly |
| Port 7443 (TCP) | The Woven listener. Hosts connect to it, so it must be reachable from every host; the install can add the Windows Firewall rule |

Plain HTTP carries sign-in cookies and passwords in the clear. Use it only on the same machine, until the proxy is in place. Releases are downloaded from the project's package registry, as described in [the Linux guide](install-server-linux.md#download-and-check-the-release).

## Download and check the release

The release page offers one zip per system, `gameweaver-server-<version>-x86_64-pc-windows-msvc.zip` or `...-aarch64-pc-windows-msvc.zip`, with `SHA256SUMS` and `SHA256SUMS.minisig2` next to it. Download all three. Gameweaver binaries are not code signed, so Windows reacts to them as it does to any unsigned download.

### SmartScreen and "Windows protected your PC"

Windows marks files downloaded with a browser with a "Mark of the Web". SmartScreen shows "Windows protected your PC" when you run an unsigned program with that mark, because it has no publisher and no download history. The warning does not mean the file is bad, and it does not tell you the file is good: check it yourself with the steps below before you choose **More info** and **Run anyway**. `install.ps1` removes the mark from the files it verified, and updates the server applies from its own web page never carry it.

### Check the SHA-256

Compare the zip with its line in `SHA256SUMS`:

```powershell
Get-FileHash .\gameweaver-server-<version>-x86_64-pc-windows-msvc.zip -Algorithm SHA256
```

```powershell
Select-String -Path .\SHA256SUMS -Pattern "gameweaver-server-<version>-x86_64"
```

The two hashes must be identical. `SHA256SUMS` itself is only worth trusting when its signature is valid, which is the next step.

### Check the signature

The signature proves the files come from the project's release keys. Use either checker:

- the release's own checker, `gameweaver-verify-<version>-x86_64-pc-windows-msvc.exe` from the release page (the zip carries the same file as `gw-verify.exe`). It has the release keys built in and takes no key option:

  ```powershell
  .\gameweaver-verify-<version>-x86_64-pc-windows-msvc.exe verify .\SHA256SUMS .\SHA256SUMS.minisig2
  ```

  It prints the signer's key id and exits with 0 when the signature is valid.
- minisign 2.0 or newer as an independent check, with the public key published in the project's `keys` folder:

  ```powershell
  minisign -V -m .\SHA256SUMS -x .\SHA256SUMS.minisig2 -p release-signing.pub
  ```

  Older minisign versions cannot read `.minisig2` files.

`install.ps1` does these checks for you when it downloads a release itself (see [Install](#install)). It stops when any check fails.

### Defender, Smart App Control and application control

Windows Defender may scan the unsigned executables when they are first run, which takes a moment. Two Windows features can block unsigned programs outright:

- Smart App Control, when it is on, blocks unsigned programs without a reputation, including `gw-server.exe` and the signature checker. Turning it off is a one-way switch in Windows Security. The behaviour of the checker and installer on a Smart App Control system has not been verified
- WDAC and AppLocker policies set by an organisation apply to these files the same way. Allow the install folder `%ProgramFiles%\Gameweaver` in the policy, or install on a system without such a policy

The installer runs the checker from a temporary folder only administrators can write, so a policy that blocks `%TEMP%` also blocks the check.

## Install

Unzip the release zip and open an elevated PowerShell in that folder; `install.ps1` is in the zip.

To let the script download the release again and verify it with the signature (the script and its checker belong to one release, so nothing else is needed):

```powershell
.\install.ps1 -Component server
```

To install the zip you already downloaded, for example a development build:

```powershell
.\install.ps1 -Component server -ZipPath .\gameweaver-server-<version>-x86_64-pc-windows-msvc.zip
```

A zip given with `-ZipPath` is installed as given: nothing checks its signature, and the script says so. `-Verifier <path to gw-verify.exe>` or `-Minisign <path>` names the checker the download uses.

The script:

1. Checks that the PowerShell is elevated and that the CPU is x64 or arm64
2. Downloads the zip, `SHA256SUMS` and `SHA256SUMS.minisig2` over HTTPS and checks the signature and the zip's hash, or checks your `-ZipPath` zip as described above
3. Unpacks the zip into a private folder and installs it in `%ProgramFiles%\Gameweaver\Server`
4. Writes a first `server.toml` that sends logs to `%ProgramData%\Gameweaver\logs`, when none exists
5. Registers the service `GameweaverServer`, which runs as the virtual account `NT SERVICE\GameweaverServer`, never as `LocalSystem`; it starts automatically after boot (delayed start) and restarts after a failure
6. Creates the key-encryption key and the update helper service
7. Asks whether to open Windows Firewall for the Woven listener port (TCP 7443 by default); `-OpenFirewall` answers yes
8. Starts the service

Open `http://127.0.0.1:8080` on the same machine. The first-run setup token is in `%ProgramData%\Gameweaver\data\setup-token`; [getting started](getting-started.md) walks through the token, the first admin and the email (SMTP) setup. Put a TLS reverse proxy in front before other people reach the server: see [reverse proxy](reverse-proxy.md).

### Where files live

| What | Location | Who can change it |
| --- | --- | --- |
| Program files | `%ProgramFiles%\Gameweaver\Server` (`gw-server.exe`, `woven-bundle\`, `UpdateHelper\bin\<version>\`, `install-kind`) | Administrators and SYSTEM; the service can only read and run |
| Configuration | `%ProgramData%\Gameweaver\server.toml` | Administrators; the service can only read it |
| Key-encryption key | `%ProgramData%\Gameweaver\kek` | Administrators; the service can only read it. Back it up, see [security](security.md) |
| Data (database, backups, generated certificates) | `%ProgramData%\Gameweaver\data` | the service |
| Logs | `%ProgramData%\Gameweaver\logs`, one file per day | the service |
| Update spool | `%ProgramData%\Gameweaver\Server\updates` | the service writes, the update helper only reads |

The update spool is outside the data folder because the update helper (which runs as SYSTEM) must never be pointed at a folder the server can reorganise. The install sets its permissions: Administrators and SYSTEM full control, the service modify. If `%ProgramData%\Gameweaver` or one of these folders already exists and belongs to another account, the install stops with the folder named; remove it or take ownership as an administrator, then run the install again.

Because the service cannot write its own program folder, a compromised server cannot replace its binaries. Check the permissions yourself with:

```powershell
icacls "$env:ProgramFiles\Gameweaver\Server"
```

The entry for `NT SERVICE\GameweaverServer` should read `(OI)(CI)(RX)`; no entry for it contains `W`, `M` or `F`. The same holds for `woven-bundle`.

### Windows service commands

From the install folder, in an elevated PowerShell:

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" service status
```

`service start` and `service stop` start and stop the service and wait for it, `service uninstall` removes the service and keeps your data. The server answers a stop request by finishing the requests in flight and closing the database; allow up to a minute.

## Upgrade

Run the install command again with the new release:

```powershell
.\install.ps1 -Component server
```

An upgrade stops the service, replaces the program files, swaps in the new `woven-bundle` folder by rename, adds the new update helper in its own `UpdateHelper\bin\<version>` folder, repoints the helper service and starts the service again. Configuration, key file and data are never touched. A server with the update feature on can also update itself from **Admin > Updates**: see [updates](updates.md).

## Uninstall

```powershell
.\uninstall.ps1 -Component server
```

This stops and removes both services, the firewall rule and the program files, and keeps the configuration, the key file and the data. Add `-Purge` to delete them too; the script lists what it deletes and asks first (`-Force` skips the question). Without the key file, the encrypted secrets in a database backup cannot be read.

## Install with the setup program

Each release also offers a guided installer, `gameweaver-server-<version>-x86_64-setup.exe` (`-aarch64-setup.exe` for Windows on ARM, best effort), next to the zips. It installs the same layout as the zip: `%ProgramFiles%\Gameweaver\Server`, the `GameweaverServer` service as `NT SERVICE\GameweaverServer`, the update helper service, the first `server.toml` when none exists and the key-encryption key. Pre-releases have no setup program; use the zip.

Check the setup file the way [Download and check the release](#download-and-check-the-release) describes for the zip: its line in `SHA256SUMS` and the signature of `SHA256SUMS`. Then run it. SmartScreen shows "Windows protected your PC" because the file is unsigned; choose **More info** and then **Run anyway** only after the checks passed. Windows asks for administrator approval, and the wizard asks for the install folder and whether to allow Woven hosts through Windows Firewall (off by default).

For an unattended install, run an elevated prompt in the folder with the file:

```powershell
.\gameweaver-server-<version>-x86_64-setup.exe /S /FIREWALL=1
```

`/S` hides the wizard, `/FIREWALL=1` adds the firewall rule for the Woven listener port (without it no rule is created) and `/D=` names the install folder; `/D=` must be the last option and the path takes no quotes. The default folder is the only one the update helper supports, so keep it for a server that updates itself. The exit code is 0 on success; 2 means an older version than the installed one, 3 the wrong Windows architecture, 5 a failed step, 6 another install in that folder (for example one made with `install.ps1`) and 7 a service that did not start.

**Upgrade** by running a newer setup file; it stops the service, replaces the program files and the `woven-bundle` folder, adds the new update helper beside the old one and starts the service. Configuration, key file and data are kept. A setup that is older than the installed version stops with a message; `/ALLOWDOWNGRADE=1` allows it. A server with the update feature on can also update itself from **Admin > Updates**; see [updates](updates.md).

To let a later update roll back to this version, keep `SHA256SUMS` and `SHA256SUMS.minisig2` in the same folder as the setup file when you run it; the setup then has the update helper verify and keep itself as the rollback source. Without them it says so in the log and the command to run later is `gw-update-helper.exe seed-package` (see [updates](updates.md#keep-the-installed-package-for-rollbacks)).

**Uninstall** from **Settings > Apps > Installed apps** (Gameweaver Server) or run `%ProgramFiles%\Gameweaver\Server\uninstall.exe`. It stops and removes both services, the firewall rule and the program files and asks whether to delete the configuration, key file and data too (default: keep). Unattended, `uninstall.exe /S` keeps them and `/S /PURGE=1` deletes them. Without the key file the encrypted secrets in a database backup cannot be read.

## Troubleshooting

- "run this script from an elevated PowerShell": open PowerShell with Run as administrator
- "the signature of SHA256SUMS is not valid" or a hash mismatch: the download is damaged or was changed; download it again, and do not install it
- "no signature checker matches this script": the script and its checker come from different releases. Download `install.ps1` from the same release, pass `-Verifier` with that release's checker, or install minisign 2.0 or newer
- The service stops right after it starts: read the newest file in `%ProgramData%\Gameweaver\logs`. A missing or unreadable key file is the usual reason; see [security](security.md)
- Other problems: [troubleshooting](troubleshooting.md)
