# Install the server with Docker

Audience: people who install and run the Gameweaver server in a container.

This page runs the Gameweaver server with Docker Compose. Game servers do not run in this container. They run on hosts with [Woven](install-woven.md).

## Requirements

| Need | Detail |
| --- | --- |
| Docker | Docker Engine with `docker compose` |
| Image | `ghcr.io/rwobig93/gameweaver:<X.Y.Z>`. Pick a release on the [releases page](https://github.com/rwobig93/Gameweaver/releases). amd64 is tested, arm64 is not |
| Port 7080 (TCP) | Web page and API over plain HTTP. Published to your network, see [plain HTTP](#plain-http) |
| Port 7443 (TCP) | Game hosts connect here |

## Prepare the folder

1. Make a folder for Gameweaver and go into it
2. Get the compose file. It is for Gameweaver 0.5.0 and newer:

   ```bash
   curl -fL -o compose.yaml https://raw.githubusercontent.com/rwobig93/Gameweaver/main/packaging/docker/compose.example.yaml
   ```

3. Set the version in a file named `.env`:

   ```text
   GAMEWEAVER_VERSION=<X.Y.Z>
   ```

4. Optional: to keep the data in another folder, add it to `.env`. Then run steps 5 to 7 inside that folder. Without this line, everything is kept next to `compose.yaml`:

   ```text
   GAMEWEAVER_DIR=/opt/gameweaver
   ```

   Use a full path, or one that starts with `./` or `../`

5. Make the folders. The container runs as user `65532` and must own `data` and `secrets`:

   ```bash
   mkdir -p config
   sudo install -d -o 65532 -g 65532 data
   sudo install -d -o 65532 -g 65532 -m 0700 secrets
   ```

6. Create `config/server.toml`:

   ```toml
   [http]
   public_url = "http://192.0.2.10:7080"
   ```

   Put the IP address or name of the Docker machine in place of `192.0.2.10`. `public_url` is exactly the address you type in the browser: the same scheme, name or IP address and port. Game hosts connect to the same name or address; set `public_host` under `[woven]` if they need another one. For HTTPS, see [put it behind a reverse proxy](#put-it-behind-a-reverse-proxy)

7. Create the key that encrypts stored secrets:

   ```bash
   docker run --rm --user 65532:65532 -v "$PWD/secrets:/out" \
     --entrypoint /usr/local/bin/gw-server \
     ghcr.io/rwobig93/gameweaver:<X.Y.Z> secrets init-kek --out /out/kek
   ```

[Back up](backup-and-recovery.md) `secrets/kek` now. Keep it out of `data/` and apart from your database backups.

## Choose the database

SQLite is the default and is enough for most installs. It needs no more preparation. For PostgreSQL, follow [use PostgreSQL](#use-postgresql) before the first start.

The folder `secrets/` holds these files. Nothing creates them for you:

| File | Needed | Content |
| --- | --- | --- |
| `secrets/kek` | Always | The key that encrypts stored secrets. You made it in step 7 |
| `secrets/db_password` | Only with PostgreSQL | The password of the database user |
| `secrets/db_url` | Only with PostgreSQL | The address of the database, with the same password |

## Start the server

```bash
docker compose up -d
```

```bash
docker compose logs gameweaver
```

The first start prints a setup token in the log.

## Check that it works

```bash
docker compose ps
```

The status is `healthy`. Then open the address in `public_url`, for example `http://192.0.2.10:7080`, in a browser. It shows the setup page.

## Plain HTTP

Until a reverse proxy is in front, the page uses plain HTTP: **passwords, the setup token and session cookies can be read on the way**. Use it only on a network you trust, and never forward port 7080 from the internet.

Ports that Docker publishes usually bypass `ufw`, so a `ufw` rule does not close port 7080.

Do not set `http.trusted_proxies` without a reverse proxy. A visitor could then choose the address the server sees, and get around [IP rules](security.md#limit-which-addresses-can-reach-gameweaver) and automatic blocks.

## Put it behind a reverse proxy

These steps are for a proxy installed on the Docker machine itself. Use Docker Engine 28 or newer: older versions on Linux let machines on the same network segment reach a port published on `127.0.0.1`.

1. In `compose.yaml`, put `127.0.0.1:` in front of the web port, so that only this machine reaches it:

   ```yaml
         - "127.0.0.1:7080:7080"
   ```

2. Find the address the proxy connects from, as the container sees it. It is the gateway of the network of this Compose project:

   ```bash
   docker network inspect gameweaver_default --format '{{range .IPAM.Config}}{{.Gateway}}{{end}}'
   ```

3. In `config/server.toml`, set the public address and trust only that address. Here the command printed `172.18.0.1`:

   ```toml
   [http]
   public_url = "https://gameweaver.example.com"
   trusted_proxies = ["172.18.0.1"]
   ```

4. Apply both changes:

   ```bash
   docker compose up -d --force-recreate
   ```

5. Set up the [reverse proxy](reverse-proxy.md) with HTTPS. The examples reach the server at `127.0.0.1:7080`

The gateway can change when the network is created again, for example after `docker compose down`. Check it again then.

For a proxy on another machine, publish the web port on a private address that only the proxy reaches, for example `"10.0.0.5:7080:7080"`, and set `trusted_proxies` to the address of the proxy alone.

## Next steps

1. [Create the first admin](getting-started.md)
2. [Install Woven](install-woven.md) on your game hosts

## Settings

Change `config/server.toml` or set environment variables `GW__SECTION__KEY`, then restart. See [configuration](configuration.md). Leave built-in TLS (`http.tls`) off: the health check uses plain HTTP. For HTTPS, use a [reverse proxy](#put-it-behind-a-reverse-proxy).

The Compose project is named `gameweaver`. For a second install on the same machine, set another name as `COMPOSE_PROJECT_NAME` in its `.env`, and change the ports in its compose file.

The compose file runs the server as a user without rights (`user`), with a read-only image (`read_only`, only `/data` and `/tmp` are writable), without Linux capabilities (`cap_drop`, `no-new-privileges`), with a read-only settings folder, and with keys and passwords as files instead of environment variables. Keep these.

Never mount the Docker socket (`/var/run/docker.sock`) into the container. The server does not need it, and it gives control of the whole machine.

## Use PostgreSQL

The compose file has a PostgreSQL service that is off by default. Turn it on before the first start. A change from SQLite later starts with an empty database.

1. Create `secrets/db_password` and `secrets/db_url` with a new random password. Run this in the folder that holds `secrets/`:

   ```bash
   sudo sh -c '
     umask 077
     password=$(openssl rand -hex 24)
     printf %s "$password" > secrets/db_password
     printf %s "postgres://gameweaver:$password@postgres/gameweaver?sslmode=disable" > secrets/db_url
     chown 65532:65532 secrets/db_password secrets/db_url
   '
   ```

   `sslmode=disable` is right here: the connection stays inside the network of this Compose project. For a database on another machine, see [use PostgreSQL](configuration.md#use-postgresql) in the configuration reference

2. Turn the service on in `.env`, so that every `docker compose` command knows it:

   ```text
   COMPOSE_PROFILES=postgres
   ```

3. In `compose.yaml`, uncomment the three parts marked **PostgreSQL** in the `gameweaver` service. They then look like this:

   ```yaml
       secrets:
         - gw_kek
         - gw_db_url
       environment:
         GW__DATABASE__URL_FILE: /run/secrets/gw_db_url
       depends_on:
         postgres:
           condition: service_healthy
   ```

4. [Start the server](#start-the-server). The first start waits until the database is ready

PostgreSQL reads `db_password` only when it creates its database in `pgdata/`. A new password in the file later does not change the one in the database.

To change the PostgreSQL version later, follow [move to a newer PostgreSQL version](upgrade-postgresql.md). Changing only the number in the compose file does not work.

## Upgrade

The web page shows new releases but cannot update a container. Follow [upgrade a Docker install](updates.md#upgrade-a-docker-install). Coming from 0.4.0 or older, first read [version 0.5.0 and the web port](updates.md#version-050-and-the-web-port).

## Back up

Follow [back up with Docker](backup-and-recovery.md#back-up-with-docker).

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| The browser says the connection is refused | Run `docker compose ps`. The web port must read `0.0.0.0:7080->7080/tcp`. If it starts with `127.0.0.1`, remove `127.0.0.1:` from the port line in `compose.yaml`. If it ends in `->8080/tcp`, end the line in `:7080`. Then run `docker compose up -d` |
| The sign-in or setup page says the address does not match | Set `http.public_url` to exactly the address in the browser, then run `docker compose restart gameweaver` |
| Compose says `GAMEWEAVER_VERSION` must be set | Create the `.env` file next to the compose file |
| Compose says `depends on undefined service "postgres"` | Add `COMPOSE_PROFILES=postgres` to `.env` |
| Compose says `undefined volume` | Start `GAMEWEAVER_DIR` with `/`, `./` or `../` |
| The log says `cannot read secret file /run/secrets/gw_db_url` | Uncomment `- gw_db_url` under `secrets` of the `gameweaver` service, then run `sudo chown 65532 secrets/db_url` |
| The log says `server does not support TLS` | Add `?sslmode=disable` to the end of the address in `secrets/db_url` |
| The database does not start and its log says `in 18+, these Docker images are configured to store database data` | The files in `pgdata/` are from an older PostgreSQL version. Follow [move to a newer PostgreSQL version](upgrade-postgresql.md) |
| The log shows a permission error on `/data` | `sudo chown 65532:65532 data` |
| The log says the key-encryption key cannot be read | `sudo chown 65532 secrets/kek` |
| The status is `unhealthy` | Read `docker compose logs gameweaver`. Check that `http.tls` is not set |
| All users seem to come from one Docker address | Behind a reverse proxy, follow [put it behind a reverse proxy](#put-it-behind-a-reverse-proxy). Without one, leave `http.trusted_proxies` unset, see [plain HTTP](#plain-http) |

Back to the [user guide](README.md).
