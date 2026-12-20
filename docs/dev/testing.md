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

## nextest profiles

Defined in `.config/nextest.toml`.

| Profile | Use | Behaviour |
| --- | --- | --- |
| `default` | `cargo nextest run` locally | Stops at the first failure |
| `ci` | `scripts/ci/test-rust.sh` and the pipeline | One retry per test, runs every test despite failures, writes JUnit to `target/nextest/ci/junit.xml` |
| `ready` | `scripts/ci/ci-ready.sh` | No retries, runs every test despite failures; no JUnit |

## Check readiness before pushing

Merge request pipelines can pass while the `develop` pipeline fails on timing-sensitive tests: the linux runner is a shared 16 CPU host running several cargo jobs at once, and the `ci` profile retries a failing test once. `just ci-ready` reproduces that locally:

```sh
just ci-ready [--runs N] [--cpus N] [--memory SIZE] [--filter EXPR] [--skip-lint] [--skip-web] [--codegen] [--windows] [--pull]
```

It runs `scripts/ci/ci-ready.sh`, which starts the pipeline image (`PIPELINE_IMAGE` in `.gitlab-ci.yml`, pulled when missing) with `--cpus 4 --memory 8g` and the `.rust-test-memory` variables, and runs the existing CI scripts inside it:

1. Rust lint: `check-rust.sh` (fmt, clippy `-D warnings`, cargo-deny) and `check-structure.sh`; `--codegen` adds `check-codegen.sh`
2. Rust tests: `test-rust.sh` with the `ready` profile (no retries) and nextest `--stress-count N` (default 3), so the whole suite runs N times; doc tests run once when no `--filter` is given
3. Web tests: `test-web.sh`, once

Every stage prints its duration. Any failing stage or test run fails the check; it lists the failing tests with their run numbers and ends with `ci-ready PASS` or `ci-ready FAIL` (exit code 0 or 1). `--windows` also runs the Rust tests natively on a Windows host with the same profile and repetition.

The repository is mounted into the container, while the cargo target, cargo registry and `web/node_modules` live in docker volumes named `gw-ci-ready-*`, so the host `target/` is untouched and reruns are warm. The first run builds everything from scratch. Remove the cache with `docker volume rm $(docker volume ls -q -f name=gw-ci-ready)`.

Quote a filter that contains parentheses so PowerShell passes it on: `just ci-ready --filter "'package(gw-protocol)'"`. A single failure in any repetition is a real flake to fix, not to retry.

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

## Woven and shim tests

- `gw-testkit` holds the configurable fake Woven (`fake_woven.rs`: any certificate, raw frames, spoofed `hello`) and throwaway CAs and forged certificates (`pki.rs`). Server tests drive it through `crates/gw-server/tests/support/woven_session.rs`; `gw-woven` tests (`conn.rs`, `exec.rs`) run Woven against the real server listener.
- Channel abuse and trust tests are indexed in [security.md](security.md#woven-channel-tests); the lifecycle security tests and source-scan guards are in [security.md](security.md#lifecycle-security-tests).
- `crates/gw-shim/tests/systemd.rs` needs root and systemd, so its tests are `#[ignore]`d. Run the test binary as root with `GW_SHIM_SYSTEMD_TEST=1`, `--ignored` and `--test-threads=1`; the setup is in [woven.md](woven.md#shim-tests).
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

`crates/gw-server/tests/docs_sync.rs` and `crates/gw-woven/tests/docs_sync.rs` fail the normal test run when a reference table in the docs and the code disagree, in either direction. A reference table is wrapped in `<!-- sync:<name> -->` and `<!-- /sync:<name> -->` markers (with a blank line inside each marker); the test reads the backticked words of one column and compares them with the names the code defines. The failure lists every name missing from the doc and every name the doc has but the code lacks, with the file to edit. Fix the doc, not the test.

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
| `test:rust`, `test:web` | Merge requests, `main` and `develop` | JUnit in the merge request test widget |
| `test:rust-postgres` | Merge requests targeting `develop`, `develop` | JUnit |
| `test:rust-coverage` | `develop` only | Cobertura coverage in the merge request diff |

Reports expire after one week. Tests must not need network access or secrets.
