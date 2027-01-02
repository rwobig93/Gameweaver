# CI

GitLab CI at gitlab.wobig.tech (Free tier). The root `.gitlab-ci.yml` holds only workflow rules, stages, shared variables and includes; jobs live in `.gitlab/ci/*.yml`, one file per concern. Job scripts call `scripts/ci/*.sh` so the same checks run locally and in CI.

The Windows runner, tool preflight and bumping, cache bounds and runner-side tasks are in [ci-runners.md](ci-runners.md).

## Pipeline map

| File | Contents |
| --- | --- |
| `.gitlab-ci.yml` | `workflow:rules`, `stages`, global `variables`, `default`, `include` list |
| `.gitlab/ci/templates.yml` | Hidden job templates (see Templates) |
| `.gitlab/ci/lint.yml` | Lint stage jobs |
| `.gitlab/ci/guards.yml` | Merge request guards (commit lint, main source) |
| `.gitlab/ci/test.yml` | Test stage jobs (see Rust test jobs) |
| `.gitlab/ci/security.yml` | SAST, secret detection, security gate, scheduled audit, container scans |
| `.gitlab/ci/windows.yml` | Windows runner preflight template, Rust lint/test, smoke builds, the Windows packaging test, release builds and Woven zips, maintenance sweep |
| `.gitlab/ci/build.yml` | Build stage: web bundle, static Linux release binaries and Windows smoke builds (see Build) |
| `.gitlab/ci/release.yml` | Release preparation (`release:prepare`), publishing (`release:publish`, `release:snapshot`, `release:cleanup`), the release dry run (`dryrun:*`), the GitHub mirror and releases (`mirror:github`, `release:github`, `release:github-backfill`) and the tests of their scripts (see Release preparation, Publishing, Release dry run, GitHub mirror) |
| `.gitlab/ci/package.yml` | Release packaging in two waves around the Woven bundle, the server image, SBOMs, assembly and signing (see Packaging and signing) and the package tests (see Package tests) |
| `.gitlab/ci/docs.yml` | `docs:rustdoc`, the rustdoc reference (see Rustdoc) |
| `.config/nextest.toml` | nextest profiles; `ci` writes JUnit to `target/nextest/ci/junit.xml` |
| `ci/tool-versions.env` | Pinned CI tool versions read by the preflight scripts |
| `ci/image-pins.env` | Digest pins of the release job images and the browser image (see Image pinning) |
| `scripts/ci/test-ui.sh` | Playwright specs in the browser image: visual and accessibility, mocked, smoke (see Web UI job, End-to-end jobs) |
| `scripts/ci/linux-preflight.sh` | Presence and version check for tools in the pipeline image |
| `scripts/ci/check-yaml.sh` | `yq` syntax check of the CI YAML (skips when `yq` is absent) |
| `scripts/ci/check-docs.sh` | Offline link, image and anchor check of the Markdown docs, and the external link report (see Documentation links) |
| `scripts/ci/ci-cache.sh` | Keeps the cargo and pnpm caches bounded (see [runner storage](ci-runners.md#runner-storage)) |
| `scripts/ci/fuzz.sh` | Builds, runs and reproduces the cargo-fuzz targets of `fuzz/` (see Security jobs) |

The package and release stages are added to the `include:` list by the change that creates them; see [release.md](release.md) for the release flow.

Stages in order: `lint`, `test`, `build`, `package`, `publish`. Jobs use `needs` for a DAG where it helps rather than waiting for whole stages.

## When pipelines run

| Event | Pipeline |
| --- | --- |
| Push to a branch with an open merge request | One merge request pipeline; the branch pipeline is suppressed |
| Push to `main` or `develop` with no open merge request | Branch pipeline |
| Push to any other branch with no open merge request | None |
| Schedule | Scheduled pipeline; only jobs using `.schedule-only` and `mirror:github` run |
| Run pipeline button (`web`) | Pipeline on the chosen branch |
| Run pipeline button on `develop` with `RELEASE_DRY_RUN=1` | The release dry run: the `main` release path with a throwaway key, no tag, release or `gameweaver` package ([Release dry run](#release-dry-run)) |
| Run pipeline button on `develop` with `GITHUB_BACKFILL_VERSION=X.Y.Z` | Copies that release from GitLab to GitHub, beside the usual jobs of a web run ([release.md](release.md#publish-an-older-release-on-github)) |

Notes:

- While a `develop` to `main` merge request is open, pushes to `develop` get the merge request pipeline instead of a branch pipeline
- The suppression rule only matches `push` events, so schedules and web runs on a branch with an open merge request still run
- Tags do not start pipelines; the release flow tags from a job on `main`
- `workflow:auto_cancel:on_new_commit: interruptible` cancels running pipelines on a new commit, but only jobs marked `interruptible: true`; release and secret-holding jobs are never canceled

## Pipeline time budget

Every pipeline that gates a merge or a release (merge request, `develop` push, `main` push, release dry run) has a budget of 20 minutes wall clock. Checks that take longer and need not gate every change run in the scheduled pipeline (no budget) or as manual jobs.

| Pipeline | Longest chain | Wall clock |
| --- | --- | --- |
| Merge request | `test:rust` (build, doc tests, SQLite and PostgreSQL runs); the Windows jobs finish earlier | 714 to 1153 s measured (pipelines 1566, 1656, 1723 and 1727) |
| Merge request that changes a build input | `test:rust` beside `web:build` and `build:linux-smoke` | est. 15 to 18 min |
| `develop` push | `web:build`, `build:linux`, the Woven packages and bundle, wave 2, `release:assemble`, `release:snapshot` | 1504 to 1898 s measured (pipelines 1567, 1602 and 1657) |
| `main` push and release dry run | `build:linux-release` and `build:windows` (`dist` profile, no cache), packaging, signing, publishing | `main`: 1758 s measured (pipeline 1619), 3769 s when a Windows build waited 1748 s for a runner (1651). Dry run: 2130 s (1611) |

Merge requests stay inside the budget. `develop`, `main` and the dry run do not: they run 5 to 16 minutes over when nothing waits for a runner. The release builds use no cache by design, and the rest of the gap is below.

Where the time goes:

- `gw-server` compiles alone for 7 to 8 minutes in every Linux build and is the largest step of `test:rust`; splitting the crate is in the backlog
- Runner caches are local to each host and concurrent slot, so most `build:linux` jobs start with an empty `target/` (998 to 1164 s cold, 723 s warm). The caches stay local, so cold builds are part of the gap
- `release:snapshot` uploads about 1.5 GB at about 13 MB/s; every server package carries the 115 MB Woven bundle

What keeps pipelines inside the budget:

| Measure | Detail |
| --- | --- |
| Profiles | `develop` builds use `snapshot`, merge request smoke builds use `smoke`; `dist` is for `main` and the dry run ([Build](#build)) |
| `build:linux-smoke` | Only for merge requests that change a build input: `test:rust` already compiles and links every binary for the musl host |
| Windows targets in parallel | Every Windows job that writes a `target/` subtree uses the resource group `windows-build-<target triple>`, so the two runners take one target each and never build one target twice at once |
| Windows smoke builds | Not on `develop` pushes, where `build:windows` builds the same binaries; `test:rust-windows` runs the TLS tests on every pipeline |
| Long paths | `.windows` sets `core.longPaths` through `GIT_CONFIG_*` so `git clean` can delete the deep cargo registry paths; `.cache/` and `target/` are kept except in `main` and dry-run release jobs |
| NSIS | `package-nsis.sh` builds both architectures' setups at once |
| Windows release builds first | On `main` and in the dry run, `lint:rust-windows` and `test:rust-windows` start after both `build:windows` jobs (`rules:needs`), so the release builds do not queue behind them for the two Windows runners (one build queued 1748 s in pipeline 1651). The gain is not measured |

Build job counts: every Linux build uses `CARGO_BUILD_JOBS=8`; do not raise it. Both targets can share one 15.5 GB host. The release builds peak at 4284 to 5020 MiB with 8 jobs, `build:linux` peaked at 4356 to 6241 MiB with 4. Go back to 4 when a job is killed for memory. Release builds use thin LTO with 16 codegen units. The Windows builds set no cap.

Considered and rejected: `opt-level = 0` workspace crates in `snapshot` (larger packages), `opt-level = 1` third-party crates there (helps only cold caches and invalidates every cached target), parallel uploads in `release:snapshot` (concurrent first uploads can make two package records) and dropping the `develop` aarch64 or rpm packages (their only `develop` coverage).

Not run on every pipeline:

| Job | Runs | Why |
| --- | --- | --- |
| `test:rust-coverage` | Schedule | A second, instrumented build (725 to 1100 s) |
| `test:postgres-oldest` | Schedule | The newest PostgreSQL runs on every MR; the oldest supported one rarely breaks alone |
| `fuzz:run` | Schedule | 13 targets of 120 s each, plus a nightly build |
| `build:windows-tls-smoke` | Schedule; manual on MR and web | Builds aws-lc for both Windows targets; `build:windows` and `test:rust-windows` cover the build and the handshake on `develop` |
| `build:windows-arm64-smoke` | Manual on MR | `build:windows` builds arm64 on `develop` |
| `build:linux-smoke` | MR that changes a build input; manual on other MRs | See above |
| `lint:docs-external-links`, `container:rescan`, `release:cleanup`, `maintenance:windows-sweep` | Schedule | Third-party requests, re-scans of published images and housekeeping |
| `audit:cargo-deny`, `audit:osv` | Schedule, `main` push, release dry run; a warning on `develop` | Advisories change without a commit |

## Global variables

| Variable | Value | Purpose |
| --- | --- | --- |
| `CARGO_INCREMENTAL` | `0` | No incremental builds in CI. The scripts set the same through `scripts/lib/common.sh`; only the fast [ci-ready](testing.md#fast-check-default) check overrides it |
| `CARGO_TERM_COLOR` | `always` | Colored logs |
| `CARGO_NET_RETRY` | `5` | Retry registry fetches |
| `CARGO_HOME` | `$CI_PROJECT_DIR/.cache/cargo` | Project-local registry so it can be cached; installed cargo tools stay on `PATH` from the image |
| `PNPM_STORE_DIR`, `pnpm_config_store_dir` | `$CI_PROJECT_DIR/.cache/pnpm` | Project-local pnpm store so it can be cached |
| `GIT_DEPTH` | `20` | Shallow clones; jobs that need history (versioning, commit lint) fetch more |
| `PIPELINE_IMAGE` | `registry.gitlab.wobig.tech/public-registry/pipeline-web:latest` | Build image for MR and develop jobs |
| `PIPELINE_IMAGE_DIGEST`, `DIND_IMAGE`, `TRIVY_IMAGE`, `FUZZ_IMAGE`, `PLAYWRIGHT_IMAGE` | `name:tag@sha256:...` | Digest pins for release jobs, the dind service, the Trivy scans, `fuzz:run`, `test:web-ui` and the end-to-end jobs; generated from `ci/image-pins.env` (see Image pinning) |
| `GW_GITHUB_REPOSITORY` | `rwobig93/Gameweaver` | The public mirror on GitHub (set in `release.yml`, see GitHub mirror) |

No secrets are defined in YAML. Signing variables are protected, masked and scoped to the `production` environment, and only the consuming release job references them.

Defaults: `timeout: 30m` and one retry on `runner_system_failure` or `stuck_or_timeout_failure`.

## Templates

Defined in `.gitlab/ci/templates.yml`. `extends` replaces arrays such as `rules` and `script` instead of merging them; reuse another template's rules with `!reference [.name, rules]`.

| Template | Effect |
| --- | --- |
| `.linux` | `tags: [linux]`, image `$PIPELINE_IMAGE`, `before_script` runs `linux-preflight.sh $PREFLIGHT_TOOLS`; set `PREFLIGHT_TOOLS` per job |
| `.windows` | `tags: [windows]` (PowerShell shell executor) |
| `.interruptible` | `interruptible: true` |
| `.not-schedule` | Skip in scheduled pipelines |
| `.schedule-only` | Run only in scheduled pipelines |
| `.mr-and-protected` | Run on merge requests, `main` and `develop` pushes, and web runs |
| `.cargo-cache` | Registry cache (key `cargo-registry`) and `target/` cache (key `cargo-target-<CARGO_TARGET_KEY>`); pull-only unless `CARGO_CACHE_POLICY: pull-push`; `after_script` prunes both before the save |
| `.pnpm-cache` | pnpm store cache (key `pnpm-store`); pull-only unless `PNPM_CACHE_POLICY: pull-push`; `after_script` prunes the store before the save |

A job that overrides `before_script` drops the preflight; include it again with `!reference [.linux, before_script]`.

## Web UI job

`test:web-ui` (`test.yml`) runs `scripts/ci/test-ui.sh`: the accessibility specs and the [visual baselines](testing.md#visual-baselines). It is required for publishing (`.publish-gate`).

- Image: `PLAYWRIGHT_IMAGE`, the official Playwright image at the version of `@playwright/test`. The pipeline image is Alpine, which Playwright's browsers do not support, and its packaged Chromium moves with the distribution, so baselines made with it would not stay stable. The image ships Node; the script installs the pnpm version of `web/package.json`
- Runs on every `main` push and web run (the publish gate needs it there); on merge requests and `develop` pushes only when `web/`, `scripts/ci/test-ui.sh`, `ci/image-pins.env` or `test.yml` change
- No Rust and no server: it builds the web app once and serves the bundle, with the API mocked. The difference images are artifacts of a failed run

## End-to-end jobs

Two required jobs (`test.yml`) run `scripts/ci/test-ui.sh` in `PLAYWRIGHT_IMAGE`, on merge requests that change `web/`, `crates/`, the Cargo manifest or lockfile, or the jobs themselves, and on web runs. A failed run keeps the Playwright traces in `temp/playwright/` for a week.

| Job | Runs | Needs |
| --- | --- | --- |
| `test:e2e-mocked` | `test-ui.sh --mocked`: the [mocked specs](testing.md#end-to-end-specs) on the Vite dev server, 2 browsers and one retry (a spec that passed only on the retry is listed as flaky) | Nothing |
| `test:e2e-smoke` | `test-ui.sh --smoke`: `scripts/ci/e2e-smoke.sh` without a build (`GW_SMOKE_SKIP_BUILD=1`) | `test:rust` for `gw-server`, `web:build` for `web/dist` |

- `test:e2e-smoke` compiles nothing: `test:rust` hands on a stripped copy of the debug `gw-server` it builds for its tests, and `GW_WEB_DIR` points that server at the bundle. The binary is static (musl), so it runs in the browser image
- That binary is built with the features the tests enable (`test-support`, the test release keys), unlike a shipped one
- It starts after `test:rust`, so it ends a merge request pipeline

## Preflight

`scripts/ci/linux-preflight.sh <tool>...` checks each tool with `command -v` and a version probe, with no downloads and in well under a second.

- Missing tool: fails and names the tool and `$PIPELINE_IMAGE`
- Version mismatch: warns on merge request and `develop` pipelines, fails on the `main` pipeline (override with `GW_PREFLIGHT_STRICT=1` or `0`)
- Minimum version: `makensis` below `NSIS_MIN_VERSION` (`ci/tool-versions.env`, 3.11) or with an unreadable version fails on every pipeline, whatever `GW_PREFLIGHT_STRICT` says; older NSIS creates its plugins temp dir under `%WINDIR%\Temp`, where a local user can win a race against an elevated installer (CVE-2025-43715). `scripts/ci/tests/package-nsis.sh` checks it with a fake `makensis` reporting 3.10
- Pins: `ci/tool-versions.env`, `rust-toolchain.toml`, `.node-version` (major only) and the `packageManager` field in `web/package.json`
- The cargo tool pins in `ci/tool-versions.env` must equal those in `scripts/setup-dev.sh`

Run it locally to see what a machine has, for example `bash scripts/ci/linux-preflight.sh rust cargo-nextest`.

### Full runner disk

The preflight warns (it never fails) when the build directory or the temp directory has less than 15 GiB free (`GW_PREFLIGHT_MIN_FREE_GIB`).

It cannot warn when the disk is already full: the job then dies in the runner's own shell, before any script of this repository starts. Recognize it by `printf: write error: No space left on device` within seconds of the job start. **Clearing the disk of that runner is the fix** ([Runner host maintenance](ci-runners.md#runner-host-maintenance)). Retrying helps only when the retry lands on another runner.

## Validating the configuration

GitLab CI Lint needs a token on the API, so validate in the UI: CI/CD > Editor > Validate (or Lint). `lint:ci-config` additionally runs `yq` over the CI YAML when the image provides it and skips otherwise.

## Merge request guards

Defined in `.gitlab/ci/guards.yml`. All run in merge request pipelines only, in the `lint` stage.

| Job | Runs when | Fails when |
| --- | --- | --- |
| `lint:commits` | every merge request | any commit subject in the merge request, or the merge request title, does not match the Conventional Commits pattern in [CONTRIBUTING.md](../../CONTRIBUTING.md) |
| `guard:main-source` | merge request into `main` | the source branch is not `develop` |
| `guard:main-source-project` | merge request into `main` | the source project differs from this project (fork) |

GitLab Free has no push rules, so these jobs are the enforcement. Once "Pipelines must succeed" is enabled (via `scripts/setup-gitlab-project.sh`), a failed guard blocks the merge.

A leading `Draft: ` on the merge request title is ignored by the title check.

### Fixing a failed commit lint

The job log names each invalid subject. Rewrite them locally and force-push the branch:

```bash
git fetch origin
git rebase -i origin/develop      # mark each bad commit as "reword", save, edit the subject
git push --force-with-lease
```

The merge request title is edited in GitLab and needs no rebase.

### Fixing a failed main source guard

Retarget the merge request to `develop`. Only `develop` merges into `main`.

## Project settings script

`scripts/setup-gitlab-project.sh` applies settings YAML cannot enforce, including the generic package duplicate exception `^gameweaver(-dryrun)?-latest$` on the parent group (GraphQL `updateNamespacePackageSettings`). It is human-run and idempotent.

```bash
GITLAB_TOKEN=... scripts/setup-gitlab-project.sh --dry-run   # print intended changes
scripts/setup-gitlab-project.sh                              # prompts for the token
```

Env: `GITLAB_URL` (default `https://gitlab.wobig.tech`), `PROJECT_PATH` (default `applications/gameweaver`), `GITLAB_TOKEN` (token with `api` scope and Maintainer role; prompted when unset). Requires `curl` and `jq`.

The "merge checks" section sets `only_allow_merge_if_pipeline_succeeds` and `only_allow_merge_if_all_discussions_are_resolved` to true and verifies `merge_method` is `ff`, `squash_option` is `never` and `ci_pipeline_variables_minimum_override_role` is `maintainer`. A second run reports no changes.

Read with the GitLab API on 2026-12-29: `only_allow_merge_if_pipeline_succeeds` and `only_allow_merge_if_all_discussions_are_resolved` are `true`, `merge_method` is `ff`, `squash_option` is `never`, `ci_pipeline_variables_minimum_override_role` is `maintainer`, `ci_push_repository_for_job_token_allowed` is `true`, and the parent group refuses duplicate generic files except `^gameweaver(-dryrun)?-latest$`.

## Rust toolchain on linux jobs

The pipeline image ships rustup with a different stable release than `rust-toolchain.toml` pins, and the file lists four cross targets. Linux Rust jobs extend `.rust-host-toolchain` (in `lint.yml`), which exports `RUSTUP_TOOLCHAIN` to the pinned channel and runs `rustup toolchain install` for the host target and the components in `RUST_COMPONENTS` only. This avoids downloading the cross targets on every job and is a no-op once the image ships the pinned release. Build jobs that need a cross target run `rustup target add` themselves.

Cache policy: merge request, `main` and web jobs pull only; on `develop` pushes `lint:rust` (key `clippy`), `lint:codegen-drift` (key `codegen`), `test:rust` (key `test`), `build:linux` (keys `snapshot-<target>`) and `lint:web` (pnpm) refresh their cache with `pull-push`, and the scheduled `test:rust-coverage` refreshes key `coverage`. Every job of the `.rust-host-toolchain` template also runs `ci-cache.sh cargo-prepare` after the preflight (see [runner storage](ci-runners.md#runner-storage)).

## Rust test jobs

The Linux test binaries compile once per pipeline: `test:rust` (`.gitlab/ci/test.yml`) builds them and runs every Linux test phase from that build through `scripts/ci/test-rust.sh pipeline` (see [testing.md](testing.md#pipeline-jobs)).

| Job | Runs | Does |
| --- | --- | --- |
| `test:rust` | MR, `main` and `develop` pushes, web | One build, then the doc tests and one nextest run per backend in `GW_TEST_BACKENDS`: `sqlite postgres` on MRs targeting `develop` and on `develop` pushes, `sqlite` elsewhere |
| `test:postgres-oldest` | Schedule only | The gw-db tests on PostgreSQL 16, built from the `test` cache. Its version and the range in [Use PostgreSQL](../user/configuration.md#use-postgresql) change together |
| `test:rust-coverage` | Schedule only | `test-rust.sh coverage`: instrumented build and SQLite run with the `ci` profile (JUnit, Cobertura) |

Behavior:

- The doc tests, the SQLite run and the PostgreSQL run all execute even when an earlier one fails; the job prints a summary line per step and fails at the end. A failed build stops the job
- The SQLite run unsets `GW_TEST_PG_URL`; the PostgreSQL run sets `GW_TEST_SKIP_SQLITE=1` against the job's PostgreSQL service (durability off, `max_connections=300`), so each dual-backend test body runs once per backend across the two runs
- Each run keeps its own JUnit report, `target/nextest/ci/junit-sqlite.xml` and `junit-postgres.xml`; the PostgreSQL report's suite and class names start with `postgres/` so the merge request test widget keeps both. Both runs use the `ci` profile (one retry) and list every test that passed only on a retry
- Before the SQLite run the job runs `sync` and logs `disk ...` lines (dirty and writeback pages, in-flight I/Os and busy milliseconds per disk), then repeats the sample every 5 s during the run. In pipeline 1550 no test finished on any slot for about 34 s right after a cold build (`Sqlx(PoolTimedOut)` opening a SQLite file, a 408), while the PostgreSQL run was fine; it did not recur in pipelines 1560 to 1567 (SQLite run 56 to 94 s), so fsync pressure from the build's dirty pages is the working cause, not a proven one. The run also puts `TMPDIR`, where the tests create their databases, on `/dev/shm` when that has at least 1 GiB free (not the 64 MiB container default), which removes the fsyncs. If a stall recurs, the `disk` lines in the job log show whether the disk was busy
- Merge requests into `main`, `main` pushes and web runs skip the PostgreSQL run: `main` only receives `develop`, which already passed it
- Coverage cannot reuse the `test:rust` build because `cargo llvm-cov` needs instrumented binaries. That second build (725 to 1100 s on `develop` in pipelines 1410 to 1418) runs in the scheduled pipeline only, so `develop` pushes compile the tests once ([Pipeline time budget](#pipeline-time-budget))
- Filters in CI and docs use packages and nextest filtersets (`GW_TEST_PACKAGES`, `GW_NEXTEST_FILTER`, for example `package(gw-server) and test(/^servers_api::/)`), never per-file `--test` names, because each crate's integration tests build into one test binary

Every job keeps `needs: []`. The merge request critical path is `test:rust`: the build (13 to 14 minutes on a cold cache with 4 build jobs in pipelines 1417 and 1418, expected lower with `CARGO_BUILD_JOBS=8` and one integration test binary per crate), the doc tests (about 15 s), the SQLite run (about 50 s) and the PostgreSQL run (423 s in pipeline 1417, before the template database harness). Before, `test:rust` and `test:rust-postgres` each compiled the same ~360 crates in parallel, and `test:rust-postgres` set the critical path at about 22 minutes.

Reproduce locally with `just ci-ready --full --postgres`, a one-off check (see [testing.md](testing.md#check-readiness-before-pushing)), or on a host with `GW_TEST_PG_URL` set and `bash scripts/ci/test-rust.sh pipeline`.

A release pipeline runs its release builds and its tests on the same Linux runners, so a test with a time limit can fail there under load; retry the job once the builds are done. `test:rust` does not wait for the builds, because that would add about 900 s to the pipeline.

## Rust test memory

`just ci-ready --full` reproduces these limits locally as a one-off; the default `just ci-ready` is the fast pre-push check and runs without them (warm: 107 s for a small one-crate change, 225 s for a web-only change, 8 s without changes; a `gw-server` change exceeds 20 minutes even with warm dependencies, measured without incremental builds, which the fast check now uses and which are not measured yet; see [testing.md](testing.md#check-readiness-before-pushing)). It keeps one cargo target volume per toolchain, `gw-ci-ready-target-<channel>`, shared by every branch and worktree, prints `cargo cache: cold` with a hint when that volume has not yet seen a passing Rust run and ends with `ci-ready PASS (<s>s, cargo cache cold|warm)`.

The compiling Rust test jobs, `test:rust`, `test:postgres-oldest` and `test:rust-coverage`, extend `.rust-test-memory` (`.gitlab/ci/test.yml`): `CARGO_BUILD_JOBS=4`, `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`. The linux runner runs several jobs at once on shared memory; a cold-cache develop pipeline had rustc and `ld` OOM-killed (SIGKILL) and the coverage job thrash until its timeout. The linux preflight logs `MemTotal`, `MemAvailable`, the cgroup limit and the CPU count, so check a job log before changing the cap. The pipeline run of `test-rust.sh` ends with an `[info]` line giving the job cgroup's peak memory in MiB. `test:rust` alone trials `CARGO_BUILD_JOBS=8`: compare its peak memory with the other jobs' and revert to 4 if it nears the runner limit or any job is OOM-killed. The template sets a 45 minute timeout and `test:rust-coverage` raises it to 60 minutes for cold caches.

## Generated files

`lint:codegen-drift` (`.gitlab/ci/lint.yml`, merge requests and protected branches) runs `scripts/ci/check-codegen.sh`: it regenerates the web bindings with `scripts/ci/gen.sh` (the script behind `just gen`) and fails when `git status` reports any change, untracked or deleted file under `web/src/lib/api/gen` or `web/src/lib/protocol/gen`. The log lists the differing files; run `just gen` locally and commit the result. See [api.md](api.md) for what is generated.

The job builds `gw-server`, so it uses the Rust toolchain template with its own cargo target cache key (`codegen`) and pulls the cache only.

## Documentation links

`lint:docs-links` (`.gitlab/ci/lint.yml`) runs `bash scripts/ci/check-docs.sh links` on merge requests that change `docs/**`, a root Markdown file, `web/src/**` or the script itself, and on every `main` and `develop` push and web run. It is offline and needs only bash, git, find, grep and awk, so it runs in the pipeline image. It fails on a relative link or image that does not resolve, an anchor that is not a heading of the target file and a `docs/...` page named in `web/src` that does not exist. A change outside those paths that breaks a docs link (a moved script, say) is caught on the next `develop` push. Reproduce a failure locally with `bash scripts/ci/check-docs.sh`.

`lint:docs-external-links` runs only in scheduled pipelines, may fail without failing the pipeline, and reports external links that no longer answer. It sends a HEAD request per URL and no credentials, so merge request content never triggers requests to third parties. What the check covers and the known documentation gaps are in [docs-coverage.md](docs-coverage.md).

## Rustdoc

`docs:rustdoc` (`.gitlab/ci/docs.yml`, stage `build`, merge requests, `develop` pushes and web runs) runs `cargo doc --workspace --no-deps --locked` with `RUSTDOCFLAGS=-D warnings`, so a broken intra-doc link, an invalid HTML tag in a doc comment or a link from public docs to a private item fails the job. Its artifact `rustdoc` holds `target/doc/` for one week.

- Read it by downloading the artifact from the job page and opening `target/doc/gw_server/index.html` in a browser; the other crates sit beside it. No docs site is published: GitLab Pages availability on this instance is unverified
- Locally: `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --open` writes the same tree to `target/doc/`
- The job extends `.rust-host-toolchain` and only reads the `clippy` target cache that `lint:rust` refreshes on `develop`: documenting needs the same dependency metadata, and no cache entry of its own is added to the runners. The linux image only, so `cfg(windows)` items are not documented
- Merge requests do not run it; run the local command before merging a change that touches doc comments

## Security jobs

Defined in `.gitlab/ci/security.yml`, stage `test`. Details and coverage: [security.md](security.md).

| Job | Runs | Purpose |
|---|---|---|
| `semgrep-sast` | MR, main and develop pushes, web | GitLab SAST template, JSON report artifact `gl-sast-report.json` |
| `secret_detection` | MR, main and develop pushes, web | GitLab Secret Detection template, `gl-secret-detection-report.json` |
| `security:gate` | MR, main and develop pushes, web | `scripts/ci/gate-report.sh`; fails on SAST findings at High or above and on any secret |
| `audit:cargo-deny` | schedule, `main` pushes, release dry run; `develop` pushes with `allow_failure` | `scripts/ci/audit.sh deny`; on the digest-pinned pipeline image; needed by `release:publish` and `dryrun:publish` |
| `audit:osv` | schedule, `main` pushes, release dry run; `develop` pushes with `allow_failure` | `scripts/ci/audit.sh osv`; same image and needs |
| `fuzz:run` | schedule only | `scripts/ci/fuzz.sh run`: every cargo-fuzz target in `fuzz/` for `FUZZ_SECONDS` (120) each on the pinned nightly; a crash does not stop the other targets; the job fails at the end and names the failed targets. The job log holds the libFuzzer summary of each target and, for a failure, the report lines and the last 60 lines; `fuzz/artifacts/` and the whole output (`fuzz/work/logs/<target>.log`) are kept for a week, also after a success |
| `container:config-scan` | MR, main and develop pushes, web | `trivy config packaging/docker`; fails on High or Critical misconfigurations |
| `container:scan` | main and develop pushes, stage `publish` | Trivy on the image `package:docker` pushed, by digest, for `linux/amd64` and `linux/arm64`; fails on High or Critical findings that have a fix |
| `container:rescan` | schedule only | the same scan of `:develop` and every `:latest-v<major>` tag |

Run the audit locally with `bash scripts/ci/audit.sh [deny|osv|all]`.

`fuzz:run` runs on `FUZZ_IMAGE` (`rust:1.100.1-bookworm`, pinned by digest in `ci/image-pins.env`, see Image pinning) and not on the pipeline image: libFuzzer crashes on its first mutation on musl hosts, which the pipeline image is, and `scripts/ci/fuzz.sh` refuses to run there. The job builds with the nightly pinned in `fuzz/rust-toolchain.toml` and a cargo-fuzz version pinned in `scripts/ci/fuzz.sh`, both installed in the job, and uses the address sanitizer. The first build compiles the whole server dependency tree with instrumentation (about 30 to 40 minutes on a shared runner at `opt-level = 1`; there is no cache), which the 90 minute timeout allows for next to 13 targets of `FUZZ_SECONDS` each. Bump the nightly by changing the channel in `fuzz/rust-toolchain.toml` and refreshing `fuzz/Cargo.lock` (`cargo +<nightly> update --manifest-path fuzz/Cargo.toml`). Running and reproducing targets locally: [testing.md](testing.md#fuzzing-and-property-tests). The job runs on every scheduled pipeline, so it follows the schedule of the advisory audit.

### Container scans

The `container:*` jobs run `scripts/ci/container-scan.sh` on `$TRIVY_IMAGE` (Trivy 0.77.0, pinned by digest; POSIX `sh` because the image has no bash). Free has no Container Scanning widget, so the direct Trivy scan is used instead of the `Jobs/Container-Scanning` template: it fails the job and keeps the reports.

- `container:scan` reads `image-digest.txt` from `package:docker` and scans `<registry>/server@sha256:...`, the image that pipeline just built (`:develop` on develop; `:X.Y.Z` and `:latest-vX` on main), never a moving tag. It uses `--ignore-unfixed --severity HIGH,CRITICAL --image-src remote` (no daemon, nothing is pulled to the runner) with the job's registry credentials in `TRIVY_USERNAME` and `TRIVY_PASSWORD`. Artifacts for one week: `container-scan-<arch>.json` and the CycloneDX `container-scan-<arch>.cdx.json`
- The scan runs after the push, so a failing main pipeline means the released image needs a fixed rebuild or a base bump; it does not stop the image push, but `release:publish` needs it, so no release is published with a failing scan. On a main push without `VERSION`, or a develop pipeline that did not push because develop moved on, the job skips
- `container:rescan` lists the repository tags through the registry API with the job token and scans `develop` and each `latest-v<major>`, so a CVE published after the release still fails the daily schedule
- The rescan tries the registry token request and the tag list request three times each, 10 seconds apart (`GW_SCAN_RETRY_PAUSE`). It fails when either stays unreadable and when the repository has no `develop` or `latest-v<major>` tag; it skips only when the registry answers 404 because the repository does not exist. `scripts/ci/tests/container-scan.sh` covers it in `test:ci-script-fixtures`
- Findings that cannot be fixed go in `.trivyignore` at the repository root as `CVE-... exp:YYYY-MM-DD` with a comment saying why; pick an expiry a few months out
- The vulnerability database is downloaded for each run from the public mirrors Trivy defaults to (`mirror.gcr.io/aquasec/trivy-db`, then `ghcr.io/aquasecurity/trivy-db`), so the runners need outbound access to both
- Locally: `docker run --rm -v "$PWD:/repo:ro" -w /repo --entrypoint sh <TRIVY_IMAGE> scripts/ci/container-scan.sh config`

### Adding an ignore with an expiry

- Advisory (cargo-deny): add `{ id = "RUSTSEC-...", reason = "why", expiry = "YYYY-MM-DD" }` to `[advisories] ignore` in `deny.toml`
- Advisory (osv-scanner): add a `[[IgnoredVulns]]` table with `id`, `effectiveUntil` and `reason` to `osv-scanner.toml`
- Pick an expiry no more than a few months out and review the entry when it lapses

## Runner and project hardening

The "hardening" section of `scripts/setup-gitlab-project.sh` verifies the settings below and enforces them when they drift. It reads the project, compares, and sends one `PUT` for project fields plus direct calls to the job token scope API. `--dry-run` prints the intended changes without sending them. A second run reports no changes.

| Setting | Value the script sets | Applied through | Read 2026-12-29 |
| --- | --- | --- | --- |
| `ci_allow_fork_pipelines_to_run_in_parent_project` | `false` | Projects API `PUT` (API-only setting) | `false` |
| `public_jobs` | `false` (job logs and artifacts visible to members only) | Projects API `PUT` | `false` |
| `keep_latest_artifact` | `true` | Projects API `PUT` | `true` |
| Job token allowlist | enforced (`inbound_enabled=true`), allowlist holds only this project, no groups | `PATCH /job_token_scope`, `DELETE` on `allowlist` and `groups_allowlist` | enforced, only this project, no groups |
| Registry cleanup policy | enabled, cadence `1d`, `keep_n` unset, remove older than `1d`, name regex `.*`, keep `develop`, `latest-v<major>` and release version tags | `container_expiration_policy_attributes` on the Projects API `PUT` | **disabled** (`enabled: false`); the other fields match |

The cleanup policy uses RE2 and anchors the pattern itself; `latest` is always kept. While the policy is disabled, no tag is removed. Verify with `GET /projects/:id` (`ci_allow_fork_pipelines_to_run_in_parent_project`, `public_jobs`, `keep_latest_artifact`, `container_expiration_policy`) and `GET /projects/:id/job_token_scope`.

### Manual admin steps

The API script cannot change runner settings. A GitLab admin sets `run_untagged=false` on every runner (Admin > CI/CD > Runners > edit) so a job without tags never lands on the privileged linux or the windows shell runner. Runners are deliberately not protected. Read with the GitLab API on 2026-12-29: the four runners available to the project have `run_untagged` `false` and access level `not_protected`.

Recommended owner action, not enforced here: place the privileged linux runner on a dedicated VM or VLAN, because privileged dind is root-equivalent on the runner host.

### Windows jobs and forks

`.no-fork-mr` in `.gitlab/ci/templates.yml` skips a job for merge requests whose source project is not this project. Windows jobs list it first in `rules`: `rules: [!reference [.no-fork-mr, rules], !reference [.mr-and-protected, rules]]`.

### Variable policy

- Every secret is Protected, Masked and hidden, never echoed, and used only in jobs on protected refs.
- Release secrets (`GW_MINISIGN_SECRET_KEY`, `GW_MINISIGN_PASSWORD`, `GW_RPM_SIGNING_KEY`, `GW_RPM_SIGNING_PASSPHRASE`) are additionally scoped to environment `production`. Only `release:sign-woven-bundle`, `release:sign`, `release:rpm-woven` and `release:rpm-server` declare it, automatically and on `main` pushes only; `scripts/ci/check-environment-scope.sh` (in `lint:ci-config`) fails any other job or template that names it, a variable environment name, a manual or extra rule on those jobs, a reuse of them through `extends`, `!reference` or anchors, and remote or project includes.
- `WT_GITHUB_MIRROR_TOKEN` belongs to environment `github`. Only `mirror:github`, `release:github` and `release:github-backfill` may declare it, each with one fixed rule on protected branches and `action: access`; the same script refuses any other job that declares the environment, names the variable or reuses one of those jobs. Token, rotation and refused pushes: [GitHub mirror](#github-mirror)
- Generated secrets use hex so the value fits the masking charset.
- Read with the GitLab API on 2026-12-29: the project has these five variables and no other, each protected, masked and hidden with "Expand variable reference" off, in the environments above

### Accepted residual risks

The accepted risks rest on the trusted-accounts-only policy plus the compensating controls below.

- MR and release jobs share the same unprotected runners, so a malicious branch job could poison runner caches or the shell runner workspace.
- Protected environments are not available on GitLab Free.
- The signing key is used on a privileged dind linux runner that cannot be changed or split.
- Release jobs share the persistent Windows tool cache (`GW_TOOLS_DIR`) with MR jobs.
- Any pipeline job token in the project can overwrite the `gameweaver-latest` generic package pointer; integrity still holds through signatures and the clients' highest-seen version.

Compensating controls:

- release jobs use digest-pinned images, no caches from unprotected refs and clean workspaces
- signing is main-only and `environment: production`, and a release happens only through a reviewed develop to main merge
- manifests carry a version floor and clients reject older manifests
- a next-key slot and the compromise playbook allow key rotation
- supply-chain checks: cargo-deny sources, bans and build-script rules, review of new `build.rs` and proc-macro dependencies in the MR template, pnpm minimum release age and script allowlist

Offline signing is the stronger option (`temp/backlog.md`, "Offline release signing"). If external contributors are ever accepted, revisit protected runners and runner separation before merging their first MR.

## Build

Defined in `.gitlab/ci/build.yml`, stage `build`. The web bundle is built once and passed to the Linux builds as an artifact because `gw-server` embeds `web/dist`. The release binaries are static musl builds made with `cargo zigbuild`.

| Job | Runs | Notes |
| --- | --- | --- |
| `web:build` | MR, `main` and `develop` pushes, web | `scripts/ci/build-web.sh`: `pnpm install --frozen-lockfile`, `pnpm build`, then checks that `build-id.txt` is valid and its id is in the bundle. Artifact `web/dist/` for 1 day; pnpm cache refreshed on `develop` |
| `build:linux-smoke` | MR that changes a build input (Cargo manifests and lockfile, `build.rs` files, `.cargo/config.toml`, `rust-toolchain.toml`, `keys/`, `ci/tool-versions.env`, `build-linux.sh`, `set-version.sh`, `scripts/lib/common.sh`, the root CI file, `build.yml`, `lint.yml`, `templates.yml`); manual on other MRs | `scripts/ci/build-linux.sh x86_64-unknown-linux-musl --smoke`: the unoptimized `smoke` profile with plain `cargo zigbuild` (no `cargo auditable`), x86_64 only. `needs: [web:build]`. `test:rust` already compiles and links every workspace binary natively for the musl host, so this job adds only the zig toolchain and the script's checks |
| `build:linux` | `develop` pushes, web | `parallel:matrix` over both musl targets, `cargo auditable zigbuild` with the `snapshot` profile. Target cache key `snapshot-<target>`, refreshed on `develop`. Artifact `dist/<target>/` for 1 week |
| `build:linux-release` | `main` pushes, release dry run | Same matrix with the `dist` profile on `$PIPELINE_IMAGE_DIGEST` with `cache: []` and no `after_script`: nothing is read from or saved to a cache, and a new commit does not cancel it |
| `build:windows-tls-smoke` | Schedule; manual on MR and web | Windows runner, `PREFLIGHT_TOOLS: "rust msvc-x64 msvc-arm64 aws-lc-rs"`; `scripts/ci/tls-smoke.ps1` builds both MSVC targets and runs the x64 binary; a matrix over both targets, each with `resource_group: windows-build-$TARGET`; `scripts/ci/tls-smoke.ps1 -Target` builds that target (the x64 one runs) |

`scripts/ci/build-linux.sh <target> [--smoke | --profile <dist|snapshot>]` builds `gw-server`, `gw-woven`, `gw-shim`, `gw-update-helper` and `gw-verify` with `--locked` and leaves them in `dist/<target>/`. Cargo profiles (root `Cargo.toml`):

| Profile | Settings | Used by |
| --- | --- | --- |
| `dist` (default) | `release` (stripped, overflow checks) with thin LTO and 16 codegen units | `build:linux-release` and the `main` and dry-run `build:windows`: every published release |
| `snapshot` | `release` with third-party crates at `opt-level = 3` and the workspace crates at `opt-level = 1`, no LTO, 16 codegen units | `build:linux` and the `develop` `build:windows`: the `gameweaver-dev` snapshots. The target cache keeps the optimized third-party crates, so a warm build compiles only the workspace crates |
| `smoke` | `release` with `opt-level = 0`, no LTO, 16 codegen units; debug assertions stay off, so `web/dist` is still embedded | `build:linux-smoke` (`--smoke`) |

The script also:

- stamps the version first (`scripts/ci/set-version.sh`, see [release-builds.md](release-builds.md#linux-release-builds))
- sets `RUSTFLAGS=--remap-path-prefix=<checkout>=/build` (plus cargo and rustup home), `SOURCE_DATE_EPOCH` from the commit time, `CARGO_INCREMENTAL=0`, `AWS_LC_SYS_USE_SYSTEM=0` and `AWS_LC_SYS_NO_JITTER_ENTROPY=1`
- fails when a binary is not static, when aws-lc was built with jitterentropy objects, or when `web/dist/build-id.txt` is missing
- prints every file's size and SHA-256 and, on an x86_64 runner, checks `gw-server version` against the stamped version and prints `gw-verify keys`

`CARGO_BUILD_JOBS=4` bounds the Linux smoke and snapshot builds on the shared runner and `CARGO_BUILD_JOBS=8` the Linux release builds (thin LTO links are far lighter than fat LTO ones); the Windows builds set no cap. Only x86_64 is validated; the aarch64 build is best effort. The release job's image variable `PIPELINE_IMAGE_DIGEST` is pinned in the root variables (see Image pinning). The Windows smoke build compiles the `tls_smoke` binary from `gw-testkit`, which pins the aws-lc-rs crypto provider, completes an in-process mutual TLS 1.3 handshake, checks that a client without a certificate is rejected and opens a bundled in-memory SQLite database; provider choice and per-runner prerequisites: [ADR 0001](adr/0001-tls-crypto-provider.md). The job sets `AWS_LC_SYS_USE_SYSTEM=0` and `AWS_LC_SYS_PREBUILT_NASM=0` so the x64 assembly is built with NASM. Run locally with `bash scripts/ci/tls-smoke.sh x86_64-unknown-linux-musl` (needs zig and cargo-zigbuild) or `./scripts/ci/tls-smoke.ps1` after the Windows preflight.

## Windows installers

`package:nsis-woven` (end of `.gitlab/ci/build.yml`, stage `package`, `develop` and `main` pushes, `$PIPELINE_IMAGE_DIGEST`) needs both `build:windows` jobs, runs `scripts/ci/tests/package-nsis.sh` and then `scripts/ci/package-nsis.sh woven <version>` with `PREFLIGHT_TOOLS: "makensis git"`. The version is the first line of `dist/windows-version.txt` (what `build:windows` stamped, so a release on `main` and `0.0.0-dev.<commit>` elsewhere); a pre-release builds nothing. The artifact is `dist/packages/gameweaver-woven-<version>-<x86_64|aarch64>-setup.exe` for one week; the server setups come from a job in `package.yml` that has the signed Woven bundle. Details: [windows-packaging.md](windows-packaging.md#nsis-installers), NSIS version: [release-builds.md](release-builds.md#windows-installers-nsis).

## Packaging and signing

Defined in `.gitlab/ci/package.yml`, stage `package`, `develop` and `main` pushes only. The order comes from `needs`; every job is `interruptible: false`, uncached and, except the Windows zips and the validation job, on `$PIPELINE_IMAGE_DIGEST`. On a `main` push without `VERSION` every job here succeeds without output. Files and verification: [release.md](release.md#packaging-signing-and-sbom)

| Job | Runs | Needs | Does |
| --- | --- | --- | --- |
| `package:licenses` | `develop`, `main` | - | `licenses.sh`: `THIRD_PARTY_LICENSES.md` (artifact for one day), an input of every package job below; fails on a license outside the `deny.toml` allow list ([release-builds.md](release-builds.md#third-party-licenses)) |
| `package:woven-linux` | `develop`, `main` | `package:licenses`, Linux builds | Woven tarballs and Woven/helper debs; rpms too on `develop` (unsigned) |
| `release:rpm-woven` | `main`, `production` | Linux builds | GPG-signed Woven and helper rpms (`REQUIRE_SIGNED_RPM=1`) |
| `package:woven-bundle` | `develop`, `main` | every wave 1 job, Linux and Windows builds | `make-woven-bundle.sh` |
| `release:sign-woven-bundle` | `main`, `production` | the bundle | `sign.sh woven-bundle/woven-bundle.json` |
| `dev:sign-woven-bundle` | `develop` with `DEV_SIGNING=1` | the bundle | the same with a throwaway key |
| `package:server-linux` | `develop`, `main` | bundle, signatures (optional), Linux builds | server tarballs and debs (rpms on `develop`) |
| `release:rpm-server` | `main`, `production` | bundle, signature, Linux builds | GPG-signed server rpms |
| `package:server-windows-zip` | `develop`, `main` | bundle, signatures (optional), Windows builds | `package-zip.ps1 -Component server` per target on the windows runner |
| `package:nsis-server` | `develop`, `main` | bundle, signatures (optional), Windows builds | `package-nsis.sh server` |
| `package:docker` | `develop`, `main` | bundle, signatures (optional), Linux builds | `docker-build.sh` against the dind service |
| `release:sbom`, `release:sbom-validate` | `develop`, `main` | x86_64 Linux build | feature assertion, SBOMs, schema check |
| `release:assemble` | `develop`, `main` | every job above | `dist/release/` with `manifest.json`, `manifest-github.json` (not on `develop`) and `SHA256SUMS` (1 month) |
| `release:sign` | `main`, `production` | the assembly only | `sign.sh` on `SHA256SUMS`, `manifest.json` and `manifest-github.json` |
| `dev:sign` | `develop` with `DEV_SIGNING=1` | the assembly | the same with a throwaway key |

- Wave 2 jobs also list `dryrun:sign-woven-bundle` as an optional need for the release dry run; an optional need of a job that is not in the pipeline is ignored (checked with the lint API dry run on `develop` and `main`). On `main` the server jobs set `REQUIRE_SIGNED_BUNDLE=1`
- `RUNNER_GENERATE_ARTIFACTS_METADATA` is set globally in `package.yml`, so every job with artifacts gets a `<artifact name>-metadata.json` provenance statement; `release:assemble` collects the ones it downloads and warns when there are none (the runner version that writes them is unverified)
- `package:docker` uses the `docker:29.10.2-dind` service pinned by digest over TLS (`DOCKER_TLS_CERTDIR=/certs`). The runner must be privileged and share `/certs/client` (`volumes = ["/certs/client"]` in its `config.toml`). The service sets its own `DOCKER_HOST: unix:///var/run/dind.sock`, so its daemon socket stays off `/var/run/docker.sock` and the job works on runners that mount the host socket into every container
- `test:docker-build` (end of `package.yml`, stage `test`, merge requests only) builds the image without pushing, so a change to the image build is proven before merge. It runs only when a merge request changes `scripts/ci/docker-build.sh`, `scripts/lib/package.sh`, `packaging/docker/`, `ci/tool-versions.env`, `ci/image-pins.env` (the dind pin) or `package.yml`; it needs no other job and compiles no Rust. It uses the same dind service, buildx builder, Dockerfile, build context staging and attestations as `package:docker` (`docker-build.sh --no-push` writes an OCI archive instead of pushing), with stand-in `gw-server` files and a stub bundle and license file, because merge requests build no release binaries for both platforms and no bundle. It proves the dind and TLS setup, the builder, both platform builds and the attestations; it does not prove the real binaries, the signed bundle, the registry login, the pushes or the tag rules, which `package:docker` covers on `develop` and `main`.
- Artifact size: the Woven bundle holds every Woven and helper package, and each server package carries it, so the bundle, server and release artifacts exceed GitLab's 100 MB default. Raise the project's maximum artifact size before the first full pipeline (Settings > CI/CD > General pipelines > Maximum artifacts size, or the instance limit as admin)

## Package tests

The `package-tests` section of `.gitlab/ci/package.yml` (stage `test`, merge requests, `main` and `develop` pushes and web runs, never scheduled, interruptible, uncached) runs the behavioral tests of the install and packaging scripts with stand-in binaries. They are the only tests of CA pinning before the enrollment token is sent, of the checker hash comparison and of the package scripts.

| Job | Image | Runs |
| --- | --- | --- |
| `test:install-scripts` | Ubuntu 24.04 (index digest) with `curl` and `openssl` installed | `scripts/ci/test-install-scripts.sh` with `GW_REQUIRE_TLS_CASES=1` |
| `test:ci-script-fixtures` | `$PIPELINE_IMAGE_DIGEST` | `scripts/ci/tests/check-environment-scope.sh`, `scripts/ci/tests/check-spelling.sh`, `scripts/ci/tests/container-scan.sh`, `scripts/ci/tests/fuzz.sh` (log handling of `fuzz.sh run`), `scripts/ci/tests/ci-cache.sh` (incremental pruning), `scripts/ci/tests/update-catalog.mjs` |
| `test:nfpm-keys` | Fedora 44 (index digest) | `test-nfpm-packages.sh keys`: throwaway rpm signing keys, artifact `dist/nfpm-test/keys/` |
| `test:nfpm-build` | `$PIPELINE_IMAGE_DIGEST` | `test-nfpm-packages.sh build`: the deb and rpm packages of three versions, artifact for the two install jobs |
| `test:nfpm-deb` | Ubuntu 24.04 | `test-nfpm-packages.sh deb`: apt install, upgrade, downgrade, remove and purge as root |
| `test:nfpm-rpm` | Fedora 44 | `test-nfpm-packages.sh rpm`: dnf and rpm with signature checks, foreign key refused |
| `test:windows-packaging` (`.gitlab/ci/windows.yml`) | windows runner | `scripts/ci/test-windows-packaging.ps1` with `GW_REQUIRE_TLS_CASES=1` |

- No docker-in-docker: every job is a plain container on the linux runner; the package chain passes files through 1 hour artifacts
- The Ubuntu and Fedora images carry `@sha256:` index digests so `pin-images.sh check` accepts them; refresh a tag and its digest together (`docker buildx imagetools inspect <name:tag>`), they are not in `ci/image-pins.env`
- The Windows job needs openssl (the Git for Windows copy under `%ProgramFiles%\Git\usr\bin` is found); with `GW_REQUIRE_TLS_CASES=1` a runner without it fails the job loudly
- The containers run no systemd, so no automated test covers the scripts' systemd branches, polkit or real rollbacks ([how to verify](security/hardening-report.md#how-to-verify-after-a-change))

## Image pinning

Release-producing jobs, the dind service, the Trivy jobs, the fuzz job, the web UI job and the end-to-end jobs use images pinned by digest (`name:tag@sha256:...`, the tag is for readers). `ci/image-pins.env` is the source with six entries: `PIPELINE_IMAGE_DIGEST` (the pipeline-web release), `DIND_IMAGE`, `TRIVY_IMAGE`, `DISTROLESS_IMAGE` (the server image base), `FUZZ_IMAGE` (the glibc Rust image of `fuzz:run`) and `PLAYWRIGHT_IMAGE` (the browser image of `test:web-ui` and the end-to-end jobs). GitLab resolves `image:` before any script runs, so a dotenv file cannot feed it; `scripts/ci/pin-images.sh` therefore copies the values into the block between the `image-pins` markers of the root `variables:` (a root variable replaces the same name from an included file) and into the `FROM` line of `packaging/docker/Dockerfile.server`.

- `bash scripts/ci/pin-images.sh check` runs in `lint:ci-config` and is offline: entries are well formed, the root block and the Dockerfile equal the env file, and in `package.yml` and `release.yml` every `image:` and service `name:` is a pinned variable or an `@sha256:` literal, and a job that extends `.linux` directly sets its own image (`release:test-scripts` is exempt)
- `bash scripts/ci/pin-images.sh update [--dry-run] [NAME=name:tag ...]` resolves each entry with `docker buildx imagetools inspect` (or `skopeo`; nothing is pulled) and rewrites the three places. Without arguments it refreshes every entry at its current tag; `NAME=name:tag` moves one entry, for example `PIPELINE_IMAGE_DIGEST=registry.gitlab.wobig.tech/public-registry/pipeline-web:1.5.0` after a new pipeline-web release. Commit the result and check that `develop` still builds
- A tag may move (security rebuilds), so the owner refreshes the pins deliberately; a scheduled job that opens the MR is not set up
- MR and develop jobs keep the moving `$PIPELINE_IMAGE` (`:latest`)
- `CYCLONEDX_CLI_IMAGE` (`package.yml`) and the BuildKit and syft images in `docker-build.sh` carry their own digests

## Release preparation

Defined in `.gitlab/ci/release.yml`. `release:prepare` runs in stage `.pre` on `main` pushes only, on `$PIPELINE_IMAGE_DIGEST` with `GIT_DEPTH: 0` and `interruptible: false`, and runs `scripts/ci/release-prepare.sh`. Its artifact (`VERSION`, `RELEASE_NOTES.md`, `CHANGELOG.md`, 1 week) is read by `web:build` and the Linux build jobs through an optional `needs`, so they stamp the release version on `main` and `0.0.0-dev+<commit>` elsewhere. `release:test-scripts` (MR, `main` and `develop` pushes) runs `scripts/ci/tests/release-versioning.sh` on throwaway repositories. Version rules, notes and files: [release.md](release.md#versioning-and-release-notes).

## Publishing

Defined in `.gitlab/ci/release.yml`, stage `publish`. The jobs run on `$PIPELINE_IMAGE_DIGEST`, are `interruptible: false` and uncached. `release:github`, `release:github-backfill` and `mirror:github` ([GitHub mirror](#github-mirror)) declare environment `github` for its [token](#github-token); the others declare no environment and use only the job token. Flow, registry layout, the GitLab settings they need and how to retry: [release.md](release.md#publishing)

| Job | Runs | Needs | Does |
| --- | --- | --- | --- |
| `release:publish` | `main` pushes, `resource_group: release` | `release:prepare`, `release:assemble`, `release:sign` (artifacts), every packaging and signing job and the audits and container scan, and the lint, test and security jobs listed in `.publish-gate` (no artifacts) | `upload-generic.sh release`, `create-tag.sh`, `create-release.sh`, `upload-generic.sh latest` |
| `release:github` | `main` pushes, `resource_group: release` | `release:publish` (no artifacts), `release:prepare`, `release:assemble`, `release:sign` (artifacts) | `copy-image-github.sh` (server image to GHCR), then `publish-github.sh`: the same release on GitHub, public only when complete ([release.md](release.md#github-release)) |
| `release:github-backfill` | web run on `develop` with `GITHUB_BACKFILL_VERSION`, `resource_group: release` | none | `fetch-release.sh`, `copy-image-github.sh`, `publish-github.sh` for a release GitLab already has |
| `release:snapshot` | `develop` pushes | `release:assemble`, `dev:sign` (optional) | `upload-generic.sh release` to `gameweaver-dev` |
| `release:cleanup` | scheduled pipelines | none | `cleanup-snapshots.sh`: snapshots and dry-run uploads older than 7 days, superseded pointer copies |
| `release:test-publish` | MR, `main` and `develop` pushes (stage `test`) | none | `scripts/ci/tests/publish-release.sh` against a stub GitLab and `scripts/ci/tests/github.sh` against a stub GitHub and a stub docker |

The [game catalog project](https://gitlab.wobig.tech/applications/gameweaver-catalog/-/blob/main/docs/pipeline.md) checks its entries with `gw-server` from the public package registry of this project: the newest release and the newest `develop` build. A change to the entry format or the `gw-server catalog` commands shows up in its pipelines

- `needs` ignores stage order, so a job that is not listed does not hold publishing back. `.publish-gate` (hidden job in `release.yml`) lists every lint, test and security job that runs in both a `main` push and the release dry run (`lint:*`, `test:*`, `security:gate`, `container:config-scan`, `release:test-*`); `release:publish` and `dryrun:publish` both take it with `!reference`, so a failing test or SAST finding blocks publishing. A need on a job the pipeline does not contain fails pipeline creation, so a new lint, test or security job with `.mr-and-protected` rules must be added to the list, and merge-request-only or develop-only jobs must not be
- `GW_RELEASE_MANIFEST_URL` and `GW_RELEASE_FALLBACK_MANIFEST_URL` (global variables in `release.yml`) are the `manifest-github.json` of the newest release on GitHub and the `gameweaver-latest` pointer on GitLab. The release builds pass them as `GW_UPDATE_MANIFEST_URL` and, in the `main` rules only, `GW_UPDATE_FALLBACK_MANIFEST_URL`; `release:assemble` checks every `gw-server` for them ([release.md](release.md#latest-pointer)). `GW_DOWNLOAD_BASE`, in the `main` rules of `.package-rules` and `.windows-release-rules`, stamps the install scripts with the GitHub address and the registry as the fallback ([release.md](release.md#two-manifests-and-the-addresses-they-use))
- `release:github` is a job of its own, so a GitHub outage does not hold the GitLab release back. It still fails the pipeline, because update checks that reach GitHub do not see the release before it passed
- The image copy to GHCR (`release:github`, `release:github-backfill`) uses `docker buildx imagetools` and `docker login`, which talk to the registries and no daemon. The jobs therefore have no dind service, and the script points `DOCKER_HOST` at a socket that does not exist, so a runner that mounts its own daemon socket never receives the logins ([release.md](release.md#server-image-on-ghcr))
- `release:cleanup` runs in every scheduled pipeline, so the schedule owner needs the Maintainer role to delete packages
- The tag push does not start a pipeline: GitLab starts none for job token pushes, and `workflow:rules` has no tag rule

## GitHub mirror

https://github.com/rwobig93/Gameweaver is a public, read-only mirror. GitLab stays the source: code reaches GitHub only through `mirror:github` (`.gitlab/ci/release.yml`, region `github`), which runs `scripts/ci/mirror-github.sh` with the library `scripts/lib/github.sh`. The release jobs push `main` and their tag with the same checks ([release.md](release.md#github-release)).

| Topic | Behavior |
| --- | --- |
| Runs | Pushes to `main` and `develop`, and schedules on those branches. It starts at once, and no job needs it: a failure turns the pipeline red but does not hold back a GitLab release |
| Pushes | `main`, `develop` and every `v*` tag, as they are on GitLab when the job starts. Other branches and tags are never pushed, tags are never created by the job and nothing is deleted on GitHub |
| Ahead | When a newer run mirrored a branch first, GitHub is ahead of this job. The job fetches the branch from GitLab again and skips it when GitHub's commit is in it and descends from the job's commit |
| Moved during the push | A push of a branch that fails because another run moved it is judged again: ahead as above succeeds, still behind is pushed once more, diverged fails. Tags get no second try |
| Refuses | A branch that is not a fast-forward, a tag that differs, a `.github/workflows` file in a tree or in the new history, a shallow checkout and a token that expired or may not push. Everything is checked before the first push, and nothing is ever forced |

- `develop` gets no branch pipeline while it has an open merge request, so its mirror waits for the next push or schedule. A release tag is made after `mirror:github` ran in the same pipeline; `release:github` pushes it
- The token never appears in an argument, a URL or the log: `curl` reads it from a private header file and git from a credential helper that answers for GitHub only. git ignores the settings and hooks of the checkout
- `action: access` gives the job the variables of the environment without a deployment. With deployments, GitLab's "Prevent outdated deployment jobs" would fail a release job when a newer pipeline mirrored first
- Print the pushes without a token or a request: `GW_GITHUB_REPOSITORY=rwobig93/Gameweaver bash scripts/ci/mirror-github.sh --dry-run`
- Tests: `bash scripts/ci/tests/github.sh` (stub GitHub and local bare repositories, in `release:test-publish`)

### GitHub token

`WT_GITHUB_MIRROR_TOKEN` is a classic personal access token with the scopes `repo`, `write:packages` and `read:project`. `write:packages` is for the image copy to GHCR ([release.md](release.md#server-image-on-ghcr)).

- Its reach is wider than this project: `repo` gives write access to every repository of the GitHub account. Treat a leak as a leak of the whole account and revoke it first
- It has no `workflow` scope on purpose. A workflow on GitHub would run with access to the mirror, so do not add the scope to get a push through

To replace it, follow [rotate the GitHub token](release.md#rotate-the-github-token).

### Fixing a refused mirror push

| Message | Cause and fix |
| --- | --- |
| `has diverged` | Somebody pushed to GitHub, or a branch was rewritten on GitLab. Bring a wanted commit to GitLab through a merge request, then have the owner reset the branch on GitHub by hand |
| `tags are never moved` | The tag differs from GitLab, for example because GitHub created it for a release. Find out which one is right, then delete the wrong one on GitHub by hand; the next run pushes the GitLab tag |
| `.github/workflows` | Remove the file on GitLab. When a commit in the history changes it, that commit must not reach `main` or `develop` |
| `expired or was revoked`, `may not push` | Rotate the token |

## Release dry run

A web pipeline on `develop` with the variable `RELEASE_DRY_RUN=1` runs the `main` release path without publishing a release. Its jobs, rules, isolation and checks: [release-dry-run.md](release-dry-run.md).
