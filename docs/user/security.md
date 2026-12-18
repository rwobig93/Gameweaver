# Secure your installation

Audience: people who install and run Gameweaver.

This page covers accounts and sign-in, and secrets at rest: how the server encrypts stored secrets, where the key lives, how to back it up and how to rotate it.

## Accounts and sign-in

There are no default credentials. On first start the server prints a one-time setup token, and the first admin account is created with it in the web UI. See [accounts](accounts.md) for the setup steps and for recovering access from the server host.

- Passwords are 12 to 128 characters with no composition rules. They are stored as Argon2id hashes; the cost settings are under `security` in [configuration](configuration.md). Hashes made with older settings are upgraded at the next sign-in
- A failed sign-in always returns the same message, whether the account exists or not
- Each address gets 5 rapid sign-in attempts, then one every 12 seconds; repeated bursts wait longer, up to 15 minutes. Each account gets 10 failed attempts before the same backoff applies. There is no permanent lockout. Behind a reverse proxy, list it in `http.trusted_proxies` so limits apply to the real client address
- Sessions live on the server. The browser holds a random session id in a cookie the page scripts cannot read. A session ends after 30 minutes without use or 7 days after sign-in, whichever comes first (`security.session_idle_minutes`, `security.session_absolute_hours`)
- Signing in, and changing your password, gives the session a new id. Changing your password signs out every other session; "sign out everywhere" ends them all. Disabling an account ends its sessions at once
- With an `https://` `http.public_url` the cookie is `__Host-gw_session` and is only sent over HTTPS. With an `http://` public URL the cookie is `gw_session` without the HTTPS-only flag, and the web UI warns about it; use HTTPS for anything beyond a trusted LAN
- Requests that change data must come from the web UI's own origin; requests from other sites are refused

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

## Fix start-up errors

| Message | Cause | Fix |
| --- | --- | --- |
| `no key-encryption key was found and none could be created at <path>` | The server cannot write the default location | Run the printed `init-kek` command with write access, or set `security.kek_file` |
| `no key-encryption key was found at <path>, but the database holds <n> encrypted secrets` | The KEK was deleted or is not mounted | Restore the KEK from its backup to that path |
| `the key-encryption key <path> (id <id>) does not match <n> encrypted secrets` | A different KEK, or a rotation whose new key file was not put in place | Restore the matching KEK, or finish step 4 of the rotation |
| warning `the key-encryption key <path> is inside the data directory` | `security.kek_file` points into `paths.data_dir` | Move the file to the config directory and update `security.kek_file` |

Back to the [user guide](README.md).
