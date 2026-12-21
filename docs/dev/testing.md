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
| `just ci-ready` | `scripts/ci/ci-ready.sh`: the pre-push readiness check (see below) |
| `just e2e-smoke` | `scripts/e2e-smoke.sh`: builds `web/dist` and a debug `gw-server`, starts it on a throwaway data directory and runs the Playwright smoke specs (see [web.md](web.md#sign-in-and-setup-pages)) |

## Integration test layout

Each crate builds one integration test binary, so the crate and its dependencies link once instead of once per test file:

```text
crates/<crate>/tests/
  it/main.rs        crate root: declares the shared helpers once, then one module per test file
  it/<module>.rs    the tests, e.g. tests/it/servers_api.rs is the servers_api module
  support/          shared helpers (gw-db: harness.rs; gw-server: auth.rs, authz.rs, ws.rs, ...)
  fixtures/         files the tests read
```

- Add a test file as `tests/it/<module>.rs` and a `mod <module>;` line in `tests/it/main.rs`. A file directly under `tests/` would build a binary of its own, so `just check-structure` refuses it.
- Shared helpers are declared in `main.rs` and imported with `use crate::...`, for example `use crate::authz::{World, case};` or `use crate::harness::with_each_backend;`. gw-woven declares the gw-server helpers and the gw-db harness by path in its own `main.rs`.
- The nextest binary id is `<crate>::it` and test names are module paths, so filter by module: `cargo nextest run -p gw-server ws_browser::` runs one former test file, `cargo nextest run -p gw-server ws_browser::idle_connections_are_closed_and_pings_keep_them_open` runs one test.
- Run integration tests with nextest, which gives every test its own process. `cargo test` runs a whole binary in one process, and the tests that capture the process-wide log (the `*_logs`, `log_redaction`, `secrets_logging`, `ip_rules_local_proxy`, `servers_config` and `servers_launch_values_capture` modules of gw-server) refuse to run there: they call `process::require_own_process()` (`tests/support/process.rs`), which fails unless nextest runs the test

## nextest profiles

Defined in `.config/nextest.toml`.

| Profile | Use | Behaviour |
| --- | --- | --- |
| `default` | `cargo nextest run` locally | Stops at the first failure |
| `ci` | `scripts/ci/test-rust.sh` and the pipeline | One retry per test (`test-rust.sh` prints a warning listing every test that passed only on a retry, and the JUnit report marks it flaky), runs every test despite failures, writes JUnit to `target/nextest/ci/junit.xml` |
| `ready` | `scripts/ci/ci-ready.sh` | No retries, runs every test despite failures; no JUnit |

## Check readiness before pushing

Merge request pipelines can pass while the `develop` pipeline fails on timing-sensitive tests: the linux runner is a shared 16 CPU host running several cargo jobs at once, and the `ci` profile retries a failing test once. `just ci-ready` reproduces that locally:

```sh
just ci-ready [--runs N] [--cpus N] [--memory SIZE] [--filter EXPR] [--skip-lint] [--skip-web] [--codegen] [--windows] [--postgres] [--pull]
```

It runs `scripts/ci/ci-ready.sh`, which starts the pipeline image (`PIPELINE_IMAGE` in `.gitlab-ci.yml`, pulled when missing) with `--cpus 4 --memory 8g` and the `.rust-test-memory` variables, and runs the existing CI scripts inside it:

1. Rust lint: `check-rust.sh` (fmt, clippy `-D warnings`, cargo-deny) and `check-structure.sh`; `--codegen` adds `check-codegen.sh`
2. Rust tests: `test-rust.sh pipeline`, like the pipeline's `test:rust` job (one build, the doc tests, then the SQLite run), with the `ready` profile (no retries) and nextest `--stress-count N` (default 3), so the whole suite runs N times per backend; doc tests run once when no `--filter` is given
3. Web tests: `test-web.sh`, once

Every stage prints its duration. Any failing stage or test run fails the check; it lists the failing tests with their run numbers and ends with `ci-ready PASS` or `ci-ready FAIL` (exit code 0 or 1). `--windows` also runs the Rust tests natively on a Windows host with the same profile and repetition.

`--postgres` adds the PostgreSQL run after the SQLite run, as `test:rust` does on merge requests targeting `develop`: it starts a throwaway PostgreSQL container with the CI service's image digest and flags and trust auth, on a private docker network shared only with the test container (no published port), and removes the container, its data volume and the network on exit, including on an interrupt. The failing-test list names the backend of each failure.

The repository is mounted into the container, while the cargo target, cargo registry and `web/node_modules` live in docker volumes named `gw-ci-ready-*`, so the host `target/` is untouched and reruns are warm. The first run builds everything from scratch. Remove the cache with `docker volume rm $(docker volume ls -q -f name=gw-ci-ready)`.

Quote a filter that contains parentheses so PowerShell passes it on: `just ci-ready --filter "'package(gw-protocol)'"`. A single failure in any repetition is a real flake to fix, not to retry.

## PostgreSQL tests

Tests that need PostgreSQL run only when `GW_TEST_PG_URL` is set. CI sets it in `test:rust` against a throwaway service container and runs the PostgreSQL run on merge requests targeting `develop` and on `develop`. Locally, start any PostgreSQL and export the URL:

```sh
export GW_TEST_PG_URL=postgres://gw_test@localhost:5432/gw_test
```

The example URL assumes a container started with `POSTGRES_HOST_AUTH_METHOD=trust`, which accepts connections without a password.

For a throwaway database, durability can be turned off to speed the tests up; the PostgreSQL service of CI's `test:rust` runs the same flags. The connection limit must exceed test threads times the pool size (16 x 10 in CI):

```sh
docker run --rm -d -p 127.0.0.1:5432:5432 -e POSTGRES_USER=gw_test -e POSTGRES_DB=gw_test \
  -e POSTGRES_HOST_AUTH_METHOD=trust postgres:17-alpine \
  postgres -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=300
```

`with_each_backend` runs every body on SQLite and then on PostgreSQL. `GW_TEST_SKIP_SQLITE=1` skips the SQLite run when `GW_TEST_PG_URL` is set; without a PostgreSQL URL it is ignored, so a body always runs on at least one backend. The PostgreSQL run of `test:rust` (`test-rust.sh pipeline`) sets it because the SQLite run before it, which unsets `GW_TEST_PG_URL`, already covers SQLite; the doc tests run once, before both. Tests that do not use `with_each_backend` run unchanged.

The gw-server and gw-woven integration tests reuse the gw-db harness (`crates/gw-db/tests/support/harness.rs`, declared by path in their `tests/it/main.rs`) and honour `GW_TEST_PG_URL` too.

### PostgreSQL test databases

Every PostgreSQL body of `with_each_backend` gets its own database, copied from a template that holds every migration:

1. The first test of a run creates the template `gw_tpl_<hash>` in the `GW_TEST_PG_URL` server, under a session advisory lock so concurrent test processes wait for one build. The hash covers the version and checksum of every PostgreSQL migration, so an added or edited migration gets a new template and a stale one is never reused
2. The template is migrated into the `gw_test` schema (not `gameweaver`, so hard-coded schema names still fail), closed to connections and only then renamed to its final name; a build interrupted by a crash leaves a `gw_tpl_<hash>_build` database that the next build drops
3. Each body runs on `CREATE DATABASE gw_test_<unix time>_<uuid> TEMPLATE gw_tpl_<hash> STRATEGY FILE_COPY` (FILE_COPY from PostgreSQL 15; about 2.5 times faster than the default WAL_LOG with durability off, measured with 16 concurrent copies) and the database is dropped with `WITH (FORCE)` afterwards, also when the body panics

A copy takes tens of milliseconds, while migrating a schema takes seconds and serialises across tests, because sqlx holds a per-database advisory lock while it migrates.

The role in `GW_TEST_PG_URL` needs `CREATEDB` (the `POSTGRES_USER` of the official image, used by CI and the commands above, is a superuser). Without it, the harness falls back to migrating a `gw_test_<unix time>_<uuid>` schema in the `GW_TEST_PG_URL` database for every body, which is correct but slow.

Tests of the migrations themselves keep migrating from empty: `with_each_backend_from_empty` and `TestDb::postgres_unmigrated` use a fresh `gw_test_<unix time>_<uuid>` schema in the `GW_TEST_PG_URL` database. Use them for tests that check how migrations run or upgrade data, or that need specific privileges.

A long-lived local PostgreSQL does not fill up with test databases:

- Building a template first drops every other `gw_tpl_*` database that no session uses: templates of earlier migration sets and staging databases of interrupted builds. A run of another migration set against the same server (another checkout) that loses its template rebuilds it, so the runs stay correct but rebuild templates while both run
- The first PostgreSQL body of each test process drops `gw_test_<unix time>_<uuid>` databases and schemas older than six hours (`STALE_AFTER`), which a test process killed mid-run (for example by a timeout) leaves behind. One process sweeps at a time and the others skip; a database is dropped without `FORCE`, so PostgreSQL refuses one that has a session
- Databases named before the creation time was part of the name (`gw_test_<uuid>`) are never swept. List them with `SELECT datname FROM pg_database WHERE datname ~ '^gw_test_[0-9a-f]{32}$'` and drop them with `DROP DATABASE <name>`, or recreate the container


## Authorization tests

Every route needs allow, deny and not-found rows. `crates/gw-server/tests/support/authz.rs` seeds a `World` and runs rows with `authz_cases`:

- Accounts: Admin, Operator, the owner of the `own` host, server and profile, one account per level on the `own` server and profile, an unrelated account, a disabled account, a service account and a Woven host; `World::add_user` adds a named account with roles and global verbs
- Entities: an `own` and an `other` host, server and profile, registered as entity lookups

In a module of `tests/it/`, import the helper, then list rows. Each row is a route template, a principal (`Who`), the relation of the placeholders to the caller (`Relation::Own`, `Other` or `Unknown`) and the expected status:

```rust
use crate::authz::{Relation::*, Who::*, World, authz_cases, case};
use crate::harness;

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
- `tests/it/authz_routes.rs` fails when a route has no policy or a public route is added without updating its list; update `PUBLIC` there only for routes that must work without signing in

## Woven and shim tests

- `gw-testkit` holds the configurable fake Woven (`fake_woven.rs`: any certificate, raw frames, spoofed `hello`) and throwaway CAs and forged certificates (`pki.rs`). Server tests drive it through `crates/gw-server/tests/support/woven_session.rs`; `gw-woven` tests (`tests/it/conn.rs`, `tests/it/exec.rs`) run Woven against the real server listener.
- Channel abuse and trust tests are indexed in [security.md](security.md#woven-channel-tests); the lifecycle security tests and source-scan guards are in [security.md](security.md#lifecycle-security-tests).
- `crates/gw-shim/tests/it/systemd.rs` needs root and systemd, so its tests are `#[ignore]`d. Run the gw-shim test binary as root with `GW_SHIM_SYSTEMD_TEST=1`, `--ignored`, `--test-threads=1` and the filter `systemd::`; the setup is in [woven.md](woven.md#shim-tests).
- Tests that need the Windows APIs run in `test:rust-windows`.
- `gw-server` tests enable its `test-support` feature through a dev-dependency on itself. It exposes `BundledWoven::load_unsigned_for_tests`, which indexes a Woven bundle without a signature, because the signed fixtures under `crates/gw-update/tests/fixtures/` list files that cannot be reproduced and new fixtures are not signed. Signature, scope and version checks use those fixtures; `woven_bundle.rs` and `woven_install.rs` cover the rest. Release builds never enable the feature

## Windows packaging tests

`just test-windows-packaging` runs `scripts/ci/test-windows-packaging.ps1` on Windows without elevation: the install script helpers, the zip packaging against a fake release and, when `openssl` is available, the pinned HTTPS client against a local TLS 1.3 server. See [windows-packaging.md](windows-packaging.md). Service registration, ACLs and real installs are owner checks because they need an elevated session.

## Linux packaging tests

`scripts/ci/test-install-scripts.sh` tests `install.sh`, `uninstall.sh` and `package-tarball.sh` without root, systemd or a network (installs go under a prefix, the registry download is stubbed and server mode runs against a local `openssl s_server`). Run it on Ubuntu 24.04 (dash, mawk) as shown in [linux-packaging.md](linux-packaging.md#tests). Real installs, updates and rollbacks are owner checks because they need root and systemd.

## Web tests

`just test` runs Vitest (jsdom, Testing Library, msw) through `scripts/ci/test-web.sh`; helpers are in `web/src/test/` (`renderApp.tsx`, `session.ts`, `axe.ts` for accessibility checks). `pnpm test:e2e` runs the Playwright specs in `web/e2e/` against the Vite dev server with mocked API answers; `just e2e-smoke` runs the `smoke-*.spec.ts` specs against a real server. The accessibility specs run against the same kind of server, see [accessibility.md](accessibility.md).

### End-to-end specs

Two kinds of Playwright spec live in `web/e2e/`:

- Mocked specs (default project, Vite dev server): `fixtures/session.ts` answers the session and `fixtures/world.ts` (`World`) is an in-memory Gameweaver that serves the REST routes and the `/api/ws` socket the S5 pages use (dashboard, servers, console, hosts, games, profiles). No Woven can enroll against the smoke server, so host-backed flows (a crash, a start, console lines, a host arriving) are driven by the test: change the world, then `world.emit(topic, payload)`. Override or add a route with `world.route(method, pattern, handler)`; `world.unhandled` lists requests no route answered. These specs check the browser side only, the server side of the same flows is covered by the Rust tests.
- Real-server specs (`smoke-*.spec.ts`, `bash scripts/e2e-smoke.sh`): `fixtures/smoke.ts` creates or signs in the shared admin (`SmokeApi`), runs a plain SMTP listener (`SmtpStub`) so invitations arrive, creates people through the invitation flow and computes TOTP codes. Sign-ins are limited to five in a burst and then one every twelve seconds per address, so specs sign in once per person through `SmokeApi.signIn` and hand the session to a browser with `browserContext`; the script forces `commands.retention_days` through `GW_SETTING__COMMANDS__RETENTION_DAYS` so the settings page can be checked for a read-only field. The ten minute step-up freshness window cannot elapse in a test, so the step-up spec injects the first refusal and runs the real code verification.

Run the mocked specs with `pnpm test:e2e` and the real-server specs from Git Bash with `bash scripts/e2e-smoke.sh` (`just e2e-smoke` fails from pwsh); pass a spec name to run one file. Both configs use long timeouts because the dev server compiles routes on first visit and the debug server hashes passwords slowly. Specs wait on conditions with bounded deadlines, never fixed sleeps.

## Doc-sync test

`crates/gw-server/tests/it/docs_sync.rs` and `crates/gw-woven/tests/it/docs_sync.rs` (`cargo nextest run -p gw-server -p gw-woven docs_sync::`) fail the normal test run when a reference table in the docs and the code disagree, in either direction. A reference table is wrapped in `<!-- sync:<name> -->` and `<!-- /sync:<name> -->` markers (with a blank line inside each marker); the test reads the backticked words of one column and compares them with the names the code defines. The failure lists every name missing from the doc and every name the doc has but the code lacks, with the file to edit. Fix the doc, not the test.

| Marker | Doc and column | Names come from |
| --- | --- | --- |
| `command-kinds` | [protocol.md](protocol.md) kind policy, first column | the arms of `CommandKind::name` in `gw-protocol` |
| `topics` | [realtime.md](realtime.md) topics, first column (the part before `:`) | `TOPICS` in `events/topics.rs` |
| `settings` | [configuration](../user/configuration.md#runtime-settings) runtime settings, first column | `SettingsRegistry::production()` |
| `permissions` | [permissions](../user/permissions.md#permissions) first column | `Verb::ALL` |
| `tables` | [database.md](database.md#tables) tables, second column | `CREATE TABLE` minus `DROP TABLE` in `gw-db/migrations/sqlite/` |
| `woven-handlers` | [woven.md](woven.md#handler-map) handler map, first column | `CommandKind::name`; each named source file must exist and mention the kind |

When you add a command kind, topic, setting, verb, table or handler, add its row to the matching table in the same change. A new table needs the same marker pair; the reader is `gw_testkit::docs_sync`.

## Pipeline jobs

| Job | Runs | Report |
| --- | --- | --- |
| `lint:rust`, `lint:web`, `lint:structure` | Merge requests, `main` and `develop` | none |
| `test:rust` | Merge requests, `main` and `develop` | Doc tests, then JUnit per run in the merge request test widget: `junit-sqlite.xml` (not on `develop`) and `junit-postgres.xml` (merge requests targeting `develop`, `develop`; names prefixed `postgres/`) |
| `test:web` | Merge requests, `main` and `develop` | JUnit in the merge request test widget |
| `test:rust-coverage` | `develop` only | JUnit and Cobertura coverage in the merge request diff; the SQLite run on `develop` |

Reports expire after one week. Tests must not need network access or secrets.

The Linux test binaries compile once per job. `scripts/ci/test-rust.sh` takes a mode, so local runs and every job use the same script:

| Mode | Used by | Does |
| --- | --- | --- |
| `all` (default) | `just test` | Builds and runs nextest, then the doc tests; with `GW_TEST_PG_URL` set each dual-backend test runs both backends in one process |
| `pipeline` | `test:rust`, `just ci-ready` | One build, then the doc tests and one nextest run per backend in `GW_TEST_BACKENDS` (`sqlite`, `postgres`; default `sqlite`, plus `postgres` when `GW_TEST_PG_URL` is set). Every step runs even after a failure and the exit code reports any failure |
| `coverage` | `test:rust-coverage` | `cargo llvm-cov nextest` with the `ci` profile; on `develop` it is the SQLite run, so `test:rust` skips its SQLite run there |

`GW_TEST_PACKAGES` (space-separated packages) and `GW_NEXTEST_FILTER` (a nextest filterset) narrow any mode, for example `GW_TEST_PACKAGES=gw-db GW_NEXTEST_FILTER='test(/^settings_repo::/)' bash scripts/ci/test-rust.sh pipeline`. Job graph, caches and runner storage: [ci.md](ci.md#rust-test-jobs).
