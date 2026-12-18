# Testing

Audience: contributors and maintainers.

CI runs the same scripts as local development, so a green local run predicts a green pipeline.

## Run the checks locally

| Command | Runs |
| --- | --- |
| `just lint` | `scripts/ci/check-rust.sh` (fmt, clippy with `-D warnings`, cargo-deny) and `scripts/ci/check-web.sh` (typecheck, biome, eslint) |
| `just test` | `scripts/ci/test-rust.sh` (nextest `ci` profile, doc tests) and `scripts/ci/test-web.sh` (vitest) |
| `just check-structure` | `scripts/ci/check-structure.sh` (repository layout rules from [conventions](conventions.md)) |
| `just gen` | `scripts/ci/gen.sh`: regenerates the OpenAPI document and web types; CI checks for drift (see [api](api.md)) |
| `just verify` | `just lint` then `just test` |

## nextest profiles

Defined in `.config/nextest.toml`.

| Profile | Use | Behaviour |
| --- | --- | --- |
| `default` | `cargo nextest run` locally | Stops at the first failure |
| `ci` | `scripts/ci/test-rust.sh` and the pipeline | One retry per test, runs every test despite failures, writes JUnit to `target/nextest/ci/junit.xml` |

## PostgreSQL tests

Tests that need PostgreSQL run only when `GW_TEST_PG_URL` is set. CI sets it in `test:rust-postgres` against a throwaway service container on merge requests targeting `develop` and on `develop`. Locally, start any PostgreSQL and export the URL:

```sh
export GW_TEST_PG_URL=postgres://gw_test@localhost:5432/gw_test
```

The example URL assumes a container started with `POSTGRES_HOST_AUTH_METHOD=trust`, which accepts connections without a password.

The gw-server integration tests reuse the gw-db harness (`#[path = "../../gw-db/tests/harness.rs"]`) and honour `GW_TEST_PG_URL` too.

## Authorization tests

Every route needs allow, deny and not-found rows. `crates/gw-server/tests/support/authz.rs` seeds a `World` and runs rows with `authz_cases`:

- Accounts: Admin, Operator, the owner of the `own` host, server and profile, one account per level on the `own` server and profile, an unrelated account, a disabled account, a service account and a Woven host; `World::add_user` adds a named account with roles and global verbs
- Entities: an `own` and an `other` host, server and profile, registered as entity lookups

Include the helper, then list rows. Each row is a route template, a principal (`Who`), the relation of the placeholders to the caller (`Relation::Own`, `Other` or `Unknown`) and the expected status:

```rust
#[path = "support/auth.rs"]
mod auth_support;
#[path = "support/authz.rs"]
mod authz;
#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use authz::{Relation::*, Who::*, World, authz_cases, case};

const START: &str = "/api/v1/servers/{server}/start";

#[tokio::test(flavor = "multi_thread")]
async fn start_allow_deny_and_hide() {
    harness::with_each_backend(|db, _| async move {
        let world = World::new(db).await;
        authz_cases(&world, &[
            case(Method::POST, START, Granted(Level::Start), Own, StatusCode::NO_CONTENT),
            case(Method::POST, START, Granted(Level::View), Own, StatusCode::FORBIDDEN),
            case(Method::POST, START, Unrelated, Own, StatusCode::NOT_FOUND),
            case(Method::POST, START, Owner, Other, StatusCode::NOT_FOUND),
            case(Method::POST, START, Anonymous, Own, StatusCode::UNAUTHORIZED),
        ])
        .await;
    })
    .await;
}
```

- Placeholders `{user}`, `{role}`, `{grant}`, `{server}`, `{host}` and `{profile}` resolve per row; the table on `authz::Ctx` lists the values for each relation
- Add `.with_body(fn(&Ctx) -> Value)` for routes that take a JSON body
- The runner reports every failing row at once
- Rows use a fresh session per row and distinct client addresses, so sign-in throttling and session revocation in one row do not affect the next
- `tests/authz_routes.rs` fails when a route has no policy or a public route is added without updating its list; update `PUBLIC` there only for routes that must work without signing in

## Pipeline jobs

| Job | Runs | Report |
| --- | --- | --- |
| `lint:rust`, `lint:web`, `lint:structure` | Merge requests, `main` and `develop` | none |
| `test:rust`, `test:web` | Merge requests, `main` and `develop` | JUnit in the merge request test widget |
| `test:rust-postgres` | Merge requests targeting `develop`, `develop` | JUnit |
| `test:rust-coverage` | `develop` only | Cobertura coverage in the merge request diff |

Reports expire after one week. Tests must not need network access or secrets.
