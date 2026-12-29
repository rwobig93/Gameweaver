# Conventions and project structure

Audience: developers and coding agents. Read this before changing the repository; every merge request confirms adherence.

## Project structure

The layout below mirrors [.agents/project-map.md](../../.agents/project-map.md), which is the working copy. Update both in the same change that adds, moves or repurposes a path.

```text
Cargo.toml, Cargo.lock, rust-toolchain.toml   Rust workspace manifest, lockfile, pinned toolchain
rustfmt.toml, clippy.toml, deny.toml          formatter, lint and dependency policy
cliff.toml, osv-scanner.toml                  changelog and vulnerability scan config
justfile, .editorconfig, .gitattributes       task entry point, editor and git attribute settings
.node-version                                 pinned Node
README.md, CONTRIBUTING.md, SECURITY.md       project entry points; LICENSE is the license text
AGENTS.md                                     read-first index for developers and coding agents
.agents/                                      project-map.md and non-commit-specific memories/
.cargo/config.toml, .config/nextest.toml      cargo aliases and build environment, nextest profiles
.githooks/                                    commit-msg hook (enabled by just hooks)
crates/
  gw-protocol/                                Woven <-> server and browser WS wire types
  gw-common/                                  confined paths, atomic writes, hashing, safe archive extraction
  gw-gamedef/                                 game definitions, profile layering, placeholders, config formats
  gw-query/                                   A2S and Minecraft SLP query clients
  gw-update/                                  signed manifest, verification, verified download, update records
  gw-verify/                                  standalone signature checker for the install scripts (minisign-verify only)
  gw-update-helper/                           privileged update helper that verifies and applies updates
  gw-db/                                      repository traits, sqlx SQLite/PostgreSQL, migrations per dialect
  gw-server/                                  axum server (api, auth, rbac, audit, jobs, events, ws, ...)
  gw-woven/                                   Woven host service (service, conn, state, exec, runtime, ...)
  gw-shim/                                    per-server supervisor owning game stdio and console log
  gw-testkit/                                 fake Woven, helper binaries, test fixtures (dev only)
web/                                          React SPA: src/{app,routes,features,components,lib,styles,test}, e2e/
assets/brand/                                 brand masters (SVG, ICO) and their README; web icons live in web/public/
dev/                                          server.dev.toml, the configuration just dev runs
fuzz/                                         cargo-fuzz workspace (outside the root workspace): fuzz_targets/, checks/ (shared with the replay tests), corpus/ seeds, pinned nightly
keys/                                         public keys of releases (release-signing.pub, release-signing-next.pub) and of the game catalog (catalog-signing.pub, catalog-signing-next.pub), and the rpm signing public key
release/min-version                           version floor written into the update manifests
packaging/                                    one directory per target: linux/, systemd/, nfpm/, windows/ (nsis/), docker/, examples/, testing/
scripts/                                      development, setup and human-run scripts
scripts/ci/                                   pipeline scripts shared with local runs
scripts/lib/                                  shared shell and PowerShell helpers
.gitlab-ci.yml, .gitlab/ci/                   pipeline split by concern
.gitlab/merge_request_templates/              merge request templates
.github/                                      issue forms and pull request template of the GitHub mirror
ci/image-pins.env, ci/tool-versions.env       pinned CI images and tool versions
docs/                                         human-only docs: user/, dev/ (adr/), images/screenshots/, screenshots.md
temp/                                         local scratch, plans and throwaway tests; never committed
```

### Placement rules

- `docs/` is human-only documentation: `docs/user/`, `docs/dev/`, `docs/dev/adr/`. Plans, research and handoffs for agents go in `temp/`.
- Root `scripts/` holds development, setup and human-run scripts only. Pipeline scripts go in `scripts/ci/`; shared helpers go in `scripts/lib/`.
- New crates go under `crates/gw-<name>/` and are added to the workspace dependencies in `Cargo.toml`.
- Web code goes under `web/src/{app,routes,features,components,lib,styles,test}`; see [web.md](web.md).
- Packaging goes under `packaging/<target>/`; release public keys go under `keys/` and the update version floor in `release/min-version`.
- `temp/` is local-only and ignored by git. `.agents/` is committed and holds the project map and non-sensitive memories only.
- New files at the repository root need an entry in the allowlist in [scripts/ci/check-structure.sh](../../scripts/ci/check-structure.sh).
- Shared append-only registries (router, repository modules, permission catalog, job registry, event topics, settings registry, protocol modules, Woven handlers, navigation and query keys) take one line per feature. Add your line; do not reorder or rewrite neighbors, so parallel branches merge cleanly.

