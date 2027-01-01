# Back up and recover Gameweaver

Audience: people who run the Gameweaver server.

This page saves and restores the Gameweaver server: accounts, roles, servers, settings and the audit log. To back up the worlds and save files of a game server, see [backups](backups.md).

## What to keep

| What | Linux | Windows | Docker |
| --- | --- | --- | --- |
| Database backup (two files, below) | where you write it | where you write it | under `data/` |
| Settings file | `/etc/gameweaver/server.toml` | `%ProgramData%\Gameweaver\server.toml` | `config/server.toml` |
| Key-encryption key | `/etc/gameweaver/kek` | `%ProgramData%\Gameweaver\kek` | `secrets/kek` |

Store the key apart from the database backups. Without it, saved passwords and other secrets cannot be read.

A database backup is the backup file and `<file>.json`. Keep both together. The server can keep running while you take it.

## Back up on Linux

Create a folder once:

```bash
sudo install -d -o gameweaver -g gameweaver -m 0700 /var/backups/gameweaver
```

```bash
sudo -u gameweaver gw-server backup --out /var/backups/gameweaver/db-<date>.sqlite3
```

Each backup needs a new file name.

## Back up on Windows

In an elevated PowerShell:

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" backup --out C:\GameweaverBackups\db-<date>.sqlite3
```

## Back up with Docker

```bash
docker compose exec gameweaver /usr/local/bin/gw-server backup --out /data/backups/db-<date>.sqlite3
```

The files appear in `data/backups/`. The `data` folder is next to your compose file, or in the folder you set as `GAMEWEAVER_DIR`. Copy the files to another machine.

With the PostgreSQL service of the compose file, that command cannot work, because the server image has no PostgreSQL tools. Use the ones of the database container. This writes one file to the folder you are in:

```bash
(umask 077; docker compose exec -T postgres pg_dump -U gameweaver -Fc gameweaver > db-<date>.dump)
```

## Restore on Linux

A restore replaces the current database.

```bash
sudo systemctl stop gameweaver-server
```

```bash
sudo -u gameweaver gw-server restore --from /var/backups/gameweaver/db-<date>.sqlite3 --yes
```

```bash
sudo systemctl start gameweaver-server
```

## Restore on Windows

In an elevated PowerShell:

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" service stop
```

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" restore --from C:\GameweaverBackups\db-<date>.sqlite3 --yes
```

```powershell
& "$env:ProgramFiles\Gameweaver\Server\gw-server.exe" service start
```

## Restore with Docker

```bash
docker compose stop gameweaver
```

```bash
docker compose run --rm --entrypoint /usr/local/bin/gw-server gameweaver restore --from /data/backups/db-<date>.sqlite3 --yes
```

```bash
docker compose start gameweaver
```

With the PostgreSQL service of the compose file, stop the server, then check that the backup can be read:

```bash
docker compose exec -T postgres pg_restore --list < db-<date>.dump
```

Replace the database by the backup:

```bash
docker compose exec postgres dropdb -U gameweaver --force gameweaver
```

```bash
docker compose exec postgres createdb -U gameweaver gameweaver
```

```bash
docker compose exec -T postgres pg_restore -U gameweaver -d gameweaver --exit-on-error < db-<date>.dump
```

Then start the server. This way of restoring brings back everything as it was: people stay signed in, API tokens revoked since the backup work again, and later audit entries are gone. Revoke those tokens again.

## After a restore

After a restore with `gw-server restore`:

- Everyone is signed out, and API tokens revoked since the backup stay revoked
- The audit entries written since the backup are kept
- The command prints the account changes it undid. Make them again if you need them

Sign in to check that the restore worked.

## Move to a new machine

1. Install the same version or a newer one on the new machine
2. Stop the server
3. Copy the old `server.toml` and key over the new ones, with the same owner and permissions
4. Copy both backup files and restore as above
5. Start the server

A server cannot use a database from a newer version. It stops with `the database schema is newer than this server`.

On PostgreSQL, backup and restore need the [PostgreSQL client tools](updates.md#postgresql-client-tools).

To change the PostgreSQL version, see [move to a newer PostgreSQL version](upgrade-postgresql.md).

Back to the [user guide](README.md).
