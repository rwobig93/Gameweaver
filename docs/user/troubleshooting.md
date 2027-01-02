# Troubleshooting

Audience: people who install and run Gameweaver

Find your problem below. If it is not here, [report it](#report-a-problem)

## An install fails

The install scripts download from GitHub, and from GitLab when GitHub gives no usable answer. A failed check stops the install and nothing is installed

| Message or symptom | Cause | Fix |
| --- | --- | --- |
| `warning: no usable answer from github.com ...; using gitlab.wobig.tech instead` | GitHub is blocked or down | None needed, the install continues from GitLab |
| `cannot download the release from ...` | Neither host answers, or the version has no published files | Allow `github.com`, `release-assets.githubusercontent.com` or `gitlab.wobig.tech` in your firewall. Or [download the files yourself](download-and-verify.md) and use `--from-file` or `-ZipPath` |
| `refusing ...: the certificate of the host is not trusted` | A proxy that inspects TLS, or a wrong clock | Fix the clock, or add your proxy's certificate authority to the machine. The script does not try GitLab |
| `the signature of SHA256SUMS is not valid`, `hash mismatch for ...` or `the SHA-256 of ... does not match SHA256SUMS` | The download is damaged or was changed | Download again. Do not install it |
| `no way to check the release signature` or `no signature checker matches this script` | The script has no signature checker of its own version | Use the script of the same release, pass `--verifier` or `-Verifier`, or install minisign 2.0 or newer |
| `run as root` or `run this script from an elevated PowerShell` | Missing rights | Use `sudo`, or **Run as administrator** |
| `polkit is required` | polkit is missing | Install `polkitd` |
| PowerShell says running scripts is disabled | Windows execution policy | `powershell -ExecutionPolicy Bypass -File .\install.ps1 -Component server` |
| The log says `a fresh installation is needed` or `a fresh installation with a new database is needed` | The data is from version 0.1.0 | [Install again without the old data](updates.md#version-010-cannot-be-updated) |
| Windows: `cannot set the recovery actions` with `Access is denied`, then `registering the service failed` | A fault in version 0.4.0 and older: no first install on Windows could finish. Your rights are fine | Woven: update the server first, then create a new command in **Hosts > Add host** and run it. Server: install a later version. You do not have to remove anything first |
| `The install did not finish` or `The upgrade did not finish` | A step failed, and the message before it says which | Fix the cause and run the same command or setup again. It continues from what is there |
| Windows: `is owned by ..., not by SYSTEM or Administrators` | Another user of the computer may have put the file or folder there, for example a key file | If you do not know it, move it away. If it is yours, check what is in it and run the `icacls` command from the message in an elevated prompt. Then run the install again. Keep your own `kek`: without it, stored secrets cannot be read |
| Windows: `is not empty` or `is a link` | The setup installs only into a new or empty folder that is not a link | Choose the default folder, or a new one that only administrators can change |
| Windows: `the folder for updates could not be prepared` | Woven runs, but updates from the web page will fail | Fix the cause named above the message and run the same install again |
| The Windows setup ends with exit code 6 | The folder is refused, see the rows above, or the folder or the service belongs to an install that this setup did not make, for example from the zip | Remove the zip install with `uninstall.ps1`, which keeps your data unless you add `-Purge`. After a failed setup of version 0.4.0 or older in a folder of your own choice, delete that folder or choose another one |
| The server service stops right after it starts | Often a missing or unreadable key file | Linux: `journalctl -u gameweaver-server -n 50`. Windows: the newest file in `%ProgramData%\Gameweaver\logs` |

For Docker, see [Docker troubleshooting](install-server-docker.md#troubleshooting)

## The one-line install command fails

These are the commands from **Hosts > Add host**. Messages of the install script are also listed under [an install fails](#an-install-fails) and [enrollment fails](#enrollment-fails)

| Message or symptom | Cause | Fix |
| --- | --- | --- |
| `Woven is installed but not enrolled. Retry only the enrollment with: ...` | The token expired or was used, or the server refused or could not be reached after the install | Do not install again. Create a new token in **Add host** if needed, run the command the message shows and paste the token |
| `the token is invalid, used, expired or over its download limit` | Same, found before anything was installed | Create a new token and run the command from the new dialog |
| `the token must be 64 hex characters` | The token was cut short or has extra characters | Run the command again and use the copy button of the one-time token |
| `sha256sum: WARNING: 1 computed checksum did NOT match` or `hash mismatch` | The downloaded script is not the one the dialog was made for, for example after a server update, or it was changed on the way | Copy a new command from a new dialog. If it happens again, do not run the script and check your network and proxy |
| `download failed`, or `curl` reports an error | The host cannot reach the server or release host. Right after a new release, GitHub can lack the file for a short time | Check the network and firewall. On the second tab choose **GitLab**. On Windows 10 and Server 2019 use **From GitHub or GitLab** |
| `mkdir` reports that access is denied | PowerShell is not elevated | Start PowerShell with **Run as administrator** |
| `sudo: command not found` | The system has no `sudo` | Run the command as root without the word `sudo` |
| `no terminal for the token prompt; set GW_ENROLL_TOKEN` | The script runs without a terminal | Run the command in an interactive shell |
| The dialog shows no command | The server is still verifying its Woven bundle or has none, its address is IPv6 or cannot be used in a command, or it is a development build | See [when there is no command](install-woven.md#when-there-is-no-command) |

## Updates are not found or do not download

| Message or symptom | Cause | Fix |
| --- | --- | --- |
| The check says it was refused, with `is a private address` or `is a reserved, link-local or unspecified address` | A DNS filter answers for GitHub with a local address. The server does not try GitLab | Set `updates.manifest_url` to the [GitLab address](updates.md#use-another-address), or stop filtering GitHub |
| The check fails because neither address answers | No internet access to either host | Allow GitHub or GitLab in your firewall, or set `updates.manifest_url` to an address the server can reach |
| `the download from ... failed ... Nothing was changed` | The host that offered the update is out of reach | Do what the message says, then check again |
| You get **The update manifest failed verification** | The answer is not a valid signed release, for example a block page | Open the address from the notification in a browser and check what your network returns |
| A certificate is not trusted | A proxy that inspects TLS | The update check asks GitLab instead. If both fail, fix the proxy |

For other update problems, see [updates](updates.md#troubleshooting)

## Report a problem

[Open an issue on GitHub](https://github.com/rwobig93/Gameweaver/issues/new/choose). You need a GitHub account. Give the version from **Admin > Updates** and remove passwords, tokens, addresses and host names from logs. For security problems, follow the [security policy](../../SECURITY.md) instead

## Check a host's connection

Run `diagnose` on the host to see whether Woven is enrolled, whether the server accepts it and what the service last reported about its connection. It never prints keys or tokens, and it exits non-zero when a check fails

```bash
sudo gw-woven diagnose
```

On Windows, in an elevated PowerShell:

```powershell
& "$env:ProgramFiles\Gameweaver\Woven\gw-woven.exe" diagnose
```

The connection lines look like this on a healthy host:

```text
enrolled server                https://gw.example.test:7443
host id                        0193f1c2-...
client certificate             ok - valid until 2027-03-18 10:04:12 UTC; renewal due from 2027-02-16 11:02:32 UTC
server accepts this host       ok - TLS 1.3 to gw.example.test:7443 in 12 ms; server trusted and certificate accepted
connection                     ok - connected since 2026-12-18 10:05:01 UTC (session 1, server 0.1.0, heartbeat every 15 s)
```

The check does not open a session, so it does not disturb a running service

## Enrollment fails

| Message | Cause | Fix |
| --- | --- | --- |
| `the server's certificate authority does not match the --ca-sha256 fingerprint` | The fingerprint was mistyped, or something between the host and the server answers in its place. The token was not sent | Copy the command again from the server. If it still fails, check the address and any proxy or load balancer in between: the Woven port must reach the server directly |
| `enrollment refused: the token is wrong, used or expired...` | Tokens work once and expire, 30 minutes by default | Create a new token |
| `too many enrollment attempts from this address` | The server limits attempts per address | Wait the number of seconds shown |
| `cannot reach ...` or `connecting to ... timed out` | The host cannot reach the Woven port, 7443 by default | Open the port on the server's firewall and check `woven.public_host` in the [server configuration](configuration.md) |
| `this host is already enrolled with ...` | The host has an identity | Add `--force` to replace it, then remove the old host on the server |
| `the gameweaver-woven account does not exist...` | Linux only: the Woven package is not installed | Install the package first, so the identity files belong to the service account |
| `an enrollment token is 64 hex characters` | The token was cut short or has extra characters | Copy the whole token; in a token file, put it on one line |

## The host does not connect

Woven retries on its own with growing pauses, from 1 second up to 1 minute, so a host comes back by itself after a server restart or network outage. The `connection` line of `diagnose` and the service log show why the last attempt failed

| Message | Cause | Fix |
| --- | --- | --- |
| `this host is not enrolled; run gw-woven enroll` | No identity yet | [Enroll the host](install-woven.md#enroll-a-host); a running service connects within 10 seconds |
| `the server refused the client certificate (HTTP 401)` | The host was disabled or removed on the server, or its certificate expired | Enroll the host again with a new token and `--force` |
| `the server revoked this host` | The host was disabled or removed while connected. Woven stops connecting | Enroll the host again with a new token and `--force`, then restart the service |
| `the server requires Woven ... or later` | The server is newer than this Woven | Update Woven on the host. Until then it checks once an hour |
| `the server cannot check the host right now (HTTP 503)` | The server cannot reach its database | Fix the server; the host reconnects by itself |
| `... is not protected: ...; Woven refuses to use it` | Another account can read an identity file | Restore the permissions as shown in [install-woven](install-woven.md#how-the-host-identity-is-protected) |
| `client certificate` shows `expired` | The host was offline for longer than the certificate lasts, 90 days, or its clock is wrong | [Check the clock](#clock-skew). If it is right, enroll the host again with a new token and `--force` |

Woven renews its certificate by itself while it can reach the server, so it only expires when the host is offline for a long time


## Read the diagnose output

| Line | Healthy | Problem | What it means |
| --- | --- | --- | --- |
| `client certificate` | `valid until ...; renewal due from ...` | `certificate expired` or `certificate not valid yet` with `the host clock may be wrong` | The host's clock is wrong, or the certificate ended while the host was offline. [Check the clock](#clock-skew) first; if it is right, enroll the host again with `--force` |
| `server accepts this host` | `TLS 1.3 to ... server trusted and certificate accepted` | a TLS or connection error | The host cannot reach the server's Woven port, or does not trust the server's certificate authority. Check the address, the firewall and the host's clock |
| `server accepts this host` | | `the server refused the client certificate (401)` | The host was removed or disabled on the server. Enroll it again |
| `server accepts this host` | | `the server cannot check hosts right now (503)` | The server cannot reach its database. Fix the server; the host reconnects by itself |
| `connection` | `connected since ...` | `not connected since ...: <reason> (attempt N)` | Woven keeps retrying. The reason is the last failure, as listed in [the host does not connect](#the-host-does-not-connect) |
| `connection` | | `no state recorded; the service has not run since enrollment` | The service never started. Start it with `gw-woven service start` |

### Clock skew

TLS checks the certificate's dates against the host's clock. A host whose clock is far off sees the server's or its own certificate as not yet valid or expired, so the connection fails. When a check of `diagnose` fails for this reason, its line says `the host clock may be wrong` and shows the time the host has, in UTC

1. Compare that time with the real time
2. Check time synchronization: `timedatectl status` on Linux, `w32tm /query /status` on Windows
3. Turn it on if it is off: `timedatectl set-ntp true` on Linux, **Set time automatically** on Windows
4. Restart the Woven service

## A server does not start because a port is taken

| Symptom | Cause | Fix |
| --- | --- | --- |
| The start fails with `port_in_use` and the server stays stopped | Another program on the host holds one of the server's ports | Stop that program, or move the server to other ports under the server's ports settings. See [ports and firewall](game-servers.md#ports-and-firewall) |
| Changing the ports answers `409 port_in_use` | Another server on the host holds that port | Choose a free port from the host's port ranges |
| Creating a server fails with `409 ports_exhausted` | The host's port ranges have no free ports left | Widen the host's port ranges. See [hosts](hosts.md) |
| Players cannot connect although the server runs | A firewall blocks the ports | Run the port test on the server's Overview tab and apply the firewall commands it lists |

## Permission denied on server files

A server that cannot write its files, or a file operation that fails with `ownership_failed`, usually has files with the wrong owner or permissions, for example after you copied files onto the host by hand. Open the server's **Files** tab and choose **Repair permissions** (needs `server.files.write`). The host then shows the finding as a warning until it is fixed. See [hosts](hosts.md#what-a-host-reports) and [console and files](console-and-files.md#manage-files).

## Files are deduplicated by Windows

A backup warns that it is incomplete, or a file does not open with the message `it was deduplicated by Windows`. Data Deduplication of Windows Server replaced the content of the file, and Gameweaver cannot read it yet. The game still can.

Leave the folder with the game servers out of Data Deduplication and restore the files, see [Data Deduplication on Windows Server](install-woven.md#data-deduplication-on-windows-server). Then make a new backup. Until then, do not restore a backup that was incomplete: it can delete the files it lacks.

## A game install fails

Steam installs report a code such as `steam_login_failed`, `disk_full` or `steamcmd_missing_libraries`. The table of codes with the fix for each is in [when an install fails](steam.md#when-an-install-fails). Manual game installs fail with the codes in [manual games](manual-games.md#install-update-and-roll-back-on-a-host).

### Every install fails on a Linux host

With `isolation_failed` or `unsupported_command`, the service file of Woven 0.2.0 or older blocks the install. Update Woven first. The `.deb` and `.rpm` packages replace the service file. An update from the web UI does not replace it for a tarball install, so run the installer of the new version on the host once. You can also allow the blocked calls by hand:

1. Run `sudo systemctl edit gameweaver-woven` and add:

   ```ini
   [Service]
   RestrictSUIDSGID=no
   SystemCallFilter=@chown
   ```

2. Run `sudo systemctl restart gameweaver-woven`. Game servers keep running
3. Install the game again

## Roll back an update

- To put the previous Gameweaver server version back, use **Rollback** on the Updates page. See [roll back an update](updates.md#roll-back-an-update); a failed update rolls back by itself
- To undo a bad game server update of a manual game, stop the server and roll it back. See [manual games](manual-games.md#install-update-and-roll-back-on-a-host)
- A Woven update that does not report healthy within 6 minutes is rolled back by the host's update helper. See [what a Woven rollback restores](updates.md#what-a-woven-rollback-restores)
- After an interrupted update, start the helper again. See [recover from an interrupted update](updates.md#recover-from-an-interrupted-update)

## A Woven update is not offered

The host's page says "No Woven update: <reason>" when the server cannot offer one.

| Reason shown | Cause | Fix |
| --- | --- | --- |
| the Woven bundle of this server is missing | The server install has no bundle folder | Reinstall the server package, or set `updates.woven_bundle_dir`. Or turn on `updates.woven_release_fallback` so hosts get the latest release meanwhile |
| the Woven bundle of this server failed verification | A bundle file changed, belongs to another release or has a signature this server does not trust | Reinstall the server package. See [updates](updates.md#troubleshooting) |
| the Woven bundle of this server is still being verified | The server checks the bundle in the background after it starts | Wait a moment and reload |
| there is no Woven build for this host's install kind and platform | The bundle has no package for this host | Turn on `updates.woven_release_fallback`, or set `updates.woven_source` to `release` |
| the host runs a newer Woven than the target | The host is newer than the server's bundle, for example after a server rollback | None needed; Woven is never downgraded. Update the server or set `updates.woven_source` to `release` |
| the host already failed or rolled back this version | An earlier update to this version rolled back | Read the reason on the host's Diagnostics tab. The push asks for an extra confirmation when you try again |
| this Woven was not installed by an installer, so it cannot update itself | The install kind is `unmanaged` | Install Woven with an installer. See [install-woven](install-woven.md) |
| the host has not reported its Woven version yet | The host has not connected since it was added | Wait for the host to connect |
| the update check is off, so the latest release is unknown | `updates.woven_source` is `release` or the fallback is on, but `updates.check_enabled` is off | Turn on `updates.check_enabled` |
| no verified release manifest is cached yet | The update check has not found a release yet | Run **Check now** on the Updates page, or wait for the next check |
| the host is disabled | Disabled hosts get no updates | Enable the host |

Choose `updates.woven_source` and `updates.woven_release_fallback` as described in [Woven updates for hosts](updates.md#woven-updates-for-hosts).

### An automatic rollout stopped

A failed or expired update pauses the automatic Woven rollout, and everyone with `system.update` gets a notification. Open **Admin > Updates**, find **Automatic Woven updates**, read why it paused and choose **Resume** or **Cancel**. See [automatic Woven updates](updates.md#automatic-woven-updates).

## You cannot sign in from another machine

The sign-in and setup pages say **Signing in does not work at this address** when the server cannot work with the address you typed:

| Cause | What happens without a fix |
| --- | --- |
| `http.public_url` holds another address | Changes and live updates are refused |
| `http.public_url` is unset and you use plain HTTP with a host name or IP address | The browser drops the session cookie, which is for HTTPS only, and sign-in starts over |

Set `http.public_url` in `server.toml` to the address the page shows, for example `http://192.0.2.10:7080`, and restart the server. Or open Gameweaver at the address that `public_url` already holds. To reach the server from other machines at all, `http.bind` must also be a reachable address, see [use Gameweaver over plain HTTP](getting-started.md#use-gameweaver-over-plain-http)

## You are locked out

| Situation | Fix |
| --- | --- |
| An IP rule or an automatic block refuses your address | On the server host run `gw-server ip-rules allow <your address>`, or `gw-server ip-rules clear --auto-only`. See [recover access from the server host](security.md#recover-access-from-the-server-host) |
| The server allows only identity providers and a provider is down | Sign in with a password at `/login?local=1`. See [SSO-only mode](sso.md#use-sso-only-mode) |
| You lost your password | Choose **Forgot your password?**, or run `gw-server admin reset-password --user <username>` on the server host. See [accounts](accounts.md#recover-access-from-the-server-host) |
| You lost your authenticator and recovery codes | An admin with `user.manage` resets your second factor under **Admin > Users**, or run `gw-server admin reset-mfa --user <username>` on the server host. See [reset someone's second factor](security.md#reset-someones-second-factor) |
| Nobody holds the Admin role | Run `gw-server admin setup-token` on the server host. See [accounts](accounts.md#issue-a-new-setup-token) |

## Questions about the second factor

- A second factor is optional. It becomes required only when an admin turns on **Require MFA for holders of this role** for one of your roles. Until you enroll, every request except enrollment and sign-out is refused with `mfa_enrollment_required`. Enroll under your account's security page. See [require it for a role](security.md#require-it-for-a-role)
- Step-up prompts ask for a fresh code before sensitive changes, according to the switches on **Admin > Security**. They appear only for people who have a second factor; accounts without one are never asked. A code stays fresh for 10 minutes. See [confirm sensitive changes](security.md#confirm-sensitive-changes)


Back to the [user guide](README.md)