## Language

Use US English for code, text and names: identifiers, API paths, setting keys, stored values, file names, comments, tests, docs and user interface text. Write "catalog", "canceled", "license" and "color".

`just check-spelling` finds British spellings, also inside identifiers and file names. `lint:structure` and `just ci-ready` run it. The word list and the exceptions are in [scripts/ci/check-spelling.sh](../../scripts/ci/check-spelling.sh). An exception is for names we do not own, such as a method of a library, and gives its reason.

## Code conventions

### Rust

- Edition 2024 on the pinned toolchain in `rust-toolchain.toml`; formatting is `rustfmt.toml`, lints are `[workspace.lints]` in `Cargo.toml` plus `clippy.toml`.
- Library crates document public items (`missing_docs`).
- Return errors with context (`thiserror` in libraries, `anyhow` in binaries). `unwrap`, `expect`, `dbg!` and `todo!` are denied outside tests.
- Never execute a shell or build command lines from strings; spawn processes with an explicit program and argument list.

### Unsafe code

Unsafe code is denied workspace-wide. Only FFI modules in `gw-woven`, `gw-shim` and `gw-common` may carry `#[allow(unsafe_code)]`, and every `unsafe` block has a `// SAFETY:` comment. The structure check fails on the attribute anywhere else.

### TypeScript and React

- Strict TypeScript on the 6.0.x line, formatted and linted by Biome; the reasons and exact versions are in [web.md](web.md).
- Organize by feature folder under `web/src/features/`; shared UI goes in `components/`, helpers in `lib/`.
- Exported symbols carry TSDoc, checked in review: [web.md](web.md#tsdoc-convention).

### PowerShell

Follow the `code-powershell` skill structure: a comment-based help block at the top, `#region` sections, and classes with methods for reusable behavior. Match [scripts/setup-dev.ps1](../../scripts/setup-dev.ps1).

### Shell

Use POSIX `sh` for self-contained scripts or bash for scripts that source [scripts/lib/common.sh](../../scripts/lib/common.sh). Both run with `set -eu` (the library adds `pipefail`) and must pass `shellcheck`.

## Testing

- Every change that adds or changes an HTTP route or WebSocket topic ships allow, deny and 404 cases using the table-driven authorization helper in `crates/gw-server/tests/support/authz.rs`. The authorization matrix (`tests/it/authz_matrix.rs`) fails until the route has a row in `tests/support/authz_expected.rs`; see [testing.md](testing.md#authorization-matrix).
- Every repository trait has a `RepoSuite` that runs on both SQLite and PostgreSQL.
- Integration tests of a crate are modules of one test binary, `crates/<crate>/tests/it/main.rs`; shared helpers go in `tests/support/`, fixtures in `tests/fixtures/` or next to the module that owns them. See [testing.md](testing.md#integration-test-layout).
- Run `just test` while working and `just verify` before a merge request.

## Comments

Comments explain ambiguity or a decision. They never reference plans, phases, todo items, tickets or sessions.

## Security rules

- Keep secrets out of code, logs, fixtures, commit messages and CI output. Examples use placeholders such as `<token>`.
- Untrusted input never reaches a shell; validate it at every boundary and confine paths.
- Verify every download by hash or signature before use.
- Do not commit host details such as addresses or hostnames. The public project addresses (the GitLab project and its container registry, and the GitHub repository) and the security contact address are the exception; the contact address appears only in [SECURITY.md](../../SECURITY.md).
- Report vulnerabilities as described in [SECURITY.md](../../SECURITY.md).

## Workflow

- Branch flow is feature branch, then `develop`, then `main`; merges are fast-forward only with no squash.
- Commits follow conventional commits and every commit is linted; see [CONTRIBUTING.md](../../CONTRIBUTING.md).
- Use `just` recipes as the entry point (`just --list`); pipeline jobs call the same scripts.
- Update docs in every merge request that changes behavior, paths or commands, and update the project map when paths change.
- Documentation style is in [style.md](style.md).

## Check the structure

Run the structure check locally; the pipeline runs the same script.

```bash
just check-structure
```

It fails with the offending path and the rule for: root files outside the allowlist, pipeline scripts in root `scripts/`, committed paths under `temp/`, em dashes in `docs/` markdown, crate directories not named `gw-*`, `#[allow(unsafe_code)]` outside `gw-woven`, `gw-shim` and `gw-common`, and integration test files outside `crates/<crate>/tests/it/`.

## Change a convention

Open a merge request that updates this guide, and add an ADR in `docs/dev/adr/` when the change is architectural.
