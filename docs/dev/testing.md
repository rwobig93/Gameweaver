# Testing

Audience: contributors and maintainers.

CI runs the same scripts as local development, so a green local run predicts a green pipeline.

## Run the checks locally

| Command | Runs |
| --- | --- |
| `just lint` | `scripts/ci/check-rust.sh` (fmt, clippy with `-D warnings`, cargo-deny) and `scripts/ci/check-web.sh` (typecheck, biome, eslint) |
| `just test` | `scripts/ci/test-rust.sh` (nextest `ci` profile, doc tests) and `scripts/ci/test-web.sh` (vitest) |
| `just check-structure` | `scripts/ci/check-structure.sh` (repository layout rules from [conventions](conventions.md)) |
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

## Pipeline jobs

| Job | Runs | Report |
| --- | --- | --- |
| `lint:rust`, `lint:web`, `lint:structure` | Merge requests, `main` and `develop` | none |
| `test:rust`, `test:web` | Merge requests, `main` and `develop` | JUnit in the merge request test widget |
| `test:rust-postgres` | Merge requests targeting `develop`, `develop` | JUnit |
| `test:rust-coverage` | `develop` only | Cobertura coverage in the merge request diff |

Reports expire after one week. Tests must not need network access or secrets.
