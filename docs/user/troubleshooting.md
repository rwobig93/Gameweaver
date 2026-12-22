# Troubleshooting

Audience: people who install and run Gameweaver

## Check a host's connection

Run `diagnose` on the host to see whether Woven is enrolled, whether the server accepts it and what the service last reported about its connection. It never prints keys or tokens, and it exits non-zero when a check fails

```bash
sudo gw-woven diagnose
```

On Windows run `gw-woven.exe diagnose` from an elevated PowerShell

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
| `client certificate` shows `expired` | The host was offline for longer than the certificate lasts, 90 days | Enroll the host again with a new token and `--force` |

Woven renews its certificate by itself while it can reach the server, so it only expires when the host is offline for a long time


## Read the diagnose output

| Line | Healthy | Problem | What it means |
| --- | --- | --- | --- |
| `client certificate` | `valid until ...; renewal due from ...` | `expired ...; enroll the host again with a new token` | The certificate ended while the host was offline. Enroll the host again with `--force` |
| `server accepts this host` | `TLS 1.3 to ... server trusted and certificate accepted` | a TLS or connection error | The host cannot reach the server's Woven port, or does not trust the server's certificate authority. Check the address, the firewall and the host's clock |
| `server accepts this host` | | `the server refused the client certificate (401)` | The host was removed or disabled on the server. Enroll it again |
| `server accepts this host` | | `the server cannot check hosts right now (503)` | The server cannot reach its database. Fix the server; the host reconnects by itself |
| `connection` | `connected since ...` | `not connected since ...: <reason> (attempt N)` | Woven keeps retrying. The reason is the last failure, as listed in [the host does not connect](#the-host-does-not-connect) |
| `connection` | | `no state recorded; the service has not run since enrollment` | The service never started. Start it with `gw-woven service start` |

### Clock skew

TLS checks the certificate's dates against the host's clock. A host whose clock is far off sees the server's or its own certificate as not yet valid or expired, so the connection fails even though `client certificate` shows a valid end date. Compare the host's time with the server's and turn on time synchronisation (`timedatectl set-ntp true` on Linux, **Set time automatically** on Windows), then restart the Woven service.

## A server does not start because a port is taken

| Symptom | Cause | Fix |
| --- | --- | --- |
| The start fails with `port_in_use` and the server stays stopped | Another program on the host holds one of the server's ports | Stop that program, or move the server to other ports under the server's ports settings. See [ports and firewall](game-servers.md#ports-and-firewall) |
| Changing the ports answers `409 port_in_use` | Another server on the host holds that port | Choose a free port from the host's port ranges |
| Creating a server fails with `409 ports_exhausted` | The host's port ranges have no free ports left | Widen the host's port ranges. See [hosts](hosts.md) |
| Players cannot connect although the server runs | A firewall blocks the ports | Run the port test on the server's Overview tab and apply the firewall commands it lists |

## Permission denied on server files

A server that cannot write its files, or a file operation that fails with `ownership_failed`, usually has files with the wrong owner or permissions, for example after you copied files onto the host by hand. Open the server's **Files** tab and choose **Repair permissions** (needs `server.files.write`). The host then shows the finding as a warning until it is fixed. See [hosts](hosts.md#what-a-host-reports) and [game servers](game-servers.md#file-manager).

## A game install fails

Steam installs report a code such as `steam_login_failed`, `disk_full` or `steamcmd_missing_libraries`. The table of codes with the fix for each is in [when an install fails](game-servers.md#when-an-install-fails). Manual game installs fail with the codes in [manual games](manual-games.md#install-update-and-roll-back-on-a-host).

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

## You are locked out

| Situation | Fix |
| --- | --- |
| An IP rule or an automatic block refuses your address | On the server host run `gw-server ip-rules allow <your address>`, or `gw-server ip-rules clear --auto-only`. See [recover access from the server host](security.md#recover-access-from-the-server-host) |
| The server allows only identity providers and a provider is down | Sign in with a password at `/login?local=1`. See [SSO-only mode](sso.md#use-sso-only-mode) |
| You lost your password | Choose **Forgot your password?**, or run `gw-server admin reset-password --user <username>` on the server host. See [accounts](accounts.md#recover-access-from-the-server-host) |
| You lost your authenticator and recovery codes | An admin with `user.manage` resets your second factor under **Admin > Users**, or run `gw-server admin reset-mfa --user <username>` on the server host. See [reset someone's second factor](security.md#reset-someones-second-factor) |
| Nobody holds the Admin role | Run `gw-server admin setup-token` on the server host. See [accounts](accounts.md#issue-a-new-setup-token) |

![Forgot password page](../images/screenshots/forgot-password.png)

## Questions about the second factor

- A second factor is optional. It becomes required only when an admin turns on **Require MFA for holders of this role** for one of your roles. Until you enroll, every request except enrollment and sign-out is refused with `mfa_enrollment_required`. Enroll under your account's security page. See [require it for a role](security.md#require-it-for-a-role)
- Step-up prompts ask for a fresh code before sensitive changes, according to the switches on **Admin > Security**. They appear only for people who have a second factor; accounts without one are never asked. A code stays fresh for 10 minutes. See [confirm sensitive changes](security.md#confirm-sensitive-changes)


Back to the [user guide](README.md)
