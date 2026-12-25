# Install the server with Docker

Audience: people who install and run the Gameweaver server in a container.

This page runs the Gameweaver server with Docker Compose. Game servers do not run in this container. They run on hosts with [Woven](install-woven.md).

## Requirements

| Need | Detail |
| --- | --- |
| Docker | Docker Engine with `docker compose` |
| Image | `ghcr.io/rwobig93/gameweaver:<X.Y.Z>`. Pick a release on the [releases page](https://github.com/rwobig93/Gameweaver/releases). amd64 is tested, arm64 is not |
| Port 8080 (TCP) | Web page and API. Reach it through a [reverse proxy](reverse-proxy.md) with HTTPS |
| Port 7443 (TCP) | Game hosts connect here |

## Prepare the folder

1. Make a folder for Gameweaver and go into it
2. Get the compose file:

   ```bash
   curl -fL -o compose.yaml https://raw.githubusercontent.com/rwobig93/Gameweaver/main/packaging/docker/compose.example.yaml
   ```

3. Set the version in a file named `.env`:

   ```text
   GAMEWEAVER_VERSION=<X.Y.Z>
   ```

4. Make the folders. The container runs as user `65532` and must own `data` and `secrets`:

   ```bash
   mkdir -p config
   sudo install -d -o 65532 -g 65532 data
   sudo install -d -o 65532 -g 65532 -m 0700 secrets
   ```

5. Create `config/server.toml`. Use the address you will open in the browser:

   ```toml
   [http]
   public_url = "https://gameweaver.example.com"
   # Where the reverse proxy connects from, as the container sees it
   trusted_proxies = ["172.16.0.0/12"]

   [woven]
   public_host = "gameweaver.example.com"
   ```

6. Create the key that encrypts stored secrets:

   ```bash
   docker run --rm --user 65532:65532 -v "$PWD/secrets:/out" \
     --entrypoint /usr/local/bin/gw-server \
     ghcr.io/rwobig93/gameweaver:<X.Y.Z> secrets init-kek --out /out/kek
   ```

[Back up](backup-and-recovery.md) `secrets/kek` now. Keep it out of `data/` and apart from your database backups.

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

The status is `healthy`.

## Next steps

1. Set up a [reverse proxy](reverse-proxy.md) with HTTPS. The compose file publishes port 8080 on this machine only
2. [Create the first admin](getting-started.md)
3. [Install Woven](install-woven.md) on your game hosts

## Settings

Change `config/server.toml` or set environment variables `GW__SECTION__KEY`, then restart. See [configuration](configuration.md). Leave built-in TLS (`http.tls`) off. The proxy handles HTTPS.

The compose file runs the server as a user without rights (`user`), with a read-only image (`read_only`, only `/data` and `/tmp` are writable), without Linux capabilities (`cap_drop`, `no-new-privileges`), with a read-only settings folder, and with keys and passwords as files instead of environment variables. Keep these.

Never mount the Docker socket (`/var/run/docker.sock`) into the container. The server does not need it, and it gives control of the whole machine.

## Use PostgreSQL

SQLite is the default and is enough for most installs.

1. Write the secret files. Use a password without characters that need URL escaping:

   ```bash
   umask 077
   printf '%s' "<password>" > secrets/db_password
   printf '%s' "postgres://gameweaver:<password>@postgres/gameweaver" > secrets/db_url
   sudo chown 65532 secrets/db_url
   ```

2. Remove the `#` from the `environment` and `depends_on` lines of the `gameweaver` service in the compose file
3. Start:

   ```bash
   docker compose --profile postgres up -d
   ```

## Upgrade

The web page shows new releases but cannot update a container. Follow [upgrade a Docker install](updates.md#upgrade-a-docker-install).

## Back up

Follow [back up with Docker](backup-and-recovery.md#back-up-with-docker).

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| Compose says `GAMEWEAVER_VERSION` must be set | Create the `.env` file next to the compose file |
| The log shows a permission error on `/data` | `sudo chown 65532:65532 data` |
| The log says the key-encryption key cannot be read | `sudo chown 65532 secrets/kek` |
| The status is `unhealthy` | Read `docker compose logs gameweaver`. Check that `http.tls` is not set |
| All users seem to come from one Docker address | Add that address to `http.trusted_proxies` |

Back to the [user guide](README.md).
