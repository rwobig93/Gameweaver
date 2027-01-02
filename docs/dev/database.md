# Database layer

Audience: developers and coding agents working on `crates/gw-db` or on code that uses it.

`gw-db` provides the connection pools, migrations, error mapping and transactions for the two supported backends: SQLite (default) and PostgreSQL. Services depend on repository traits only; each trait has an implementation per backend.

## Connect

`Db::connect(&DbConfig)` selects the backend from the URL scheme (`sqlite://<path>` or `postgres://...`). `Db::migrate()` applies the embedded migrations. The server runs both at startup and exits with a readable error if either fails.

| Backend | Behavior |
| --- | --- |
| SQLite | WAL, `busy_timeout` 5 seconds, `foreign_keys` on, one writer connection plus a query-only read pool, database file created with mode 0600 on Unix (WAL files inherit it) |
| PostgreSQL | TLS required unless the URL says `sslmode=disable`; `prefer` and `allow` are rejected; all objects live in the `gameweaver` schema |

Connection URLs can carry passwords. `DbConfig` redacts the URL in `Debug` output and errors never echo it. Supply passwords through `database.url_file` or the environment, never the committed config.

## PostgreSQL schema

Every object, including the `_sqlx_migrations` table, lives in one schema (`gameweaver` by default, `DbConfig::pg_schema`). The schema is created before the first migration and `search_path` is set to it on every connection, so restores drop and recreate that schema without touching other schemas in the database. The migrator looks the schema up in `pg_namespace` and only runs `CREATE SCHEMA` when it is missing, so `CREATE` on the database is needed only on the first start; afterward owning the schema is enough. The schema name is validated as `[a-z_][a-z0-9_]{0,62}` because it is interpolated into DDL.

## Dialect rules

Both dialects run the same schema design, so shared code paths stay portable.

- No JSON or array columns in core tables.
- UUIDs are `TEXT` (`gw_db::new_id()` returns a UUIDv7).
- Timestamps are UTC; store `TEXT` in SQLite and `TIMESTAMPTZ` in PostgreSQL, or RFC 3339 `TEXT` in both when the code path is shared.
- Do not rely on `RETURNING` in shared code paths.
- Tenancy is flat: no organization or team keys on core tables.
- Foreign keys always state `ON DELETE`. Use soft delete only where the feature needs it.

## Queries

Queries use runtime-checked `sqlx::query` and `query_as` with bound parameters; the compile-time `query!` macros are not used because they need a live database per dialect at build time. sqlx 0.9 accepts only `&'static str` SQL, so string-built SQL fails to compile unless wrapped in `AssertSqlSafe`, which needs an audit comment. Use `?` placeholders on SQLite and `$1` on PostgreSQL; keep per-dialect SQL side by side in the repository module and share it where both dialects accept it.

## Invariants and errors

Enforce invariants with constraints first (unique, partial unique, check, foreign keys). Use a row lock (`SELECT ... FOR UPDATE` on PostgreSQL, the single writer on SQLite) only when a constraint cannot express the rule.

| Condition | `DbError` | API status |
| --- | --- | --- |
| Unique, check or foreign key violation | `Conflict` | 409 |
| Versioned update matched no row | `VersionConflict` | 412 |
| `RowNotFound` | `NotFound` | 404 |
| Database holds a migration the binary lacks | `SchemaNewer` | startup failure |
| A recorded migration differs from the embedded one | `SchemaReplaced` | startup failure |

Contended rows that users edit carry `version INTEGER`. Update with `WHERE id = ? AND version = ?`, set `version = version + 1`, and pass `rows_affected` to `DbError::expect_version_match`. The client supplies the expected version through `If-Match` or `expected_version`.

## Transactions

`Db::tx` runs a closure in one transaction across several repositories:

```rust
let (users, grants) = (users.clone(), grants.clone());
let (user, grant) = (user.clone(), grant.clone());
db.tx(move |tx| {
    Box::pin(async move {
        users.create_in(tx, &user).await?;
        grants.create_in(tx, &grant).await
    })
})
.await?;
```

The closure bound is `for<'t> FnOnce(&'t mut Tx) -> TxFuture<'t, T>`, so the future may borrow only the `Tx`; anything else it uses must be owned, so move cheap clones (`Arc` handles, cloned values) into the closure instead of borrowing locals.

