# Testing

Audience: contributors and maintainers.

CI runs the same scripts as local development, so a green local run predicts a green pipeline.

## Run the checks locally

| Command | Runs |
| --- | --- |
| `just lint` | `scripts/ci/check-rust.sh` (fmt, clippy with `-D warnings`, cargo-deny) and `scripts/ci/check-web.sh` (typecheck, biome, eslint) |
| `just test` | `scripts/ci/test-rust.sh` (nextest `ci` profile, doc tests) and `scripts/ci/test-web.sh` (vitest) |
| `just check-structure` | `scripts/ci/check-structure.sh` (repository layout rules from [conventions](conventions.md)) |
| `just check-spelling` | `scripts/ci/check-spelling.sh`: US English in every file and file name (see [conventions](conventions.md#language)) |
| `just gen` | `scripts/ci/gen.sh`: regenerates the OpenAPI document and web types; CI checks for drift (see [api](api.md)) |
| `just verify` | `just lint` then `just test` |
| `just ci-ready` | `scripts/ci/ci-ready.sh`: the fast pre-push check of what changed (see below); `--full` is the one-off worst case |
| `just test-ui` | `scripts/ci/test-ui.sh`: the visual and accessibility specs in the pinned browser image (Docker); `--update` rewrites the baselines (see [Visual baselines](#visual-baselines)) |
| `just e2e-smoke` | `scripts/ci/e2e-smoke.sh`: builds `web/dist` and a debug `gw-server`, starts two servers on throwaway data directories (one reached by a host name over plain HTTP) and runs the Playwright smoke specs (see [web.md](web.md#sign-in-and-setup-pages)) |

## Test pyramid

| Layer | Where | Runs in | Details |
| --- | --- | --- | --- |
| Unit | `#[cfg(test)]` modules next to the Rust code; Vitest files (`*.test.ts`, `*.test.tsx`) next to the web code | `just test`, `test:rust`, `test:web` | [Web tests](#web-tests) |
| Integration on both databases | `crates/<crate>/tests/it/`; repository suites and API tests run each body on SQLite, then on PostgreSQL | `just test` (PostgreSQL when `GW_TEST_PG_URL` is set), `test:rust` | [Integration test layout](#integration-test-layout), [PostgreSQL tests](#postgresql-tests) |
| Authorization | One allow, deny and not-found row per route through `authz_cases`, plus the route by principal matrix | `test:rust` | [Authorization tests](#authorization-tests) |
| Woven and shim | The fake Woven of `gw-testkit` against the real server listener, and Woven against the real server | `test:rust` | [Woven and shim tests](#woven-and-shim-tests) |
| Packaging and install scripts | Shell and PowerShell tests of the install scripts, NSIS, nfpm packages and release scripts | Pipeline: `test:install-scripts`, `test:nfpm-keys`, `test:nfpm-build`, `test:nfpm-deb`, `test:nfpm-rpm`, `test:windows-packaging`, `test:ci-script-fixtures`, `release:test-scripts` (version and release notes scripts only), `release:test-publish`, `package:nsis-woven` (NSIS tests). Locally: `scripts/ci/test-install-scripts.sh`, `scripts/ci/test-nfpm-packages.sh` (usage in its header), `just test-windows-packaging` | [Linux](#linux-packaging-tests) and [Windows](#windows-packaging-tests) packaging tests |
| Property and fuzz | `crates/<crate>/tests/it/prop_<area>.rs` (proptest) and `fuzz/` (cargo-fuzz) over every parser of untrusted input | Property tests: `just test`, `test:rust`. Fuzz targets: `fuzz:run`, schedule only | [Fuzzing and property tests](#fuzzing-and-property-tests) |
| Playwright end to end | `web/e2e/`: mocked specs on the Vite dev server, real-server smoke specs | Pipeline: `test:e2e-mocked`, `test:e2e-smoke`. Locally: `pnpm test:e2e`, `just e2e-smoke` | [End-to-end specs](#end-to-end-specs) |
| Visual | `web/e2e/visual.spec.ts`: screenshots of the main screens compared with committed baselines | Pipeline: `test:web-ui`. Locally: `just test-ui` | [Visual baselines](#visual-baselines) |
| Accessibility | `web/e2e/a11y.spec.ts`: axe over every route and theme, and the keyboard pass | Pipeline: `test:web-ui`. Locally: `pnpm test:e2e`, `just test-ui` | [accessibility.md](accessibility.md) |
| Screenshots | `web/e2e/docs-screenshots.spec.ts` over seeded demo data | Locally: `just screenshots` | [Documentation screenshots](#documentation-screenshots) |

The documentation screenshots are the only Playwright layer without a pipeline job. A test never needs network access or secrets.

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

| Profile | Use | Behavior |
| --- | --- | --- |
| `default` | `cargo nextest run` locally | Stops at the first failure |
| `ci` | `scripts/ci/test-rust.sh` and the pipeline | One retry per test (`test-rust.sh` prints a warning listing every test that passed only on a retry, and the JUnit report marks it flaky), runs every test despite failures, writes JUnit to `target/nextest/ci/junit.xml` |
| `ready` | `scripts/ci/ci-ready.sh` | No retries, runs every test despite failures; no JUnit |

## Check readiness before pushing

`just ci-ready` is the check to run before every push: it proves the change against the pipeline toolchain in about 2 to 5 minutes, and the pipeline stays the full gate.

```sh
just ci-ready [--base REF] [--filter EXPR] [--skip-lint] [--skip-web] [--pull]
just ci-ready --full [--runs N] [--cpus N] [--memory SIZE] [--codegen] [--windows] [--postgres] [--filter EXPR] [--skip-lint] [--skip-web] [--pull]
```

### Fast check (default)

`scripts/ci/ci-ready.sh` lists the files changed against the merge base with `origin/develop` (committed, staged, unstaged and untracked). `--base REF` picks another ref and `--base HEAD` checks only uncommitted work; when the ref is missing it falls back to `develop`, `origin/main` and `main`, and with none of them every file counts as changed. Git runs on the host, so a git worktree works: the container receives the file list, and in a worktree the repository's git directory is mounted and a replacement `.git` file points at it. The script then starts the pipeline image (`PIPELINE_IMAGE` in `.gitlab-ci.yml`, pulled when missing) without CPU or memory limits and runs the existing CI scripts for what changed. Changed paths map to workspace crates through `cargo metadata`, so a new crate needs no configuration.

| Changed | Runs |
| --- | --- |
| Nothing | Nothing |
| Files of one or more crates | `cargo fmt --check` and `clippy --all-targets --locked -D warnings` for those crates (`-p` each), then one nextest run (`ready` profile: no retries, no stress, SQLite only) and the doc tests of those crates |
| Root `Cargo.toml`, `Cargo.lock`, `.cargo/`, `rust-toolchain.toml`, `rustfmt.toml`, `clippy.toml`, `deny.toml` or `.config/` | Clippy for the whole workspace; fmt for the whole workspace only when `rustfmt.toml` or `rust-toolchain.toml` changed; cargo-deny when a manifest, the lockfile or `deny.toml` changed. Tests run only for crates that changed themselves: a whole-workspace test run is far over the budget and the pipeline covers it |
| `packaging/docker/` | The check of the Docker example (`check-compose.sh`), on the host |
| Anything | The structure check (`check-structure.sh`) and the spelling check (`check-spelling.sh`), on the host |
| Markdown, `docs/` or `web/` | The docs link check (`check-docs.sh`), on the host |
| `fuzz/checks/` or `fuzz/corpus/` | The same as a change in the crates whose `fuzz_corpus::` tests replay that target; `fuzz/checks/replay.rs` counts for all of them |
| A docs file a `docs_sync` test reads (`docs/dev/protocol.md`, `realtime.md`, `database.md`, `docs/user/configuration.md`, `permissions.md` for `gw-server`; `docs/dev/woven.md` for `gw-woven`) | That crate's `docs_sync` tests alone, unless the crate itself changed (its full test run covers them). Other docs changes build no test binary. The mapping is `docs_sync_files` in `ci-ready.sh`; keep it in step with the tests |
| `web/` | Typecheck, lint and the unit tests, side by side on a copy of `web/` in the container filesystem (`node_modules` stays on its volume); they run before the Rust tests, because a Rust build beside them leaves too little CPU to finish in time |

An interrupt (Ctrl+C, `timeout`, SIGTERM, SIGHUP) removes the container, and with `--postgres` the PostgreSQL container and network, before the script exits with 128 plus the signal number. Dependents of a changed crate are not tested; the pipeline does that. The structure, spelling and docs checks run on the host because reading every file through the container's bind mount is several times slower.

Every stage prints its duration and the run ends with `ci-ready PASS` or `ci-ready FAIL` (exit code 0 or 1). Measured on a 16 core Docker Desktop host with warm caches while another build ran on the same machine:

| Change | Time |
| --- | --- |
| A comment in one crate | 107 s (clippy 36 s, tests 45 s) |
| A comment in one `web/src` file | 225 s (typecheck, lint and tests in parallel, 197 s) |
| No changes | 8 s |

The fast check builds incrementally: `ci-ready.sh` passes `GW_CARGO_INCREMENTAL=1` into the container, and `scripts/lib/common.sh` turns it into `CARGO_INCREMENTAL`. Without it `common.sh` sets 0, so pipelines, `just`, release builds and `--full` are not incremental. Run `GW_CARGO_INCREMENTAL=0 just ci-ready` to compare.

A cold cargo cache, or a change that rebuilds the dependency graph (a changed profile or feature set, or the first `docs/` change, which builds the `gw-server` and `gw-woven` test binaries with a different feature set), takes several minutes to well over ten; later runs are warm.

Measured on the same host with another build running: a cold cache with a `gw-server` comment change did not finish in 20 minutes (the clippy stage alone took 1001 s); the next run, with the dependencies cached, still did not finish the `gw-server` test build in 20 minutes (the crate compiles single-threaded for most of that time, so extra cores do not help); a one-line change in `gw-common` on the filled cache took 179 s (clippy 58 s, tests 69 s). The 5 minute target holds for small crates; a `gw-server` change is not reliably under it, so rely on the pipeline for that crate or narrow the run with `--filter` after the first build. The run prints `cargo cache: cold` with a hint at the start when the cargo target volume has not yet seen a passing Rust run, and `cargo cache cold|warm` in the final `PASS` or `FAIL` line.

The times above were measured without incremental builds. Two different `gw-server` edits with a warm cache, with and without them:

| Edit | `CARGO_INCREMENTAL` | Clippy | Test build | Total | Peak memory |
| --- | --- | --- | --- | --- | --- |
| First (`servers/config.rs`) | 0 | 408 s | 816 s | 1601 s | 4604 MiB |
| First (`servers/config.rs`) | 1 | 220 s | 417 s | 1023 s | 5940 MiB |
| Second (`api/game_files.rs`) | 0 | 375 s | 815 s | 1566 s | 4618 MiB |
| Second (`api/game_files.rs`) | 1 | 239 s | 535 s | 1176 s | 6104 MiB |

Incremental builds save 25 to 36% of the total. They take about 9.5 GB of the 19.8 GB target volume. The tests themselves take about 210 s either way, so a `gw-server` change stays well over the 5 minute target.

### Full check (one-off)

Use `--full` as a one-off to hunt a flaky test or before a release, never as a pre-push routine: a full pass takes about an hour (the Rust tests, three times through nextest stress mode, took 3620 s of 4138 s in the last pass). It starts the container with `--cpus 4 --memory 8g` and the `.rust-test-memory` variables, like the shared linux runner, and runs the CI scripts for the whole workspace:

1. Rust lint: `check-rust.sh` (fmt, clippy `-D warnings`, cargo-deny), `check-structure.sh` and `check-spelling.sh`; `--codegen` adds `check-codegen.sh`
2. Rust tests: `test-rust.sh pipeline`, like the pipeline's `test:rust` job (one build, the doc tests, then the SQLite run), with the `ready` profile (no retries) and nextest `--stress-count N` (default 3), so the whole suite runs N times per backend; doc tests run once when no `--filter` is given
3. Web tests: `test-web.sh`, once

Any failing stage or test run fails the check; it lists the failing tests with their run numbers. `--windows` also runs the Rust tests natively on a Windows host with the same profile and repetition.

`--postgres` adds the PostgreSQL run after the SQLite run, as `test:rust` does on merge requests targeting `develop`: it starts a throwaway PostgreSQL container with the CI service's image digest and flags and trust auth, on a private docker network shared only with the test container (no published port), and removes the container, its data volume and the network on exit, including on an interrupt. The failing-test list names the backend of each failure.

The repository is mounted into the container, while the cargo target, cargo registry and `web/node_modules` live in docker volumes named `gw-ci-ready-*`, so the host `target/` is untouched and reruns are warm. The target volume is `gw-ci-ready-target-<toolchain channel>`, one per toolchain and shared by every branch and worktree (the container always builds at `/work`, so cargo reuses the artifacts); a toolchain change creates a new volume and removes the old ones. The first run builds everything from scratch. Incremental builds grow the target volume: when it is larger than 30 GB at the start of a run, the run deletes the incremental folders in it and says so (`ci-cache.sh incremental-prune`; skipped while another container uses the volume). Remove the cache with `docker volume rm $(docker volume ls -q -f name=gw-ci-ready)`.

Quote a filter that contains parentheses so PowerShell passes it on: `just ci-ready --filter "'package(gw-protocol)'"`. A single failure in any repetition is a real flake to fix, not to retry.

## PostgreSQL tests

Tests that need PostgreSQL run only when `GW_TEST_PG_URL` is set. CI sets it in `test:rust` against a throwaway service container and runs the PostgreSQL run on merge requests targeting `develop` and on `develop`, on PostgreSQL 19. The nightly `test:postgres-oldest` runs the gw-db tests on 16, the oldest version the [user docs](../user/configuration.md#use-postgresql) name as supported. Locally, start any PostgreSQL and export the URL:

```sh
export GW_TEST_PG_URL=postgres://gw_test@localhost:5432/gw_test
```

The example URL assumes a container started with `POSTGRES_HOST_AUTH_METHOD=trust`, which accepts connections without a password.

For a throwaway database, durability can be turned off to speed the tests up; the PostgreSQL service of CI's `test:rust` runs the same flags. The connection limit must exceed test threads times the pool size (16 x 10 in CI):

```sh
docker run --rm -d -p 127.0.0.1:5432:5432 -e POSTGRES_USER=gw_test -e POSTGRES_DB=gw_test \
  -e POSTGRES_HOST_AUTH_METHOD=trust postgres:19-alpine \
  postgres -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=300
```

`with_each_backend` runs every body on SQLite and then on PostgreSQL. `GW_TEST_SKIP_SQLITE=1` skips the SQLite run when `GW_TEST_PG_URL` is set; without a PostgreSQL URL it is ignored, so a body always runs on at least one backend. The PostgreSQL run of `test:rust` (`test-rust.sh pipeline`) sets it because the SQLite run before it, which unsets `GW_TEST_PG_URL`, already covers SQLite; the doc tests run once, before both. Tests that do not use `with_each_backend` run unchanged.

The gw-server and gw-woven integration tests reuse the gw-db harness (`crates/gw-db/tests/support/harness.rs`, declared by path in their `tests/it/main.rs`) and honor `GW_TEST_PG_URL` too.

### PostgreSQL test databases

Every PostgreSQL body of `with_each_backend` gets its own database, copied from a template that holds every migration:

1. The first test of a run creates the template `gw_tpl_<hash>` in the `GW_TEST_PG_URL` server, under a session advisory lock so concurrent test processes wait for one build. The hash covers the version and checksum of every PostgreSQL migration, so an added or edited migration gets a new template and a stale one is never reused
2. The template is migrated into the `gw_test` schema (not `gameweaver`, so hard-coded schema names still fail), closed to connections and only then renamed to its final name; a build interrupted by a crash leaves a `gw_tpl_<hash>_build` database that the next build drops
3. Each body runs on `CREATE DATABASE gw_test_<unix time>_<uuid> TEMPLATE gw_tpl_<hash> STRATEGY FILE_COPY` (FILE_COPY from PostgreSQL 15; about 2.5 times faster than the default WAL_LOG with durability off, measured with 16 concurrent copies) and the database is dropped with `WITH (FORCE)` afterward, also when the body panics

A copy takes tens of milliseconds, while migrating a schema takes seconds and serializes across tests, because sqlx holds a per-database advisory lock while it migrates.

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

### Authorization matrix

`tests/it/authz_matrix.rs` calls every route of the server API as eight principals (anonymous, Woven, disabled, unrelated, owner, service account with a narrow token, Operator and Admin) against the caller's own, another and a nonexistent entity, about 2,000 requests per backend, and checks each answer against what the route is meant to need. It audits the feature rows above and does not replace them: the seeded entities have no rows behind them, so an allowed caller usually reaches a handler answer such as 404 or a validation error, and the feature modules assert the exact allowed answers with real data.

- `tests/support/authz_expected.rs` holds one row per route with its `Need` (`Public`, `PublicBySetting`, `Session`, `Mine`, `Global(verbs)` or `Scoped(verbs)`), written independently of the router's own policy table
- What each principal must get is derived from the `Need`, the verbs the principal's roles hold (read from the database) and the relation: signed-out callers get 401, callers without the verb 403 or 404, scoped routes hide entities from callers without access (404, or 400, 415 and 422 when body validation runs first), and a caller the guard lets through gets anything but 401, 403 and 500
- A success body for an unrelated or owning caller must not name entities that caller cannot see, and a mutating or reading route must not succeed for an id that does not exist
- The answer check is split into ten shards (`every_route_answers_every_principal_as_declared_shard_0` to `_9`): shard `n` calls the routes whose position in `EXPECTED` modulo ten is `n`, each in its own world, so nextest runs them concurrently and each takes about 15 to 20 s on SQLite instead of one 150 s test. A request keeps its position in the whole matrix, so client addresses stay unique across shards. `the_shards_cover_every_route_exactly_once` fails when a shard test is missing or a route is in no shard or two; the two coverage checks below still read the whole table
- Missing rows are detected two ways: `every_router_route_has_a_matrix_row_and_the_same_policy` compares the router's routes and policies with the table (a new route, a removed route or a changed policy fails it), and `every_route_has_deny_allow_and_hidden_rows` fails when a route produces no deny, allow, unknown-entity or hidden row
- To add a route: add its row to `EXPECTED`, run `cargo nextest run -p gw-server authz_matrix::`, and fix the route or, for an id that legitimately succeeds, name it in `SUCCEEDS_FOR_UNKNOWN_IDS` with the reason. Path parameters bind by name: `{id}` after `users`, `roles`, `grants`, `hosts`, `servers`, `profiles`, `service-accounts` or `tokens` takes the world's entities, any other parameter a fixed unknown id
- `tests/it/authz_woven.rs` is the same audit for the Woven listener: one table over every listener route with no client certificate, another host's certificate and the right host's certificate over real TLS, failing when the listener serves a path the table does not name
- `tests/it/setup_race.rs` races eight first-run setup requests from separate tasks: exactly one creates the Admin and no loser leaves an account
- Edge cases live with their features: the grant ceiling and superset rule, the last-admin guard and live revocation in `rbac_api.rs`, disabled accounts in `users_admin.rs`, socket topics and live revocation in `ws_browser.rs`, backup restore and orphaned backups in `backups_api.rs`, Steam accounts in `steam_accounts_api.rs`, mods in `mods_api.rs` and Woven update pushes in `woven_updates.rs`

## Woven and shim tests

- `gw-testkit` holds the configurable fake Woven (`fake_woven.rs`: any certificate, raw frames, spoofed `hello`) and throwaway CAs and forged certificates (`pki.rs`). Server tests drive it through `crates/gw-server/tests/support/woven_session.rs`; `gw-woven` tests (`tests/it/conn.rs`, `tests/it/exec.rs`) run Woven against the real server listener.
- Channel abuse and trust tests are indexed in [security.md](security.md#woven-channel-tests); the lifecycle security tests and source-scan guards are in [security.md](security.md#lifecycle-security-tests).
- `crates/gw-shim/tests/it/systemd.rs` needs root and systemd, so its tests are `#[ignore]`d. Run the gw-shim test binary as root with `GW_SHIM_SYSTEMD_TEST=1`, `--ignored`, `--test-threads=1` and the filter `systemd::`; the setup is in [woven.md](woven.md#shim-tests).
- Tests that need the Windows APIs run in `test:rust-windows`.
- `gw-server` tests enable its `test-support` feature through a dev-dependency on itself. It exposes `BundledWoven::load_unsigned_for_tests`, which indexes a Woven bundle without a signature, because the signed fixtures under `crates/gw-update/tests/fixtures/` list files that cannot be reproduced and new fixtures are not signed. Signature, scope and version checks use those fixtures; `woven_bundle.rs` and `woven_install.rs` cover the rest. Release builds never enable the feature, and `scripts/ci/assert-release-features.sh` fails when one does

## Windows packaging tests

`just test-windows-packaging` runs `scripts/ci/test-windows-packaging.ps1` on Windows without elevation: the install script helpers, the zip packaging against a fake release and, when `openssl` is available, the pinned HTTPS client against a local TLS 1.3 server. The `test:windows-packaging` job runs it on merge requests and protected branches with `GW_REQUIRE_TLS_CASES=1`, so a runner without openssl fails the job instead of skipping the pinned client cases. See [windows-packaging.md](windows-packaging.md).

Service registration has one test per crate (`service::windows::tests`): it creates a service with the access rights `service install` asks for, configures it and reads the recovery actions back. It needs an account that may create services and is skipped without one; `test:rust-windows` sets `GW_REQUIRE_SERVICE_TEST=1`, which makes missing rights a failure. The service starts on demand only, names a program that does not exist, is never started and is deleted at the end. Services with the same name prefix from canceled jobs are deleted first. A second test in gw-woven gives a temporary folder the permissions of the update folder, which also needs an elevated account.

Real installs are tested by hand with `scripts/ci/test-windows-install.ps1` on a fresh Windows machine that is thrown away afterward ([how to run it](windows-packaging.md#install-test-on-a-throwaway-machine)). It must never run in the pipeline, because the runner is kept between jobs.

## Linux packaging tests

`scripts/ci/test-install-scripts.sh` tests `install.sh`, `uninstall.sh` and `package-tarball.sh` without root, systemd or a network (installs go under a prefix, the registry download is stubbed and server mode runs against a local `openssl s_server`). Run it on Ubuntu 24.04 (dash, mawk) as shown in [linux-packaging.md](linux-packaging.md#tests). The pipeline runs it as `test:install-scripts` in a pinned Ubuntu 24.04 container with openssl and curl installed and `GW_REQUIRE_TLS_CASES=1` (a missing tool fails the job instead of skipping the CA pinning cases). `scripts/ci/test-nfpm-packages.sh` runs as a chain of plain-container jobs: `test:nfpm-keys` (Fedora, throwaway rpm keys), `test:nfpm-build` (pipeline image, nfpm), `test:nfpm-deb` (Ubuntu) and `test:nfpm-rpm` (Fedora); the packages travel as 1 hour artifacts. `scripts/ci/tests/check-environment-scope.sh` (job `test:ci-script-fixtures`) breaks one rule of the production environment guard per case and expects the guard to refuse it. Real installs, updates and rollbacks have no automated test because they need root and systemd.

`scripts/ci/tests/publish-release.sh` and `scripts/ci/tests/github.sh` (job `release:test-publish`) test the release scripts without a network beyond 127.0.0.1 and with throwaway keys and tokens:

- `publish-release.sh` publishes small releases to an in-memory GitLab (`stub-gitlab.mjs`) and a local bare repository. It also changes one thing per case in a complete release, such as an address, a hash, the version floor or a signature, and expects the checks to refuse it
- `github.sh` mirrors to an in-memory GitHub (`stub-github.mjs`), which serves git over HTTP from local bare repositories. It covers refused pushes, hostile git settings in the checkout, and that the token is in no output or argument. For releases it makes uploads and answers fail in every way the scripts handle and expects that nothing incomplete becomes public, that a rerun finishes the release, that a published file is never replaced and that an older version never becomes the latest

`scripts/ci/tests/package-nsis.sh` tests `package-nsis.sh` and the `makensis` minimum of `linux-preflight.sh` (input checks, fake `makensis` 3.10, and real builds of the four setups from stand-in binaries when `makensis` 3.11 or newer is on `PATH`); `package:nsis-woven` runs it first. Details: [windows-packaging.md](windows-packaging.md#nsis-installers). Installing, upgrading and uninstalling on Windows are manual checks.

## Web tests

`just test` runs Vitest (jsdom, Testing Library, msw) through `scripts/ci/test-web.sh`; helpers are in `web/src/test/` (`renderApp.tsx`, `session.ts`, `axe.ts` for accessibility checks). `pnpm test:e2e` runs the Playwright specs in `web/e2e/` against the Vite dev server with mocked API answers; `just e2e-smoke` runs the `smoke-*.spec.ts` specs against a real server. The accessibility specs are mocked too, see [accessibility.md](accessibility.md).

### End-to-end specs

Two kinds of Playwright spec live in `web/e2e/`:

- Mocked specs (projects `mocked` and `a11y`, Vite dev server): `fixtures/session.ts` answers the session and `fixtures/world.ts` (`World`) is an in-memory Gameweaver that serves the REST routes and the `/api/ws` socket the S5 pages use (dashboard, servers, console, hosts, games, profiles). No Woven can enroll against the smoke server, so host-backed flows (a crash, a start, console lines, a host arriving) are driven by the test: change the world, then `world.emit(topic, payload)`. Override or add a route with `world.route(method, pattern, handler)`; `world.unhandled` lists requests no route answered. These specs check the browser side only, the server side of the same flows is covered by the Rust tests. `fixtures/showcase.ts` puts something on every page (game pictures are drawn SVG from `fixtures/art.ts`) and `fixtures/appearance.ts` sets the theme; the accessibility and visual specs share them.
- Real-server specs (`smoke-*.spec.ts`, `bash scripts/ci/e2e-smoke.sh`): `fixtures/smoke.ts` creates or signs in the shared admin (`SmokeApi`), runs a plain SMTP listener (`SmtpStub`) so invitations arrive, creates people through the invitation flow and computes TOTP codes. Sign-ins are limited to five in a burst and then one every twelve seconds per address, so specs sign in once per person through `SmokeApi.signIn` and hand the session to a browser with `browserContext`; the script forces `commands.retention_days` through `GW_SETTING__COMMANDS__RETENTION_DAYS` so the settings page can be checked for a read-only field, and turns `steam.images_enabled` off (the screenshot server does the same) so no result depends on Steam. The ten minute step-up freshness window cannot elapse in a test, so the step-up spec injects the first refusal and runs the real code verification.

Run the mocked specs with `pnpm test:e2e` and the real-server specs from Git Bash with `bash scripts/ci/e2e-smoke.sh` (`just e2e-smoke` fails from pwsh); pass a spec name to run one file. Both configs use long timeouts because the dev server compiles routes on first visit and the debug server hashes passwords slowly. Specs wait on conditions with bounded deadlines, never fixed sleeps.

### Visual baselines

`web/e2e/visual.spec.ts` compares screenshots of the mocked app with the PNG files in `web/e2e/visual/`, so a change to the look fails the `test:web-ui` job.

- Regenerate after an intended change with `just test-ui --update` (`bash scripts/ci/test-ui.sh --docker --update`), look at the changed images and commit them with the change. A full update deletes the baselines of removed scenes; `just test-ui --update -- -g <scene>` updates some only
- The baselines only match `PLAYWRIGHT_IMAGE` of `ci/image-pins.env`, so the `visual` project exists only when `GW_VISUAL=1`, which the script sets; `pnpm test:e2e` never compares or writes them. Bump the image tag together with `@playwright/test` and regenerate
- Whole pages are taken in the Dark, Bright and a light custom theme at 1440 and 390 px; dialogs, menus, the toast and forms in Dark at 1440 and the light custom theme at 390. The clock, time zone and locale are fixed, motion is reduced and the animated background is hidden
- A failing comparison leaves the expected, actual and difference images in `temp/playwright/` (in the pipeline, the job artifacts)
- Keep the set small: add a scene for a new main page or a new kind of surface, not for every state. Pictures of games are drawn in the fixtures; never add publisher artwork

### Documentation screenshots

`web/e2e/docs-screenshots.spec.ts` (Playwright project `docs-screenshots`) takes every image on the [screenshots page](../screenshots.md) from a server seeded by `gw-server demo seed`; run it with `just screenshots`, see [setup.md](setup.md#regenerate-the-screenshots).

- The `demo` cargo feature of `gw-server` (`crates/gw-server/src/demo/`) holds the seed. It is not a default feature and no release or dist build enables it: `cargo tree -p gw-server -e features` must not list `feature "demo"` for a release build. Never enable it in a packaging job.
- `demo seed` needs a running server on an empty database. It creates seven accounts, enrolls three fake hosts through the real Woven listener with the fake Woven of `gw-testkit`, and inserts games with versions and files, eight servers in mixed states, grants, backups, activity, notifications, audit entries and a day of metric history. It then stays running so the hosts report as online and send inventory, server states, console lines and metrics, and it exits on Ctrl+C or SIGTERM. `--ready-file` is created once the data is in place.
- The `--credentials-out` JSON file holds the generated passwords of an admin and a player (never stored in the source) and the `anchor`: the start of the current hour, which every seeded time is relative to. The spec freezes the browser clock there, so ages and dates are the same distance apart on every run.
- With `GW_DEMO_RELEASE=1` in its environment, a server built with the feature presents itself as an installed release: version, install kind, a verified Woven bundle (its files do not exist) and a newer release to update to. The hooks are in `updates/mod.rs` and `woven/bundle.rs`.
- The spec signs in through the API and points SMTP at the local stub (`SmtpStub`) so the settings count as verified and no setup banner shows. Pages are 1440 wide and at least 900 high with reduced motion and nothing masked. `Studio.shoot` waits until data, pictures and fonts are there and makes the window higher until its lower edge falls between two cards; it fails when a page has no such place.
- These parts differ between two runs: absolute dates and times (with the hour in the backup schedule), the time axes of charts, when a host was last seen, and the enrollment token with the certificate fingerprint in the Add host dialog. A few antialiased pixels can differ too, which shifts the palette of an image without a visible change.
- A feature that adds a page adds a test to the spec, an entry on the screenshots page and the image to its guide.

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

## Fuzzing and property tests

Parsers and validators that take untrusted input are covered by property tests, which run with every `test:rust`, and by cargo-fuzz targets, which run on the schedule. The committed seeds of the fuzz targets are replayed with every `test:rust` too. Both assert intent where an oracle exists (round trips, confinement, rejection of hostile input, idempotence) and not only that nothing panics.

| Target | Property tests | Fuzz targets |
| --- | --- | --- |
| Woven frames (`gw-protocol`) | `gw-protocol` `roundtrip::` (round trips, arbitrary text) | `protocol_decode` |
| Runtime IPC frames (`gw-shim::protocol`, used by Woven and the shim) | `gw-shim` `prop_ipc::` (round trip, truncation, size cap, handshake proofs) | `shim_ipc_frame` |
| Definitions, overlays, layer resolution (`gw-gamedef`) | `prop_definitions::` (confined paths in validated documents, highest layer wins), `prop_layers::` (an overlay between two definitions restores the second, folded overlays resolve like two layers) | `gamedef_parse_validate` |
| Placeholders (`gw-gamedef`) | `placeholders::` (escaping per format) | `placeholder_render` |
| INI, XML, JSON and raw merge (`gw-gamedef`) | `prop_formats::` (applying twice equals applying once, for names with blanks and byte order marks, deep JSON and items in each other's way) | `config_merge` |
| `validate_relative`, `Confined` (`gw-common`) | `prop_paths::` (oracle on accepted paths, nothing created outside a root with a planted link) | `paths_validate` |
| Archive extraction (`gw-common`) | `prop_archive::` (entry names confined, nothing left behind on failure) | `archive_extract` |
| Update manifest, `keys.json`, signatures (`gw-update`, `gw-verify`) | `gw-update` `prop_manifest::`, `gw-verify` `prop_signature::` (no unsigned input is trusted, the checker agrees with the library) | `manifest_parse`, `update_verify` |
| CSR parsing (`gw-server`) | `prop_csr::` (damaged requests keep the requester key or are refused, only plain client requests pass) | `csr_parse` |
| Forwarding headers and CIDR ranges (`gw-server`) | `prop_client_ip::` (mask oracle, untrusted peers cannot be spoofed) | `client_ip` |
| A2S and Minecraft query replies (`gw-query`) | `prop_parsers::` | `a2s_parse`, `slp_parse` |

Run the property tests of a crate with `cargo nextest run -p <crate> prop_`. proptest keeps a failing case in a `*.proptest-regressions` file next to the test; commit it together with the fix.

### Replay of the fuzz seeds

The check of each fuzz target is a function in `fuzz/checks/<target>.rs`. Two callers include that file by path:

- The target in `fuzz/fuzz_targets/<target>.rs`, which feeds it generated input
- The `fuzz_corpus::` tests of the crate that owns the parser, which feed it every file in `fuzz/corpus/<target>/` on the normal toolchain and on every host

A fixed crash therefore cannot come back unnoticed once its input is a seed. Run the replay of a crate with `cargo nextest run -p <crate> fuzz_corpus::`. `just ci-ready` maps a change in `fuzz/checks/` or `fuzz/corpus/` to the crates that replay it; in the pipeline `test:rust` always runs every crate.

A build with the `test-keys` feature trusts the keys that signed the `update_verify` seeds. The replay in `gw-update` then checks that no changed content passes; the fuzz target, built with the release keys, checks that nothing passes.

### Fuzz targets

The fuzz targets live in `fuzz/`, a separate cargo workspace (the root workspace excludes it) because libFuzzer needs a nightly toolchain. `fuzz/rust-toolchain.toml` pins the nightly, `fuzz/Cargo.lock` the dependencies and `scripts/ci/fuzz.sh` the cargo-fuzz version.

```bash
bash scripts/ci/fuzz.sh list                       # the targets
FUZZ_SECONDS=60 bash scripts/ci/fuzz.sh run csr_parse   # one target for a minute (default 120 s)
bash scripts/ci/fuzz.sh repro csr_parse fuzz/artifacts/csr_parse/crash-<hash>
```

- Seeds are committed in `fuzz/corpus/<target>/` (small files built from the test fixtures); a run writes new inputs to `fuzz/work/`, which is not committed. Add a seed when a target needs a shape it cannot reach on its own.
- The run uses the address sanitizer and needs a glibc host with a C++ compiler: libFuzzer crashes on musl, so `fuzz.sh` refuses to run on the default pipeline image or on Alpine. The pipeline job uses `FUZZ_IMAGE`; locally use a Linux or WSL host with `build-essential`, or `docker run --rm -it -v "$PWD":/src -w /src rust:1.100.1-bookworm bash scripts/ci/fuzz.sh run csr_parse`.
- `fuzz:run` runs every target for 120 s on the scheduled pipeline, goes on after a crash, fails at the end with the names of the failed targets and keeps `fuzz/artifacts/` for a week. `run` writes the output of each target to `fuzz/work/logs/<target>.log` and prints a summary; the job keeps those files too. Fuzz artifacts can hold hostile input: do not commit them. Minimize a crash with `cargo fuzz tmin`, fix the code and add the minimized input as a seed in `fuzz/corpus/<target>/`, where the replay test picks it up.
- `gw-update` has a `fuzzing` feature that exposes the unsigned manifest parser to the targets and property tests. It is enabled only through a dev-dependency and the fuzz crate, and `scripts/ci/assert-release-features.sh` fails a dist build that enables it.
- A new parser of untrusted input needs a property test, and a fuzz target when it can run on arbitrary bytes: add the check in `fuzz/checks/<name>.rs`, the target in `fuzz/fuzz_targets/<name>.rs`, a `[[bin]]` entry in `fuzz/Cargo.toml`, seeds, and a test in the crate's `tests/it/fuzz_corpus.rs`.

## Pipeline jobs

| Job | Runs | Report |
| --- | --- | --- |
| `lint:rust`, `lint:web`, `lint:structure` | Merge requests, `main` and `develop` | none |
| `test:rust` | Merge requests, `main` and `develop` | Doc tests, then JUnit per run in the merge request test widget: `junit-sqlite.xml` (not on `develop`) and `junit-postgres.xml` (merge requests targeting `develop`, `develop`; names prefixed `postgres/`) |
| `test:web` | Merge requests, `main` and `develop` | JUnit in the merge request test widget |
| `test:web-ui` | `main` pushes and web runs; merge requests and `develop` pushes that change `web/` or the job | Difference images in `temp/playwright/` on failure |
| `test:e2e-mocked`, `test:e2e-smoke` | Merge requests that change `web/` or the server, and web runs ([ci.md](ci.md#end-to-end-jobs)) | Playwright traces in `temp/playwright/` on failure |
| `test:rust-coverage` | scheduled pipelines only | Cobertura coverage of the SQLite run; a second, instrumented build kept out of push and merge request pipelines |
| `test:postgres-oldest` | scheduled pipelines only | `junit-postgres.xml` of the gw-db tests on the oldest supported PostgreSQL |
| `fuzz:run` | Schedule only | `fuzz/work/logs/` and, when a target crashes, `fuzz/artifacts/` (one week); see [Fuzzing and property tests](#fuzzing-and-property-tests) |

Reports expire after one week. Tests must not need network access or secrets.

The Linux test binaries compile once per job. `scripts/ci/test-rust.sh` takes a mode, so local runs and every job use the same script:

| Mode | Used by | Does |
| --- | --- | --- |
| `all` (default) | `just test` | Builds and runs nextest, then the doc tests; with `GW_TEST_PG_URL` set each dual-backend test runs both backends in one process |
| `pipeline` | `test:rust`, `just ci-ready` | One build, then the doc tests and one nextest run per backend in `GW_TEST_BACKENDS` (`sqlite`, `postgres`; default `sqlite`, plus `postgres` when `GW_TEST_PG_URL` is set). Every step runs even after a failure and the exit code reports any failure |
| `coverage` | `test:rust-coverage` | `cargo llvm-cov nextest` with the `ci` profile; `test:rust` still runs SQLite and PostgreSQL in every pipeline |

`GW_TEST_PACKAGES` (space-separated packages) and `GW_NEXTEST_FILTER` (a nextest filterset) narrow any mode, for example `GW_TEST_PACKAGES=gw-db GW_NEXTEST_FILTER='test(/^settings_repo::/)' bash scripts/ci/test-rust.sh pipeline`. Job graph, caches and runner storage: [ci.md](ci.md#rust-test-jobs).

## Update security tests

`crates/gw-update/tests/it/adversarial.rs` and `crates/gw-server/tests/it/update_security.rs` hold the cross-cutting security cases of the update channel and first installs (what each covers is listed in [release-keys.md](release-keys.md#tests)). Run them with `cargo nextest run -p gw-update adversarial::` and `cargo nextest run -p gw-server update_security::`. They also hold static guards that read the install scripts, `ci/tool-versions.env` and every `Cargo.toml` (`test-keys` only in dev-dependencies). No fixture is signed for them: signature cases use the committed fixtures, and the end-to-end Woven update from a signed release is covered by the release dry run.
