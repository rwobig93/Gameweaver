# Developer setup

Audience: contributors setting up a local development environment.

## Prerequisites

| Tool | Notes |
| --- | --- |
| rustup | Installs the toolchain pinned in `rust-toolchain.toml` |
| Node | Version in `.node-version`; a newer major that meets the `engines` minimum in `web/package.json` is accepted with a warning |
| pnpm | Version from the `packageManager` field in `web/package.json`; enabled through corepack when available |
| Git Bash (Windows) | CI recipes in the `justfile` call `bash` |
| PowerShell 7 (`pwsh`) | The `justfile` sets `windows-shell` to `pwsh`, so every recipe needs it on Windows |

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

This runs `scripts/dev.sh` (`scripts/dev.ps1` on Windows): `gw-server run --config dev/server.dev.toml` plus the Vite dev server, and stops both when either exits. The development configuration listens on `127.0.0.1:8080` over plain HTTP, puts the Woven listener on `127.0.0.1:7443` and keeps the database, key and setup token under `temp/`. The Vite dev server proxies `/api` to the server. To exercise a real Woven, enroll one against that listener as described in [woven.md](woven.md#enrollment-and-trust).

## Find the tasks

```bash
just --list
```

Next steps: [conventions.md](conventions.md) for the project rules and [web.md](web.md) for the frontend.