- Repositories expose `*_in(&mut Tx, ...)` variants next to their pool-based methods. `Tx::conn()` yields the backend connection for the SQL.
- Commit happens once when the closure returns `Ok`; any error rolls back every write.
- Nested calls pass the same `Tx` along. There are no savepoints.
- SQLite transactions begin with `BEGIN IMMEDIATE` on the writer connection, so a read-then-write transaction never fails on lock upgrade.

## Repository traits and RepoSuite

One trait per aggregate in `crates/gw-db/src/repo/<entity>.rs`, implemented for both backends. Add one `pub mod` line per entity to `repo/mod.rs` and leave neighboring lines alone. Every trait ships a `RepoSuite` conformance test built with the harness in `crates/gw-db/tests/support/harness.rs`:

```rust
#[path = "harness.rs"]
mod harness;

repo_suite!(user_repo_suite, |db: gw_db::Db| async move {
    // exercise the repository on `db`
});
```

`with_each_backend` runs a body on a migrated SQLite temporary file and, when `GW_TEST_PG_URL` is set, on PostgreSQL in a throwaway database copied from a migrated template and dropped afterward; `with_each_backend_from_empty` migrates an empty schema instead, for tests of the migrations themselves. The harness adds `sslmode=disable` when the URL has no `sslmode`. Setup details are in [testing.md](testing.md#postgresql-tests).

## Add a migration

1. Create `crates/gw-db/migrations/sqlite/<YYYYMMDDHHMMSS>_<name>.sql` and the same file name under `migrations/postgres/`. Timestamp prefixes keep parallel branches from colliding.
2. Never edit a migration that shipped; add a new one. A changed checksum stops startup. Before 1.0.0 a release may replace migrations, only when its release notes ask for a fresh installation.
3. Run `cargo test -p gw-db` on SQLite, and on PostgreSQL with `GW_TEST_PG_URL` set.

A database that records a migration the binary does not embed fails startup with `SchemaNewer`, so an older server never runs against a newer schema. A database whose recorded migrations differ from the embedded ones fails with `SchemaReplaced`, which says that a fresh installation is needed. Both are found before a pending migration runs, so the database stays as it was. A database of 0.1.0 is refused this way.

## Tables

Each migration file adds the tables of one feature; `crates/gw-db/migrations/sqlite/` is the list. By area:

<!-- sync:tables -->

| Area | Tables |
| --- | --- |
| Schema and secrets | `schema_meta`, `secrets`, `secret_kek` |
| Accounts and sessions | `users`, `sessions`, `password_reset_tokens`, `setup_claim`, `user_mfa`, `recovery_codes`, `email_tokens`, `invitations`, `invitation_roles`, `pending_registrations`, `api_tokens`, `api_token_scopes`, `identity_providers`, `identity_provider_roles`, `identity_links`, `oidc_preauth`, `user_preferences`, `user_avatars` |
| Authorization | `roles`, `role_permissions`, `user_roles`, `grants` |
| Platform | `audit_events`, `job_runs`, `job_run_log`, `job_settings`, `job_locks`, `notifications`, `notification_channels`, `notification_deliveries`, `notification_subscriptions`, `server_watches`, `host_watches`, `settings`, `email_outbox`, `email_status`, `ip_rules` |
| Self-update | `update_db_restores`, `update_carried_audit`, `woven_restore_notices`, `woven_auto_rollouts`, `woven_auto_rollout_hosts` |
| Hosts and Woven | `hosts`, `enroll_tokens`, `enroll_token_downloads`, `woven_ca`, `woven_certs`, `commands`, `command_secrets`, `install_waits`, `host_metrics_1m` |
| Catalog | `games`, `game_metadata`, `game_versions`, `game_images`, `game_image_uploads`, `game_files`, `game_version_checks`, `game_steam_branches`, `game_licenses`, `profiles`, `steam_import_failures`, `discovery_reports`, `catalog_trust`, `catalog_sync`, `game_catalog`, `game_steam_details`, `catalog_dismissed` |
| Currency | `currency_balances`, `currency_transactions`; the column `games.currency_cost` |
| Servers | `game_servers`, `favorites`, `port_allocations`, `steam_accounts`, `server_steam_accounts`, `backups`, `backup_schedules`, `server_metrics_1m`, `mods`, `server_mods`, `server_schedules`, `server_schedule_runs`, `idempotency_keys` |

<!-- /sync:tables -->

Background jobs: a row of `job_runs` says when a run started, how it ended, who started it (`started_by`, for a manual run) and how far it is: `stage`, `done` of `total`, `message`, `counters` (a JSON object of numbers). `job_run_log` holds its log, at most 1,000 lines: the first 100 and the last 900, so `log_lines` is the number of the last line and `log_dropped` how many are missing in between. A log goes with its run after 30 days. `job_locks` names the run that has a job to itself. `beat` rises with every renewal and the row holds no time: another process removes it after the counter stood still for a minute, and a run that is `running` without a row is marked `interrupted` (`repo/job_runs.rs`, `repo/job_run_log.rs`, `gw-server/src/jobs/lease.rs`).

Activities of removed servers: `commands.server_id` is no foreign key, so a command outlives its server. `commands.server_private` keeps whether the server was private; the delete of the server writes it in its transaction (`GameServerRepo::delete_in`). While the server exists its own `is_private` counts and the column is null. Null without a server means unknown and counts as private (`repo/commands.rs`).

Owners: the owner grant in `grants` decides who owns a server or a host. `owner_id` of `game_servers` and `hosts` follows it in the same transaction and serves lists, filters, notifications and the check that an assigned Steam account belongs to the owner, never access to the server or host.

Waiting installs: a row of `install_waits` holds back the queued `server_install` it names (`command_id`, deleted with the command), until `wait_until`. `has_file` says that an older file can be used instead, and `outcome` (`done` or `failed`) how the check of `game_id` ended for the host system `os`. `server_id` is unique, so a server waits once. `server_id` and `game_id` are no foreign keys on purpose: a cascade would release a command that has no plan yet. Only going on, or the end of the command, removes the row (`repo/install_waits.rs`, `gw-server/src/servers/install_wait.rs`).

Game images: `game_images` has one row per game, `kind` (`cover` or `header`) and `source` (`steam` or `custom`). `origin` says what the copy was made for (`app:<id>`, `server:<id>` or the admin's link); a row that no longer matches its game is ignored and removed by the next run. `sha256` names the file `game-images/<sha256>.jpg` in the data directory and is empty while there is no copy; `failures` and `next_attempt_at` control the next attempt. `games.cover_image_url` and `header_image_url` hold links set by an admin only. `gw-server backup` holds the rows but not the files: the `games.images` job, which also runs at server start, fetches missing files again (`repo/game_images.rs`, `catalog/images/`).

Uploaded game images: `game_image_uploads` holds the re-encoded JPEG itself (`bytes`, 1 byte to 4 MiB by check constraint) with its `sha256`, one row per game and `kind`, deleted with the game. An upload cannot be fetched again, so like `user_avatars` it lives in the database, and `gw-server backup` and the snapshots before an update include it. It never counts against the 512 MiB limit of the copies and no job changes it. A game has an upload or a link for a kind, never both: `put_upload_in` and `clear_custom_in` lock the game row and change both sides in one transaction, setting a link deletes the upload in the transaction that updates the game, and `GameRepo::update_in` drops a link that meets an upload, so a game row read before the upload cannot bring its link back.

Game catalog: `catalog_trust` keeps the highest accepted publish per source and signing key, and its digest. `catalog_sync` is one row with the state of the job as JSON. `game_catalog` has one row per game that got an entry: what was applied, and the update that waits with its reason (`held_*`). The files of the copy in use are in `catalog/` of the data directory, not in the database: `gw-server backup` leaves them out, and the next run fetches them again (`repo/catalog.rs`, `catalog/repo_sync/store.rs`).

Texts of games: `game_steam_details` has one row per game with what Steam last said (description, developers, publishers, genres) about `steam_app_id`. The texts of the entry are in `game_catalog.applied_info`; a game of an upstream has a row there for them only. What a game shows is in `games` and `game_metadata`, and a text that is in neither source was written here. `failures` and `next_attempt_at` control the next question. `fetched_at` is null until Steam answered: the migration fills rows from the texts of games of an earlier release when the audit trail shows that nobody can have written them (`repo/game_steam_details.rs`, `catalog/details.rs`).

Removed games: `catalog_dismissed` has one row per game that somebody deleted, written in the transaction of the delete: the entry it followed, its Steam server app, slug and name, when and by whom. An entry counts as removed when any of the three keys of a row is the same. For a game that somebody unlinked, the entry is the one it followed last (`games.former_managed_by` and `former_entry_id`, both set or both null). The migration fills those with the slug for games unlinked before the columns existed. The rows go in the transaction that adds such a game by hand. `DismissedRepo::lock_in` comes first in every transaction that deletes a game or adds one: PostgreSQL then runs them one after the other, and SQLite has one writer anyway. Nothing is known about games deleted before the table existed.

Discovery: `discovery_reports` holds one scan of a server directory (`files_json` as the host reported it, at most 1 MiB), the OS it ran on and its state (`pending`, `accepted`, `dismissed`); suggestions are computed from `files_json` on read. Storing a report replaces the pending one of the same server and keeps the latest 10 decided reports per game (`repo/discovery_reports.rs`).

Currency: `currency_transactions` is the ledger (`kind`, signed `amount` between -1,000,000 and 1,000,000 and never 0, `refund_of`, `actor_id`, `note`) and `currency_balances.balance` its materialized sum, never negative; both change in one transaction (`repo/currency.rs`, `currency/ledger.rs`). A unique partial index on `refund_of` (`WHERE refund_of IS NOT NULL`) lets a charge be refunded or moved once, and the inserts use `ON CONFLICT DO NOTHING` so the loser of a race reports nothing instead of aborting. `games.currency_cost` is 0 to 1,000,000 by check constraint.

Notification channels: `notification_channels` keeps `kind` (`webhook` or `discord`), a `name` (unique per owner through the index on `COALESCE(owner_id, '')` and `name`, so two accounts may use the same name and instance-wide channels share one namespace), the display `host`, the JSON `events` list, `enabled`, the nullable `owner_id` (null for an instance-wide channel, an account id for a personal one; no foreign key, indexed) and the latest attempt (`last_status`, `last_error`, `last_attempt_at`, `last_success_at`); the destination URL and signing secret are one sealed JSON secret referenced by `secret_id` (`ON DELETE RESTRICT`, deleted with the channel). `notification_deliveries` is the bounded queue (`queued`, `sent`, `failed`, `attempts`, `next_attempt_at` doubling as the lease) with `ON DELETE CASCADE` from the channel; `notification_subscriptions` holds the per-user email opt-ins (`channel` is `email` only; in-app needs no row). The repository is `repo/notification_channels.rs`.

IP rules: `ip_rules` holds one row per `(cidr, action)` (unique index) with `action` `allow` or `deny`, `source` `manual` or `auto`, `reason` (at most 256 characters), an optional `expires_at`, `created_by` (`ON DELETE SET NULL`) and `hits`. A check constraint keeps automatic rows temporary denies. `upsert_auto` restarts the block of an automatic row in place and never overwrites a manual one (`ON CONFLICT ... DO UPDATE ... WHERE source = 'auto'`); `purge_expired` drops expired manual rows and automatic rows past the repeat window (`repo/ip_rules.rs`).

Host allotment: `hosts` carries `visibility` (`private` default or `public`), `max_servers` and `max_servers_per_user` (null or 1 to 100,000), and the reserves `reserve_cpu_pct` (0 to 100), `reserve_ram_mb` and `reserve_disk_gb`, all check constrained (`repo/host_allotment.rs`). `lock_in` serializes creates on a host: `SELECT ... FOR UPDATE` on PostgreSQL, the single writer on SQLite.

Self-update: `update_db_restores` records each restored snapshot by its SHA-256 (unique, so a snapshot is never restored twice), with the source (`rollback` or `cli`), the versions, the counts of carried-over audit rows, deleted sessions and revoked tokens, the JSON list of undone auth changes and `dismissed_at`. `update_carried_audit` marks the audit rows re-appended by a restore without touching the append-only `audit_events` (`ON DELETE CASCADE` from the restore). `woven_restore_notices` remembers per host which restore its last session was told about, so `db_restored_since_last_session` is sent once (`repo/updates.rs`). The applied migration level for the rollback rule is read from `_sqlx_migrations`.

Woven keeps its own SQLite files (`woven.db` and `runtime.db`, embedded from `crates/gw-woven/migrations/`); they do not use `gw-db`. See [woven.md](woven.md#local-state).
