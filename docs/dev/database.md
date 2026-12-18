# Database layer

Audience: developers and coding agents working on `crates/gw-db` or on code that uses it.

`gw-db` provides the connection pools, migrations, error mapping and transactions for the two supported backends: SQLite (default) and PostgreSQL. Services depend on repository traits only; each trait has an implementation per backend.

## Connect

`Db::connect(&DbConfig)` selects the backend from the URL scheme (`sqlite://<path>` or `postgres://...`). `Db::migrate()` applies the embedded migrations. The server runs both at startup and exits with a readable error if either fails.

| Backend | Behaviour |
| --- | --- |
| SQLite | WAL, `busy_timeout` 5 seconds, `foreign_keys` on, one writer connection plus a query-only read pool, database file created with mode 0600 on Unix (WAL files inherit it) |
| PostgreSQL | TLS required unless the URL says `sslmode=disable`; `prefer` and `allow` are rejected; all objects live in the `gameweaver` schema |

Connection URLs can carry passwords. `DbConfig` redacts the URL in `Debug` output and errors never echo it. Supply passwords through `database.url_file` or the environment, never the committed config.

## PostgreSQL schema

Every object, including the `_sqlx_migrations` table, lives in one schema (`gameweaver` by default, `DbConfig::pg_schema`). The schema is created before the first migration and `search_path` is set to it on every connection, so restores drop and recreate that schema without touching other schemas in the database. The migrator looks the schema up in `pg_namespace` and only runs `CREATE SCHEMA` when it is missing, so `CREATE` on the database is needed only on the first start; afterwards owning the schema is enough. The schema name is validated as `[a-z_][a-z0-9_]{0,62}` because it is interpolated into DDL.

## Dialect rules

Both dialects run the same schema design, so shared code paths stay portable.

- No JSON or array columns in core tables.
- UUIDs are `TEXT` (`gw_db::new_id()` returns a UUIDv7).
- Timestamps are UTC; store `TEXT` in SQLite and `TIMESTAMPTZ` in PostgreSQL, or RFC 3339 `TEXT` in both when the code path is shared.
- Do not rely on `RETURNING` in shared code paths.
- Tenancy is flat: no organisation or team keys on core tables.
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

One trait per aggregate in `crates/gw-db/src/repo/<entity>.rs`, implemented for both backends. Add one `pub mod` line per entity to `repo/mod.rs` and leave neighbouring lines alone. Every trait ships a `RepoSuite` conformance test built with the harness in `crates/gw-db/tests/harness.rs`:

```rust
#[path = "harness.rs"]
mod harness;

repo_suite!(user_repo_suite, |db: gw_db::Db| async move {
    // exercise the repository on `db`
});
```

`with_each_backend` runs a body on a migrated SQLite temporary file and, when `GW_TEST_PG_URL` is set, on PostgreSQL in a throwaway schema that is dropped afterwards. The harness adds `sslmode=disable` when the URL has no `sslmode`. Setup details are in [testing.md](testing.md).

## Add a migration

1. Create `crates/gw-db/migrations/sqlite/<YYYYMMDDHHMMSS>_<name>.sql` and the same file name under `migrations/postgres/`. Timestamp prefixes keep parallel branches from colliding.
2. Never edit a migration that shipped; add a new one. A changed checksum stops startup.
3. Run `cargo test -p gw-db` on SQLite, and on PostgreSQL with `GW_TEST_PG_URL` set.

A database that records a migration the binary does not embed fails startup with `SchemaNewer`, so an older server never runs against a newer schema.
