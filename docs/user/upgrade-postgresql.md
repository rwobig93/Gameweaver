# Move to a newer PostgreSQL version

Audience: people who run the Gameweaver server with PostgreSQL.

PostgreSQL cannot read the files of another major version. The major version is the first number: 17 and 19 are two of them. To change it, you save the database, start the new version with an empty one, and load the saved database into it.

You can skip versions. This page uses 17 to 19 as the example and works the same for others. Gameweaver supports PostgreSQL 16 to 19.

A change of the second number, such as 19.0 to 19.1, needs none of this. With Docker, run `docker compose pull` and `docker compose up -d`.

## Before you start

- Gameweaver is offline during the move. Game servers keep running
- You need free disk space for a second copy of the database
- Do not update Gameweaver at the same time

## Move with Docker

These steps are for the PostgreSQL service of the [compose file](install-server-docker.md#use-postgresql). Run them in the folder of your compose file. Replace `<date>` by today's date.

### Save the database

1. Stop the Gameweaver server:

   ```bash
   docker compose stop gameweaver
   ```

2. Save the database to a file. The file holds account data, so only you can read it:

   ```bash
   (umask 077; docker compose exec -T postgres pg_dump -U gameweaver -Fc gameweaver > db-<date>.dump)
   ```

3. Check that the file can be read. It lists the tables:

   ```bash
   docker compose exec -T postgres pg_restore --list < db-<date>.dump
   ```

Go on only when the list appears without an error.

### Start the new version

1. Stop everything:

   ```bash
   docker compose down
   ```

2. Keep the old database files under another name. When you use `GAMEWEAVER_DIR`, `pgdata` is in that folder:

   ```bash
   sudo mv pgdata pgdata-old
   ```

3. Keep a copy of the compose file:

   ```bash
   cp compose.yaml compose-old.yaml
   ```

4. In `compose.yaml`, change the version of the `postgres` service:

   ```yaml
       image: postgres:19-alpine
   ```

5. Coming from version 17 or older, also change where its files go. Remove `/data` from the end of the line:

   ```yaml
         - ${GAMEWEAVER_DIR:-.}/pgdata:/var/lib/postgresql
   ```

6. Start the database alone. It creates an empty database with the password in `secrets/db_password`:

   ```bash
   docker compose up -d --wait postgres
   ```

7. Wait until the new database is ready. The command ends when it is:

   ```bash
   docker compose exec postgres sh -c 'until pg_isready -q -h 127.0.0.1; do sleep 1; done'
   ```

### Load the database

1. Load the file:

   ```bash
   docker compose exec -T postgres pg_restore -U gameweaver -d gameweaver --exit-on-error < db-<date>.dump
   ```

   No output means that it worked

2. Let PostgreSQL measure the tables, so that it is fast from the start:

   ```bash
   docker compose exec postgres psql -U gameweaver -c ANALYZE
   ```

3. Start the server:

   ```bash
   docker compose up -d --wait
   ```

4. Check the version:

   ```bash
   docker compose exec postgres psql -U gameweaver -c "SELECT version()"
   ```

Open Gameweaver. Everyone is still signed in, and your servers and settings are there.

Keep `pgdata-old` and the saved file for some days, then delete them. Only the `gameweaver` database moves. If you added other databases to this service, save and load each of them too.

### Go back with Docker

This brings back the old database. Everything changed since the move is lost.

```bash
docker compose down
```

```bash
sudo mv pgdata pgdata-new
```

```bash
sudo mv pgdata-old pgdata
```

```bash
mv compose-old.yaml compose.yaml
```

```bash
docker compose up -d --wait
```

## Move your own PostgreSQL

For a PostgreSQL that you installed yourself. With a hosted database, use the upgrade of your provider.

### On Debian and Ubuntu

The packages come with a tool that moves every database of the machine and keeps the port.

1. Install the new version, for example `postgresql-19`
2. Stop Gameweaver:

   ```bash
   sudo systemctl stop gameweaver-server
   ```

3. List the database servers of the machine:

   ```bash
   pg_lsclusters
   ```

   If the list has a `19 main`, the packages made an empty one that is in the way. Remove it, unless you already use it:

   ```bash
   sudo pg_dropcluster 19 main --stop
   ```

4. Move the old one:

   ```bash
   sudo pg_upgradecluster 17 main
   ```

5. Start Gameweaver:

   ```bash
   sudo systemctl start gameweaver-server
   ```

6. When everything works, remove the old one:

   ```bash
   sudo pg_dropcluster 17 main
   ```

To go back before step 6, stop Gameweaver and follow [the manual of pg_upgradecluster](https://manpages.debian.org/stable/postgresql-common/pg_upgradecluster.1.en.html).

### On other systems

Run the old and the new PostgreSQL side by side and copy Gameweaver's data with the tools of the new version.

1. On the new PostgreSQL, create the same user and an empty database that belongs to it:

   ```sql
   CREATE ROLE gameweaver LOGIN;
   ```

   ```text
   \password gameweaver
   ```

   ```sql
   CREATE DATABASE gameweaver OWNER gameweaver;
   ```

2. Stop Gameweaver
3. Save the data from the old one:

   ```bash
   pg_dump -h <old host> -p <old port> -U gameweaver -Fc --schema=gameweaver -f gameweaver.dump gameweaver
   ```

4. Load it into the new one:

   ```bash
   pg_restore -h <new host> -p <new port> -U gameweaver -d gameweaver --no-owner --exit-on-error gameweaver.dump
   ```

5. Put the new host and port into the address of the database, in the file that [`database.url_file`](configuration.md#use-postgresql) names
6. Start Gameweaver

### Update the client tools

Gameweaver saves the database before it updates itself. For that it needs the [PostgreSQL client tools](updates.md#postgresql-client-tools) of the new version. Install them together with it. If `updates.pg_bin_dir` is set, change it to the new folder.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| `in 18+, these Docker images are configured to store database data` | The old files are still in `pgdata/`, or the volume still ends in `/data`. The old files are unchanged. Do the steps of [start the new version](#start-the-new-version) |
| `password authentication failed for user "gameweaver"` | The new database took the password in `secrets/db_password`, but `secrets/db_url` has another one. Put the password of `db_url` into the database: `docker compose exec postgres psql -U gameweaver -c "\password"` |
| `schema "gameweaver" already exists` | The server started before you loaded the file. Stop it, then [replace the database by the backup](backup-and-recovery.md#restore-with-docker) |
| `the database system is shutting down` while you load the file | The new database was still being created, and nothing was loaded. Run the command again |
| `unsupported version` from `pg_restore` | The file was saved with newer tools than the ones that load it. Use the tools of the new version for both |

Back to the [user guide](README.md).
