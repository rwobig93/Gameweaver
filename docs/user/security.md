# Secure your installation

Audience: people who install and run Gameweaver.

This page covers accounts and sign-in, the second factor, secrets at rest (how the server encrypts stored secrets, where the key lives, how to back it up and how to rotate it) and how far game servers on one host are kept apart.

## Accounts and sign-in

There are no default credentials. On first start the server prints a one-time setup token, and the first admin account is created with it in the web UI. See [accounts](accounts.md) for the setup steps and for recovering access from the server host.

- Passwords are 12 to 128 characters with no composition rules. They are stored as Argon2id hashes; the cost settings are under `security` in [configuration](configuration.md). Hashes made with older settings are upgraded at the next sign-in
- A failed sign-in always returns the same message, whether the account exists or not
- Each address gets 5 rapid sign-in attempts, then one every 12 seconds; repeated bursts wait longer, up to 15 minutes. Each account gets 10 failed attempts before the same backoff applies. There is no permanent lockout. Behind a reverse proxy, list it in `http.trusted_proxies` so limits apply to the real client address
- Sessions live on the server. The browser holds a random session id in a cookie the page scripts cannot read. A session ends after 30 minutes without use or 7 days after sign-in, whichever comes first (`security.session_idle_minutes`, `security.session_absolute_hours`)
- Signing in, and changing your password, gives the session a new id. Changing your password signs out every other session; "sign out everywhere" ends them all. Disabling an account ends its sessions and revokes its [API tokens](api.md#create-an-api-token) at once
- With an `https://` `http.public_url` the cookie is `__Host-gw_session` and is only sent over HTTPS. With an `http://` public URL the cookie is `gw_session` without the HTTPS-only flag, and the web UI warns about it; use HTTPS for anything beyond a trusted LAN
- Requests that change data must come from the web UI's own origin; requests from other sites are refused

## Second factor

Any account can add an authenticator app as a second factor (TOTP, RFC 6238). Once it is on, a password alone no longer opens the account. The web UI pages for it are coming soon; until then use the API routes named below, described in the [API reference](api.md)

### Turn it on

1. Start enrollment with `POST /api/v1/me/mfa/totp/begin` and a body of `{ "password": "<your current password>" }`. A wrong or missing password is refused like a wrong current password when changing it (`400`), is audited as a denied `mfa.enroll_begin` and counts toward the same attempt limit. An account that has no password and signs in only through an identity provider sends `{}` instead, and needs to have signed in, or re-authenticated at the provider (`POST /api/v1/auth/oidc/{provider}/reauth`), within the last 5 minutes; otherwise the server answers `403 reauth_required`. The reply holds a QR code (SVG), the `otpauth://` link and the secret as text
2. Scan the code with an authenticator app, or type the secret into it
3. Send the 6-digit code the app shows to `POST /api/v1/me/mfa/totp/confirm`. The server turns the second factor on and returns 10 recovery codes once
4. Store the recovery codes somewhere safe. Each one signs you in once when you do not have the app

Turning it on, or off, signs out your other sessions. Turning it off (`POST /api/v1/me/mfa/disable`) and generating new recovery codes (`POST /api/v1/me/mfa/recovery-codes`) need a current code or a recovery code. New recovery codes make the old ones invalid

### Sign in with it

After the password, the server asks for a code, sent to `POST /api/v1/auth/mfa` as `code` or `recovery_code`. Until you enter one, every request except sign-out and the code itself is refused with `mfa_required`. A code works once: the same code is refused on a second sign-in, even within its 30 seconds. Failed codes are throttled like failed passwords

### Require it for a role

No role requires a second factor out of the box, and the first admin is never forced to enroll. An Admin can turn on **Require MFA** for a role. It applies at once, without signing anyone out: a holder without a second factor keeps the session, but every request except enrollment, session info and sign-out is refused with `mfa_enrollment_required` until they enroll. Live connections of that holder close until then. While any of your roles requires it, you cannot turn your second factor off

### Confirm sensitive changes

For accounts that have a second factor, some operations need a code entered in the last 10 minutes. Without one the server refuses with `mfa_stepup_required`; send a code to `POST /api/v1/auth/mfa` and repeat the operation. Accounts without a second factor are not asked

Each `auth.stepup.*` setting in [configuration](configuration.md#runtime-settings) turns one group on or off. All are on by default:

| Setting | Asks before |
| --- | --- |
| `auth.stepup.users_roles` | Changing roles, role assignments and grants, creating service accounts, issuing a password reset link and resetting someone's second factor |
| `auth.stepup.updates` | Changing `updates.*` settings |
| `auth.stepup.tokens` | Creating and revoking API tokens, your own and service accounts' |
| `auth.stepup.hosts` | Creating host enrollment tokens and removing hosts |
| `auth.stepup.secrets` | Stored secret operations, as those features arrive |

Only an Admin can change these settings, and an Admin with a second factor always needs a fresh code to do so

### Reset someone's second factor

When someone loses their authenticator and their recovery codes, a holder of `user.manage` can reset it with `DELETE /api/v1/users/<id>/mfa`, within the same limits as other account changes: only an Admin can reset an Admin. The reset removes the authenticator and the recovery codes and signs the account out everywhere. Without access to the web UI, use [`gw-server admin reset-mfa`](accounts.md#reset-the-second-factor) on the server host

The authenticator secret is stored encrypted like other [secrets](#how-secrets-are-stored), and recovery codes only as hashes

## Sign-in through identity providers

People can also sign in through OIDC providers, Google, Discord and Spotify. See [sign in with an identity provider](sso.md) for the setup, how accounts are linked, when a provider counts as a second factor, and SSO-only mode.

## Outbound connections

When the server contacts another service for a user, such as an identity provider, it refuses addresses on your own network. Loopback, private, shared (`100.64.0.0/10`) and unique-local IPv6 addresses are refused unless listed in the runtime setting `net.allowed_private_hosts`. Link-local addresses, including the cloud metadata service at `169.254.169.254`, and other reserved ranges are always refused. Every address a host name resolves to is checked when the server connects, and every redirect is checked the same way. These connections ignore the `HTTP_PROXY` and `HTTPS_PROXY` environment variables, because behind a proxy the server could only check the proxy's address.

Entries in `net.allowed_private_hosts` can be host names (`idp.lan`), wildcards (`*.lan`), addresses or ranges (`10.0.0.0/8`). A listed host name may resolve to private addresses and may use plain `http://`. A listed address or range only covers URLs that contain that address, never a host name that resolves to it.

## How secrets are stored

Every secret the server stores and must read back later is encrypted before it reaches the database. Each secret gets its own random key, and that key is encrypted with one key-encryption key (KEK). The KEK never goes into the database, the data directory or backups the server makes.

A copy of the database or the data directory alone does not reveal the secrets. The database and the KEK together do.

## Where the key lives

The server uses the first KEK it finds:

1. the file named by `security.kek_file`
2. `$CREDENTIALS_DIRECTORY/gw-kek`, the systemd credential `gw-kek` (`LoadCredential=` or `LoadCredentialEncrypted=`)
3. `/run/secrets/gw_kek`, the Docker secret `gw_kek` (Linux)
4. a file named `kek` next to the config file

With the default config locations, the last step means:

| Platform | Default KEK file | Protection |
| --- | --- | --- |
| Linux | `/etc/gameweaver/kek` | mode 0400, readable by the service user only |
| Docker | `/config/kek` | mode 0400 |
| Windows | `%ProgramData%\Gameweaver\kek` | access limited to `SYSTEM`, `Administrators` and the file owner, the account that created it |

A key file holds 64 hex characters on every platform, so a backed-up key can be restored on any host, including new hardware. The file permissions are what keep other local users out.

Keep the KEK in the config directory, never in the data directory. The server logs a warning at start-up when the KEK is inside `paths.data_dir`, because backups of the data directory would then carry the key that decrypts them.

## First start

When no KEK exists and the database holds no secrets yet, the server creates one at `security.kek_file`, or at the default file when that is not set. It logs a warning that you must back the key up.

If it cannot write there, it stops and prints the command to run, for example:

```text
no key-encryption key was found and none could be created at /etc/gameweaver/kek (Permission denied (os error 13)); run `gw-server secrets init-kek --out /etc/gameweaver/kek` with write access to that location, or set security.kek_file
```

The server never creates a new KEK when the database already holds secrets. It stops and asks you to restore the key instead.

## Create the key yourself

Installers create the key for you. To create it by hand, run as a user that can write to the config directory:

```bash
sudo gw-server secrets init-kek --out /etc/gameweaver/kek
```

Then give the file to the service user:

```bash
sudo chown <service-user> /etc/gameweaver/kek
```

On Windows, run in an elevated PowerShell:

```powershell
gw-server secrets init-kek
```

This writes `%ProgramData%\Gameweaver\kek` when the config file is in its default location. If the service runs under its own account rather than `LocalSystem`, give that account read access:

```powershell
icacls "$env:ProgramData\Gameweaver\kek" /grant "<service-account>:R"
```

For Docker, run `gw-server secrets init-kek --out <path>` once with `<path>` in the host directory your `gw_kek` secret reads from.

`init-kek` never overwrites an existing file.

## Back up the key

Back up the KEK when it is created, and store it apart from database backups. Without the KEK, the encrypted secrets cannot be recovered. With the KEK and a database backup, anyone can read them.

The key file is not encrypted. Anyone who reads a copy of it can decrypt the secrets in any matching database backup, so keep the copy offline or in a password manager or vault.

## Restore the key

The key file is not tied to the machine or account that created it. To restore it, on the same host or new hardware, copy it back to the config directory before the server starts, then restrict it again, because a copied file takes the permissions of its new folder.

On Linux:

```bash
sudo install -m 0400 -o <service-user> <backup-file> /etc/gameweaver/kek
```

On Windows, in an elevated PowerShell:

```powershell
Copy-Item <backup-file> "$env:ProgramData\Gameweaver\kek"
icacls "$env:ProgramData\Gameweaver\kek" /inheritance:r /grant:r "*S-1-5-18:F" "*S-1-5-32-544:F" "*S-1-3-4:F"
```

The SIDs are `SYSTEM`, `Administrators` and the file owner. If the service runs under its own account rather than `LocalSystem`, give that account read access as shown in [create the key yourself](#create-the-key-yourself).

## Rotate the key

Rotation re-encrypts each secret's key under a new KEK in one transaction. The secrets themselves are not decrypted.

1. Stop the server. A running server still holds the old key.
2. Create the new key:

   ```bash
   gw-server secrets init-kek --out /etc/gameweaver/kek.new
   ```

3. Rewrap every secret:

   ```bash
   gw-server secrets rotate-kek --new-kek-file /etc/gameweaver/kek.new
   ```

4. Replace the old key file with the new one:

   ```bash
   mv /etc/gameweaver/kek.new /etc/gameweaver/kek
   ```

5. Start the server and back up the new key.

Database backups taken before the rotation still need the old key. Keep the old key for as long as you keep those backups.

On Windows, use `"$env:ProgramData\Gameweaver\kek.new"` in steps 2 and 3, and in step 4 run `Move-Item -Force "$env:ProgramData\Gameweaver\kek.new" "$env:ProgramData\Gameweaver\kek"`. Moving the file keeps the restricted permissions `init-kek` gave it.

## Limits

Anyone with root or Administrator rights on the server host can read the KEK and decrypt the secrets. The protection covers copies of the database, backups and other users on the host, not a compromised host.

## Game servers on one host share trust

A Woven host belongs to one owner, and every game server on it runs as the same game account and keeps its files under the same servers folder. A game server is not isolated from the other servers on its host:

- a server's processes, including any mod or plugin it loads, can read and change the files of every other server on the host
- a server's processes can read the memory of its own supervisor and of other servers' supervisors, including the secret each supervisor uses to talk to Woven, and can send Woven console lines and exit reports on that server's behalf
- they cannot reach Woven's own files, its keys or the server's secrets, and Woven treats everything a game server sends as untrusted input

Only run mods and plugins you would trust with every game server on that host. Put game servers that must be kept apart on separate hosts.

## How game servers are isolated

Woven never runs a game server as itself. Each server runs as the low-privilege account `gameweaver-game`, under a small supervisor that the operating system owns, so servers keep running while Woven restarts or updates.

| | Linux | Windows |
| --- | --- | --- |
| Runs as | `gameweaver-game`, in the unit `gw-game@<server>.service` | `gameweaver-game`, in the job `Global\gameweaver-<server>` |
| Can write | the servers folder only; the rest of the system is read-only | the servers folder |
| Cannot open | Woven's state, keys and config, backups, SteamCMD homes and scripts, other accounts' processes | Woven's state and keys, backups, SteamCMD homes and scripts |
| Limits | memory (80% of the host by default), 4096 tasks, no CPU cap by default; change them with a drop-in | memory, CPU and process limits per server |

Woven's own account can only start, stop and kill game server units on Linux; it cannot change which account or program a unit runs.

Woven checks the permissions of these folders every time it starts and warns when something has drifted, for example a backups folder the game account can read. On Linux it also warns when `fs.protected_hardlinks` or `fs.protected_symlinks` is off.

### Turn isolation off

Only for a test host: set `isolation = "none"` in the `[runtime]` section of `woven.toml`. Game servers then run as Woven's own account and a game or mod can read Woven's files, including the host key. Woven warns about it every time it starts. On Linux, also add a drop-in so the unit runs as Woven's account:

```bash
sudo systemctl edit gw-game@.service
```

```ini
[Service]
User=gameweaver-woven
Group=gameweaver-woven
```

## Fix start-up errors

| Message | Cause | Fix |
| --- | --- | --- |
| `no key-encryption key was found and none could be created at <path>` | The server cannot write the default location | Run the printed `init-kek` command with write access, or set `security.kek_file` |
| `no key-encryption key was found at <path>, but the database holds <n> encrypted secrets` | The KEK was deleted or is not mounted | Restore the KEK from its backup to that path |
| `the key-encryption key <path> (id <id>) does not match <n> encrypted secrets` | A different KEK, or a rotation whose new key file was not put in place | Restore the matching KEK, or finish step 4 of the rotation |
| warning `the key-encryption key <path> is inside the data directory` | `security.kek_file` points into `paths.data_dir` | Move the file to the config directory and update `security.kek_file` |

## Open the Woven port

Woven hosts connect to the server on TCP port 7443 (`woven.bind`). Allow inbound TCP 7443 from your hosts on the server; the hosts themselves need no inbound ports.

On Linux with ufw:

```bash
sudo ufw allow 7443/tcp
```

On Windows, in an elevated PowerShell:

```powershell
New-NetFirewallRule -DisplayName "Gameweaver Woven" -Direction Inbound -Protocol TCP -LocalPort 7443 -Action Allow
```

- The port speaks TLS 1.3 only and checks the client certificate each host received at enrollment. It has no plain HTTP and no TLS 1.2
- Only enrollment works without a certificate, and each address gets 20 enrollment attempts a minute
- A disabled or removed host is disconnected at once and refused when it reconnects
- Behind a reverse proxy, pass the port through as raw TCP: see [Woven port passthrough](reverse-proxy.md#woven-port-passthrough). The server then sees the proxy's address, so the enrollment limit is shared by every host

Back to the [user guide](README.md).
