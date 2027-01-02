# Developer setup

Audience: contributors setting up a local development environment.

Quickstart, from a clean clone with the prerequisites below installed:

1. Run `cargo install --locked just` once, so `just` exists
2. Run `just setup` and wait for `dev environment ready`
3. Run `just test`; it ends with `web tests passed` after the Rust tests and doc tests pass
4. Run `just dev` and open the address the Vite dev server prints

Next steps: [conventions.md](conventions.md) for the project rules, [testing.md](testing.md) for what `just test` runs and [web.md](web.md) for the frontend.

## Prerequisites

| Tool | Notes |
| --- | --- |
| rustup | Installs the toolchain pinned in `rust-toolchain.toml` |
| Node | Version in `.node-version`; a newer major that meets the `engines` minimum in `web/package.json` is accepted with a warning |
| pnpm | Version from the `packageManager` field in `web/package.json`; enabled through corepack when available |
| Git Bash (Windows) | CI recipes in the `justfile` call `bash` |
| PowerShell 7 (`pwsh`) | The `justfile` sets `windows-shell` to `pwsh`, so every recipe needs it on Windows |
| Docker | Only for the optional PostgreSQL tests, `just ci-ready` and the container checks |

Per platform:

- Linux and macOS: a C compiler for the native dependencies. `bash` runs the setup, dev and CI scripts
- Windows: Visual Studio Build Tools with the MSVC x64 tools, and Git Bash. An x64 build works without NASM because rustls ships prebuilt objects; the ARM64 target needs clang-cl: [ADR 0001](adr/0001-tls-crypto-provider.md#toolchain-prerequisites)

## Set up

Run from the repository root:

```bash
just setup
```

On Linux and macOS this runs `scripts/setup-dev.sh`; on Windows it runs `scripts/setup-dev.ps1`. The script is idempotent and prints what it skips. It:

- installs the pinned Rust toolchain when it is not active
- checks Node and pnpm against the pinned versions (warns on a mismatch; fails when Node is below the minimum major)
- installs pinned `cargo-nextest`, `cargo-deny`, `cargo-llvm-cov` and `git-cliff`, plus `just` and `sqlx-cli` when missing
- sets `core.hooksPath` to `.githooks`

`just` itself comes from `cargo install --locked just`; install it once by hand to run `just setup` the first time.

## Install the git hooks

```bash
just hooks
```

This runs `git config core.hooksPath .githooks`, which enables the commit message check. `just setup` already does this.

## Run the app

```bash
just dev
```

This runs `scripts/dev.sh` (`scripts/dev.ps1` on Windows): `gw-server run --config dev/server.dev.toml` plus the Vite dev server, and stops both when either exits. The development configuration listens on `127.0.0.1:7080` over plain HTTP, puts the Woven listener on `127.0.0.1:7443` and keeps the database, key and setup token under `temp/`. The Vite dev server proxies `/api` to the server and needs the web dependencies; `just test` installs them, or run `pnpm install` in `web/`. To exercise a real Woven, enroll one against that listener as described in [woven.md](woven.md#enrollment-and-trust).

## Run the tests

```bash
just test
```

This runs `scripts/ci/test-rust.sh` (nextest and the doc tests, SQLite only) and `scripts/ci/test-web.sh` (`pnpm install --frozen-lockfile`, then Vitest). The first run compiles the workspace and takes several minutes. Run `just lint` for the static checks and `just verify` for both; what each recipe covers is in [testing.md](testing.md#run-the-checks-locally).

To run the tests against PostgreSQL as well, start a local PostgreSQL and export `GW_TEST_PG_URL` before `just test`: [testing.md](testing.md#postgresql-tests).

## Regenerate the API clients

```bash
just gen
```

This runs `scripts/ci/gen.sh`, which rewrites the OpenAPI document and the generated web types under `web/src/lib/api/gen` and `web/src/lib/protocol/gen`. Run it after changing a handler's `#[utoipa::path]` or a `gw-protocol` type and commit the result; `lint:codegen-drift` fails the pipeline otherwise ([api.md](api.md)).

## Regenerate the screenshots

```bash
just screenshots
```

This runs `scripts/screenshots.sh --docker` (through `scripts/screenshots.ps1` and Git Bash on Windows) and needs a running Docker. It builds a debug `gw-server` with the `demo` feature in the pipeline image, starts it on a throwaway SQLite database in the pinned Playwright image, seeds it with `gw-server demo seed`, runs the Playwright `docs-screenshots` project and reduces the images to a palette. Both images are pinned in `ci/image-pins.env`, so everyone gets the same fonts and pictures. A full run also deletes images the spec no longer takes. Pass Playwright arguments to take some only, for example `just screenshots -g admin-hosts`.

To work on the spec without rebuilding everything, run `bash scripts/screenshots.sh` directly: it uses your own toolchain and browser (`pnpm exec playwright install chromium` in `web/`). `GW_SHOTS_SKIP_BUILD=1` reuses an earlier build and `GW_SHOTS_KEEP=1` keeps `server.log` and `seed.log` in `temp/screenshots/`. Do not commit the images of such a run. How the demo data and the images are built is in [testing.md](testing.md#documentation-screenshots).

## Browse the Rust reference

```bash
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --open
```

This builds the rustdoc of every workspace crate into `target/doc/`. The pipeline publishes the same tree as an artifact: [ci.md](ci.md#rustdoc).

## Fix common problems

| Symptom | Cause | Fix |
| --- | --- | --- |
| `just setup` fails with `pwsh` not found (Windows) | The `justfile` runs every recipe in PowerShell 7 | Install PowerShell 7 and open a new terminal |
| `just`: command not found | `just` is installed by the setup script itself | Run `cargo install --locked just` once |
| Setup stops on the Node version | Node is below the `engines` minimum in `web/package.json` | Install the version in `.node-version`; a newer major only warns |
| A test aborts with a message about running in its own process | The log-capturing tests refuse `cargo test` | Run them with `cargo nextest run`: [testing.md](testing.md#integration-test-layout) |
| `just e2e-smoke` cannot find the Playwright browser (Windows) | The recipe was started from `pwsh` | Run `bash scripts/ci/e2e-smoke.sh` from Git Bash |
| `git commit` is rejected | `.githooks/commit-msg` checks conventional commits | Fix the subject as described in [CONTRIBUTING.md](../../CONTRIBUTING.md), or run `just hooks` if the hook is missing |
| PostgreSQL tests are skipped | `GW_TEST_PG_URL` is unset | Export it: [testing.md](testing.md#postgresql-tests) |

## Find the tasks

```bash
just --list
```
