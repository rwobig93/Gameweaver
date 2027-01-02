# Configure the server

Audience: people who install and run Gameweaver. This page lists every server setting.

The server reads a TOML file, then applies environment variables on top. Check your settings without starting the server:

```bash
gw-server config check --config /etc/gameweaver/server.toml
```

An unknown key fails the check with the key path, for example `http.bogus: unknown field`.

## Config file location

`gw-server run` uses the first of these:

1. `--config <path>`
2. the `GW_CONFIG` environment variable
3. `/config/server.toml` in the Docker image layout
4. `/etc/gameweaver/server.toml` on Linux, `%ProgramData%\Gameweaver\server.toml` on Windows

A missing file at an explicit path is an error. A missing file at the default location means built-in defaults. The data directory defaults to `/data` in Docker, `/var/lib/gameweaver` on Linux and `%ProgramData%\Gameweaver\data` on Windows.

A commented example is in [server.example.toml](../../crates/gw-server/config/server.example.toml).

## Settings

| Section and key | Default | Meaning |
| --- | --- | --- |
| `http.bind` | `127.0.0.1:7080` | Listener for the web UI and API |
| `http.public_url` | unset | The address people type to open Gameweaver, `http://` or `https://`; changes and live updates from other addresses are refused. See [plain HTTP](getting-started.md#use-gameweaver-over-plain-http) |
| `http.trusted_proxies` | `[]` | Proxy addresses or CIDR ranges whose `X-Forwarded-For` and `Forwarded` headers are trusted |
| `http.body_limit_bytes` | `2097152` | Largest accepted request body; profile create, update and preview requests use `profiles.max_file_bytes` and catalog and portable imports use `catalog.max_import_bytes` instead when those are larger, and game file uploads use `files.max_upload_bytes` |
| `http.request_timeout_secs` | `30` | Per-request timeout |
| `http.csp_report_only` | `false` | Send the Content-Security-Policy as report-only while testing a change |
| `http.web_dir` | unset | Serve the web UI from this directory instead of the embedded build; `GW_WEB_DIR` sets it from the environment |
| `http.tls.cert_file` | unset | PEM certificate chain for built-in HTTPS; set together with `key_file` |
| `http.tls.key_file` | unset | PEM private key for built-in HTTPS |
| `woven.bind` | `0.0.0.0:7443` | Listener Woven hosts connect to |
| `woven.public_host` | unset | Name Woven hosts use to reach the server; falls back to the host of `http.public_url` |
| `database.url` | SQLite file in the data directory | Connection URL |
| `database.url_file` | unset | File holding the connection URL |
| `database.max_connections` | `10` | Maximum pooled connections |
| `security.kek_file` | unset | File holding the key-encryption key for secrets at rest; see [security](security.md) |
| `audit.retention_days` | `365` | Days audit events are kept; `0` keeps them forever; see [audit log](audit.md) |
| `security.session_idle_minutes` | `30` | A session unused this long ends |
| `security.session_absolute_hours` | `168` | A session ends this long after sign-in, used or not |
| `security.cookie_secure` | `true` | Send session cookies over HTTPS only; applies only when `http.public_url` is unset, otherwise its scheme decides |
| `security.password_memory_kib` | `65536` | Argon2id memory per password hash, at least `19456` |
| `security.password_iterations` | `3` | Argon2id passes, at least `2` |
| `security.password_parallelism` | `1` | Argon2id lanes, `1` to `16` |
| `security.password_hash_concurrency` | `2` | Password hashes computed at once; peak memory is this times `password_memory_kib` |
| `jobs.daily_time` | `04:00` | Time of day, 24-hour `HH:MM`, at which daily jobs run; see [background jobs](#background-jobs) |
| `jobs.timezone` | `UTC` | IANA time zone name such as `Europe/Berlin` for `jobs.daily_time` and for daily and cron schedules |
| `api.public_spec` | `false` | Serve `/api/openapi.json` to anonymous callers; see [using the API](api.md) |
| `log.level` | `info` | Filter such as `info` or `gw_server=debug` |
| `log.format` | `text` | `text` or `json` |
| `log.dir` | unset | Directory for daily-rotated log files; stderr when unset |
| `paths.data_dir` | platform default | Database, backups and other state |
| `updates.pg_bin_dir` | unset | Absolute directory holding `pg_dump` and `pg_restore` for update snapshots and `gw-server backup` on PostgreSQL; without it only root- or Administrators-owned `PATH` directories are searched; see [PostgreSQL client tools](updates.md#postgresql-client-tools) |
| `updates.woven_bundle_dir` | unset | Absolute directory of the signed Woven bundle, replacing the folder of the install kind; for development runs. Never a runtime setting; see [where the bundle lives](updates.md#where-the-bundle-lives) |

## Background jobs

`jobs.daily_time` and `jobs.timezone` set when daily jobs run. The time is relative to the clock of the zone, not to when the server started, so it follows daylight saving time changes. The server checks both values at start and in `gw-server config check`; an invalid time or an unknown zone name fails with the key in the message.

```toml
[jobs]
daily_time = "03:30"
timezone = "Europe/Berlin"
```

Operators with the `jobs.manage` permission list, run, disable and reschedule jobs; see [administer the server](admin.md).

## Runtime settings

The config file holds what the server needs before it can start: addresses, the database, key locations and logging. Everything else that administrators change while the server runs is a runtime setting, stored in the database and applied at once without a restart. Holders of the `settings.manage` permission list and change them with `GET` and `PATCH` on `/api/v1/settings`; a `PATCH` changes every key it names or none, and a value of `null` restores a key to its default. An invalid value is refused with `400` and the reason for each key.

<!-- sync:settings -->

| Setting | Default | Meaning |
| --- | --- | --- |
| `auth.registration_enabled` | `false` | Let people create their own accounts from the sign-in page. Only an Admin can turn it on, after SMTP is verified (`409 smtp_not_ready` before); it has no effect while `auth.sso_only` is on. See [accounts](accounts.md#let-people-register) |
| `auth.sso_only` | `false` | Hide the local sign-in form; it stays reachable at `/login?local=1`. Only an Admin can turn it on, after an Admin has used a provider; see [SSO](sso.md#use-sso-only-mode) |
| `net.allowed_private_hosts` | `[]` | Private or loopback hosts the server may contact on behalf of users |
| `metrics.host_retention_days` | `14` | Days to keep one-minute host metric history, 1 to 365; see [hosts](hosts.md#live-metrics) |
| `commands.retention_days` | `30` | Days to keep finished activities (succeeded, failed, canceled or expired) before the daily `commands.retention` job deletes them, 1 to 365; only an Admin can change it; see [activity](activity.md#history) |
| `files.max_upload_bytes` | `2147483648` | Largest game file in bytes that can be uploaded or fetched by a version check, 1 MiB to 64 GiB; only an Admin can change it; see [manual games](manual-games.md#add-a-game-and-upload-a-file) |
| `users.avatar_max_bytes` | `1048576` | Largest avatar upload in bytes, 16 KiB to 16 MiB; the picture is stored again as a PNG of at most 256 by 256 pixels; see [themes and avatar](themes.md#avatar) |
| `catalog.public_export` | `false` | Let anyone without an account read the catalog `changes` and `export` routes; only an Admin can change it; see [sharing catalogs](games.md#sharing-catalogs) |
| `catalog.upstream_url` | empty | Base URL (https) of an upstream catalog imported once a day; only an Admin can change it; see [sharing catalogs](games.md#follow-an-upstream-catalog) |
| `catalog.upstream_minisign_pubkey` | empty | Minisign public key (Ed25519 or SLH-DSA) the upstream bundles must be signed with; only an Admin can change it |
| `catalog.source` | `github` | Where the [game catalog](catalog.md#choose-where-the-catalog-comes-from) comes from: `github` or `gitlab` (the public catalog; each stands in for the other), `custom` or `off`; only an Admin can change it |
| `catalog.auto_add` | `true` | Add every game of the catalog that this server does not have, with each check of the catalog; games somebody removed stay away; only an Admin can change it; see [games are added by themselves](catalog.md#games-are-added-by-themselves) |
| `catalog.details_source` | `steam` | Whose description, developers, publishers and genres win for games that follow a catalog and have a Steam app: `steam` or `catalog`; the other one fills the gaps, and edited texts stay; only an Admin can change it; see [texts from Steam](catalog.md#texts-from-steam) |
| `catalog.custom_url` | empty | Address (https) of a GitHub or GitLab repository, or of a `.tar.gz` archive, for the `custom` source; only an Admin can change it; see [use your own catalog](catalog.md#use-your-own-catalog) |
| `catalog.custom_branch` | `stable` | Branch of the custom repository; only an Admin can change it |
| `catalog.custom_minisign_pubkey` | empty | Minisign public key the custom catalog must be signed with; only an Admin can change it |
| `catalog.custom_unsigned_url` | empty | Repeat the address of the custom source here to use it without a signature; whoever controls it then decides what your hosts run; only an Admin can change it |
| `catalog.overwrite_edited` | `false` | Let the catalog also take over games whose default profile was edited here; the edits move to a shared profile; only an Admin can change it; see [take over edited games](catalog.md#take-over-edited-games) |
| `catalog.max_import_bytes` | `16777216` | Largest catalog import bundle in bytes after decompression, 1 KiB to 256 MiB |
| `ui.allowed_image_hosts` | the Steam CDN hosts | Hosts the server may fetch the game images from that admins link to (`https` only, up to 32 entries); browsers load the server's own copy; see [images](games.md#images) |
| `currency.enabled` | `false` | Charge a cost per game when a server is created on a host the creator does not own; see [currency](currency.md) |
| `currency.name` | `Server Tokens` | What the currency is called, up to 32 characters |
| `currency.starting_balance` | `3` | What a new account starts with, 0 to 1,000,000 |
| `currency.charge_own_hosts` | `false` | Charge creators on hosts they own too |
| `currency.transfer_moves_cost` | `true` | Move the cost of a server to its new owner when ownership is transferred |
| `hosts.default_visibility` | `private` | `public` or `private`: the visibility a newly enrolled host starts with; see [hosts](hosts.md#sharing-and-limits) |
| `ui.banner_top`, `ui.banner_bottom` | off | Banners above and below the page content; only an Admin can change them; see [administer the server](admin.md#banners) |
| `steam.sync_enabled` | `false` | Add the Steam games with a dedicated server that this release knows, once a day; only an Admin can change it; see [Steam sync](games.md#steam-sync) |
| `steam.images_enabled` | `true` | Fetch the default images of games with a Steam app id, and the texts of those that follow a catalog, from Steam and keep a copy on this server; off keeps what is already stored; only an Admin can change it; see [images](games.md#images) |
| `steam.excluded_name_patterns` | empty | Words or phrases; the Steam sync leaves out an entry whose name, game or server contains one; only an Admin can change it |
| `profiles.max_file_bytes` | `10485760` | Largest profile document and raw config file, 1 KiB to 1 GiB; only an Admin can change it |
| `profiles.auto_cleanup` | `true` | Delete shared profiles that allow it once unused for 30 days; see [profiles](profiles.md#automatic-cleanup) |
| `ports.reachability_probe` | `false` | Let a port test probe the host's public addresses from the server; see [ports](game-servers.md#ports-and-firewall) |
| `metrics.server_retention_days` | `14` | Days to keep one-minute game server metric history, 1 to 365; see [metrics](game-servers.md#metrics-and-logs) |
| `auth.stepup.updates`, `auth.stepup.users_roles`, `auth.stepup.tokens`, `auth.stepup.secrets`, `auth.stepup.hosts` | `true` | Ask for a fresh second factor before that kind of operation; only an Admin can change them |
| `security.ip_rules.enabled` | `true` | Apply the IP allow and deny rules; force it off with `GW_SETTING__SECURITY__IP_RULES__ENABLED=false` to recover from a lockout; see [IP rules](security.md#limit-which-addresses-can-reach-gameweaver); changing any `security.*` setting asks for a fresh second factor |
| `security.autoblock.enabled`, `security.autoblock.threshold`, `security.autoblock.window_secs`, `security.autoblock.block_secs`, `security.autoblock.max_block_secs` | on, 20 failures in 600 s, 3600 s doubling to 86400 s | Temporary blocks after repeated failed sign-ins or registrations; see [automatic blocks](security.md#automatic-blocks) |
| `smtp.host`, `smtp.port`, `smtp.tls_mode`, `smtp.username`, `smtp.password`, `smtp.from_address`, `smtp.from_name`, `smtp.timeout_secs`, `smtp.max_per_minute`, `smtp.ca_certificate`, `smtp.trust_all_certificates` | see [email](email.md) | Outbound email; only an Admin can change them, and changing them notifies every Admin |
| `updates.check_enabled` | `true` | Look for new Gameweaver releases every 12 hours; off fetches nothing; see [updates](updates.md#what-the-update-check-contacts) |
| `updates.channel` | `stable` | Release channel; `stable` is the only one |
| `updates.manifest_url` | set at build time, else empty | `https` URL of the signed release manifest; empty turns the check off |
| `updates.auto_install` | `false` | Install a new release without an admin; never a version that failed before |
| `updates.health_timeout_secs` | `120` | Seconds, 30 to 1800, the new version has to report healthy before the helper rolls back |
| `updates.keep_snapshots` | `1` | Pre-update database snapshots kept in the update folder, 1 to 10 |
| `updates.woven_source` | `server` | Where hosts get Woven updates: `server`, the version bundled with this server, or `release`, the latest release from the update manifest; see [Woven updates for hosts](updates.md#woven-updates-for-hosts) |
| `updates.woven_release_fallback` | `false` | When the bundled Woven cannot be used for a host, offer the latest release instead (needs `updates.check_enabled`; can be newer than the server); no effect with source `release` |
| `updates.woven_auto_update` | `false` | After a confirmed server update, push the Woven version bundled with this server to hosts in staged batches (a canary, then 5 at a time, after 30 minutes); only with source `server`; needs `system.update`; see [automatic Woven updates](updates.md#automatic-woven-updates) |

<!-- /sync:settings -->

In a release, `updates.manifest_url` points at `https://github.com/rwobig93/Gameweaver/releases/latest/download/manifest-github.json`, and GitLab is asked when GitHub gives no usable answer. An address you set is the only one asked. See [where updates come from](updates.md#where-updates-come-from).

Some settings need more than `settings.manage`. Every `updates.*` setting also needs the `system.update` permission. The list marks settings you cannot change as read-only. Values of secret settings, such as a mail password, are stored encrypted, shown as `********` and left out of the [audit log](audit.md). Changing an `auth.*`, `net.*` or `smtp.*` setting also sends every Admin a notification.

Changes reach every server process within a few seconds. Settings that are not in this table, for example `updates.pg_bin_dir`, are not runtime settings and cannot be changed through the API.

### Force a setting with the environment

Set `GW_SETTING__<GROUP>__<NAME>` to force a runtime setting, for example in a Docker or GitOps installation. The key `auth.registration_enabled` becomes `GW_SETTING__AUTH__REGISTRATION_ENABLED`: upper case, with two underscores in place of each dot.

```bash
GW_SETTING__AUTH__REGISTRATION_ENABLED=false
GW_SETTING__NET__ALLOWED_PRIVATE_HOSTS=intranet.example,10.0.0.0/8
```

The server container can take its SMTP settings the same way, for example `GW_SETTING__SMTP__HOST` and `GW_SETTING__SMTP__PASSWORD`; see [set up email](email.md#provide-the-settings-with-environment-variables).

A forced value wins over the stored value. The list shows the setting as read-only with the variable that sets it, and a change through the API is refused with `409`. Text, time and enumeration values are taken as written; true or false, numbers and durations in seconds are written as JSON; a list is a JSON array or comma-separated entries. A variable that names no runtime setting or holds an invalid value stops start-up with the variable name in the message. `GW_SETTING__STEAM__WEB_API_KEY` from earlier releases has no effect any more; remove it.

## Environment variables

Set `GW__SECTION__KEY` to override a key. Names are case-insensitive and use two underscores between parts.

```bash
GW__HTTP__BIND=0.0.0.0:7080
```

Lists use TOML syntax:

```bash
GW__HTTP__TRUSTED_PROXIES='["10.0.0.0/8"]'
```

An unknown variable under the `GW__` prefix fails start-up.

## Secrets in files

Keep secrets out of the config file and the environment. `database.url_file` and `security.kek_file` name files holding the value. Set `url` or `url_file`, not both.

On Linux, make secret files readable only by the service user (mode 0600 or 0640). The server logs a warning when a file is readable by all users.

## Database

The server uses a SQLite file, `gameweaver.db` in the data directory, unless `database.url` or `database.url_file` names another database. At every start it connects and applies pending schema migrations. If either step fails, the server stops with a message that never includes the connection URL.

A database last used by a newer Gameweaver version stops start-up with `the database schema is newer than this server`. Upgrade the server, or restore a database backup taken with this version.

### Use PostgreSQL

PostgreSQL 16 to 19 are supported. To change the version of an existing database, see [move to a newer PostgreSQL version](upgrade-postgresql.md).

Put the URL in a file so the password stays out of the config file:

```text
postgres://<user>:<password>@<host>:5432/<database>?sslmode=verify-full
```

Then point `database.url_file` at that file.

TLS is required. The `sslmode` parameter decides how:

| `sslmode` | Result |
| --- | --- |
| not set | same as `require` |
| `require` | TLS required; the certificate is checked only when `sslrootcert` names a CA file |
| `verify-ca` | TLS required, certificate checked against trusted CAs |
| `verify-full` | TLS required, certificate and host name checked |
| `disable` | plain connection; use only on the same host or a trusted private network |
| `prefer`, `allow` | rejected at start-up |

Every Gameweaver table, including the migrations table, lives in a dedicated `gameweaver` schema. The server creates the schema if it does not exist and never touches other schemas, so you can share a database with other applications and back up or restore Gameweaver on its own.

The database role needs the `CREATE` privilege on the database only on the first start, when the server creates the schema. Afterward owning the schema is enough, and you can revoke `CREATE` on the database. The simplest setup is a database owned by the role:

```sql
CREATE DATABASE gameweaver OWNER gameweaver;
```

For an existing database, grant the privilege instead:

```sql
GRANT CREATE ON DATABASE gameweaver TO gameweaver;
```

## Reverse proxies

The server uses the connection's address as the client address. Behind a reverse proxy, list the proxy in `http.trusted_proxies` so the forwarded client address is used. If a peer that is not listed sends forwarding headers, the server ignores them and logs a warning.

The server logs a warning at start-up when it listens on a non-loopback address over plain HTTP.

See [reverse-proxy](reverse-proxy.md) for `public_url`, built-in TLS (an empty `[http.tls]` section generates a self-signed certificate in the data directory) and example proxy configurations.

## Health endpoints

`GET /healthz` reports that the process is running. `GET /readyz` reports that dependencies such as the database are reachable; it returns 503 while the database does not answer. Neither returns version details. `gw-server healthcheck` asks `/healthz` over plain HTTP at the address `http.bind` sets, or at `--url`. The Docker image uses it.

Back to the [user guide](README.md).
