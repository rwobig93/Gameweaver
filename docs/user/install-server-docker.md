# Install the server with Docker

Audience: people who install and run the Gameweaver server in a container.

The server image is small, runs as a non-root user and has no shell. It carries the signed Woven bundle of its release, so the server can install and update Woven on your hosts without reaching the internet. Woven itself does not run in the container: it manages game servers on each host and is installed there (see [install Woven](install-woven.md)).

The amd64 image is the tested one. The arm64 image is built from the same files but is not tested.

## Requirements and ports

You need Docker Engine with the Compose plugin (`docker compose`) and a reverse proxy for HTTPS. Publish port 8080 (web interface and API) to the proxy only, and port 7443 (TCP, Woven listener) to your hosts. Plain HTTP carries sign-in cookies and passwords in the clear, so do not expose 8080 directly. The image also carries the Woven installers of its release (see [install Woven from the server](install-woven.md#install-woven-from-the-server)); **Admin > Updates** lists the size of each file.

## Image tags

Images are published to the Gameweaver project's container registry as `<registry>/gameweaver/server`, where `<registry>` is the registry host followed by the project's group, `<registry-host>/<group>`. The release page of each version names the image with its digest, for example `<registry>/gameweaver/server@sha256:<digest>`.

| Tag | Meaning |
| --- | --- |
| `X.Y.Z` | One release, never changes. Pre-releases carry a suffix such as `0.2.0-rc.1` |
| `latest-vX` | The newest release of major version X, for example `latest-v0` |
| `develop` | The newest development build, overwritten on every build. For testing only |

The examples use `latest-v0`. For production, pin a version and its digest (`server:0.1.0@sha256:<digest>`) so a restart never changes the version by surprise. The release notes list each digest.

## Prepare the directories

Create these next to your compose file:

```text
config/server.toml   settings, mounted read-only
data/                database, backups and state, writable by the container user
secrets/kek          the key-encryption key
```

The container runs as user and group `65532`. It cannot write to a directory owned by someone else, so give it the data directory:

```bash
mkdir -p config data secrets
sudo chown 65532:65532 data
```

Create `config/server.toml` with at least the public address you will reach the server at:

```toml
[http]
public_url = "https://gameweaver.example.com"
# The address the reverse proxy connects from, as seen inside the container (the Docker network gateway)
trusted_proxies = ["172.16.0.0/12"]

[woven]
public_host = "gameweaver.example.com"
```

The image sets `http.bind` to `0.0.0.0:8080` and the data directory to `/data` through environment variables, which override the file. Every other setting is on the [configuration](configuration.md) page, and any setting can also be passed as an environment variable `GW__SECTION__KEY`.

## Create the key-encryption key

The server encrypts stored secrets with one key-encryption key (KEK). Create it once, before the first start, from the image:

```bash
sudo install -d -o 65532 -g 65532 -m 0700 secrets
docker run --rm --user 65532:65532 -v "$PWD/secrets:/out" \
  --entrypoint /usr/local/bin/gw-server \
  <registry>/gameweaver/server:latest-v0 secrets init-kek --out /out/kek
```

Compose mounts the file as the secret `gw_kek` at `/run/secrets/gw_kek`, which the server finds without any setting. The key must never be under `data/`: backups of the data directory would then carry the key that decrypts them. Back it up now and keep it apart from your data backups; without it the encrypted secrets cannot be recovered. See [security](security.md#where-the-key-lives).

## Start the server

Copy [compose.example.yaml](../../packaging/docker/compose.example.yaml), set the `image` line to your registry, and start it:

```bash
docker compose up -d
docker compose logs gameweaver
```

The first start prints a one-time setup token to the log. Open the web UI through your proxy, enter the token and create the first admin (see [accounts](accounts.md#create-the-first-admin)). The container reports `healthy` in `docker compose ps` once the server answers its health check.

Put a reverse proxy with HTTPS in front of port 8080, see [reverse proxy](reverse-proxy.md). The example publishes it on `127.0.0.1` only. Woven hosts connect to port 7443, which must be reachable from them. The container health check uses plain HTTP on the container's own port 8080, so leave built-in TLS (`http.tls`) off and let the proxy terminate TLS.

## What the example locks down

| Setting | Why |
| --- | --- |
| `user: 65532:65532` | The server never needs root |
| `read_only: true` and `tmpfs: /tmp` | Only `/data` and `/tmp` are writable, so a compromised process cannot change the image |
| `cap_drop: [ALL]` and `no-new-privileges` | The server needs no Linux capabilities and cannot gain any |
| `./config:/config:ro` | The server reads its settings and never changes them |
| File secrets | Keys and passwords stay out of environment variables, `docker inspect` output and logs |

Never mount the Docker socket (`/var/run/docker.sock`) into the container, here or anywhere else. Whoever controls the socket controls every container and, in practice, the whole machine. The server does not need it: it does not start containers, and hosts are managed by Woven, not by Docker.

## Use PostgreSQL

SQLite in `data/` is the default and is enough for most installs. To use PostgreSQL, write the password and the connection URL into the secret files and start the optional service:

```bash
umask 077
printf '%s' "<password>" > secrets/db_password
printf '%s' "postgres://gameweaver:<password>@postgres/gameweaver" > secrets/db_url
sudo chown 65532 secrets/db_url
```

Uncomment the `environment` and `depends_on` lines of the `gameweaver` service in the compose file, then run `docker compose --profile postgres up -d`. Keep the password free of characters that need URL escaping, or escape them.

## Upgrade

Docker installs cannot update themselves from the web UI. The Updates page shows when a new release is available; use the steps below.

1. Back up first (next section)
2. Change the `image` line to the new tag, ideally with its digest
3. Run `docker compose pull` then `docker compose up -d`

The new image carries the Woven bundle of its release, so a server upgrade also changes which Woven version the server offers to your hosts; update the hosts afterwards from the Updates page. The container has no automatic rollback: to go back, restore the backup and start the previous image tag. A release can change the database in a way an older version cannot read, so restore the backup you took before upgrading. See [updates](updates.md#upgrade-a-docker-install).

## Back up

Back up two things separately:

- `data/`, copied while the container is stopped, or a database backup from `gw-server backup` run with `docker compose exec gameweaver /usr/local/bin/gw-server backup --out /data/backups/db.sqlite3` (see [updates](updates.md#back-up-and-restore-the-database)). The data directory holds the database, the backups the server made and the setup state
- the KEK file (`secrets/kek`). Store it somewhere other than your data backups

Restoring needs both: the data and the KEK that encrypted it.

## Troubleshooting

| Symptom | Fix |
| --- | --- |
| The container restarts and the log shows a permission error on `/data` | `sudo chown 65532:65532 data` |
| The log reports the key-encryption key cannot be read | The file `secrets/kek` must be readable by uid 65532 (`chown 65532 secrets/kek`, mode 0400) |
| `docker compose ps` shows `unhealthy` | The server is not answering `/healthz`; read `docker compose logs gameweaver`. Check that `http.tls` is not set |
| Users appear to come from the Docker gateway address | Add the proxy's address as seen inside the container to `http.trusted_proxies` |
