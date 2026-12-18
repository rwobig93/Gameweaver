# Manage accounts

Audience: people who install and run Gameweaver.

This page covers creating the first admin account and recovering access from the server host when nobody can sign in. Neither needs email, so both work before SMTP is set up.

## Create the first admin

A new installation has no accounts and no default password. On its first start the server creates a one-time setup token and prints it to standard output, not to the log file:

```text
First-run setup: open the web UI and enter this setup token to create the admin account:

    <token>
```

The token is also stored in `setup-token` in the data directory, readable only by the service user, until setup completes. Where to find it:

| Install | Where the token is |
| --- | --- |
| Linux service | the journal of the first start (`journalctl -u <unit>`), or `/var/lib/gameweaver/setup-token` |
| Docker | `docker logs <container>` output of the first start, or `/data/setup-token` inside the container |
| Windows service | `%ProgramData%\Gameweaver\data\setup-token` |

Open the web UI, enter the token, and choose the admin's username, email address and password. The account holds the built-in Admin role (see [permissions](permissions.md)) and works at once; email is configured afterwards. The token stops working when setup completes, and the file is deleted.

Later starts do not print a new token. While setup is still pending they print where the existing token is.

## Recover access from the server host

`gw-server admin` commands change accounts directly in the database. Run them on the server host, as a user that can read the config file and the data directory. They work while the server is running or stopped.

Every command signs the account out of all its sessions and writes an audit line with actor `local-cli` to standard error and to the [audit log](audit.md).

Pass `--config <path>` when the config file is not in its default location.

### Reset a password

Print a one-time reset link, valid for one hour:

```bash
gw-server admin reset-password --user <username>
```

Open the link in a browser and choose a new password. Without `http.public_url` the command prints the path and token to open on your server's address instead.

Or set the password directly, reading it from standard input so it never appears in the process list or shell history:

```bash
gw-server admin reset-password --user <username> --password-stdin < <file-with-password>
```

### Reset the second factor

```bash
gw-server admin reset-mfa --user <username>
```

This removes the account's authenticator and recovery codes and signs it out everywhere. The next sign-in needs only the password. See [second factor](security.md#second-factor) for resetting it from the web UI instead

### Re-enable a disabled account

```bash
gw-server admin enable --user <username>
```

### Issue a new setup token

When no enabled account holds the Admin role, for example after restoring an old database, issue a new setup token and create a new admin in the web UI. Gameweaver itself refuses to disable or demote the last enabled Admin:

```bash
gw-server admin setup-token
```

The command refuses while any enabled account holds the Admin role; reset that account's password or re-enable it instead.

### Run the commands in Docker

```bash
docker exec -i <container> gw-server admin reset-password --user <username>
```

### Run the commands on Windows

In an elevated PowerShell:

```powershell
gw-server admin reset-password --user <username>
```

## Who can recover accounts

Host access is the trust boundary. Anyone who can run `gw-server admin` with read access to the config file and write access to the database and data directory can take over any account, including admins. Protect the server host, the data directory and the key-encryption key as you would the admin password. See [security](security.md).

Back to the [user guide](README.md).
