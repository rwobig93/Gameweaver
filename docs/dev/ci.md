# CI

GitLab CI at gitlab.wobig.tech (Free tier). The root `.gitlab-ci.yml` holds only workflow rules, stages, shared variables and includes; jobs live in `.gitlab/ci/*.yml`, one file per concern. Job scripts call `scripts/ci/*.sh` so the same checks run locally and in CI.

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
| `ci/image-pins.env` | Digest pins of the release job images (see Image pinning) |
| `scripts/ci/linux-preflight.sh` | Presence and version check for tools in the pipeline image |
| `scripts/ci/check-yaml.sh` | `yq` syntax check of the CI YAML (skips when `yq` is absent) |
| `scripts/ci/check-docs.sh` | Offline link, image and anchor check of the Markdown docs, and the external link report (see Documentation links) |
| `scripts/ci/ci-cache.sh` | Keeps the cargo and pnpm caches bounded (see Runner storage) |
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
- `workflow:auto_cancel:on_new_commit: interruptible` cancels running pipelines on a new commit, but only jobs marked `interruptible: true`; release and secret-holding jobs are never cancelled

## Pipeline time budget

Every pipeline that gates a merge or a release - merge request, `develop` push, `main` push and the release dry run - has a budget of 20 minutes wall clock. Checks that take longer and need not gate every change (coverage, fuzzing, the Windows TLS smoke test, re-scans, external links) run in the scheduled pipeline or as manual jobs; the scheduled pipeline has no budget.

Times are measured on the linux docker runners (16 CPUs and 15.5 GB per host, several jobs at once) and the two Windows runners; "est." marks an estimate. The local times come from the pipeline image on a 16 CPU workstation with `CARGO_BUILD_JOBS=4`, where the third-party crates took about twice as long as on the runner.

| Pipeline | Critical path | Wall clock |
| --- | --- | --- |
| Merge request, before | `web:build` (78 s), then `build:linux-smoke` with the `dist` profile on a cold cache (1725 s: third-party crates 5.5 min, `gw-server` with fat LTO 23 min) | 1812 s (pipeline 1489) |
| Merge request | `test:rust`: build 13 to 14 min on a cold cache, doc tests, SQLite run (131 s), PostgreSQL run (79 s). Windows in parallel: `lint:rust-windows` (169 to 194 s), then `test:rust-windows` (515 to 604 s) | 852 s (1486) to 1103 s (1489, beside the smoke build) |
| Merge request, measured | `test:rust` (713 s: build, doc tests, SQLite and PostgreSQL runs); `lint:codegen-drift` (413 s) and the Windows jobs finish well before it | 714 s (pipeline 1566) |
| Merge request that changes a build input | `test:rust` as above, beside `web:build` and `build:linux-smoke` with the `smoke` profile (915 s locally on a cold cache) | est. 15 to 18 min |
| `develop` push, before | Windows (resource group `windows-build`, one job at a time at that time): `build:windows-smoke` (211 to 278 s), `build:windows-arm64-smoke` (242 to 372 s), `build:windows-tls-smoke` (329 s), then `build:windows` x64 and arm64 with fat LTO (est. 25 to 30 min each), then packaging. Linux: `build:linux` with fat LTO (est. 29 min, the profile of the 1725 s smoke build); `test:rust-coverage` 725 to 1100 s | est. over 60 min |
| `develop` push, measured | `web:build` (97 to 221 s), `build:linux` with the `snapshot` profile (998 to 1164 s on a cold cache, 723 s on the one warm cache), `package:woven-linux` (23 to 29 s), `package:woven-bundle` (18 to 23 s), `package:nsis-server` (187 to 214 s, the longest wave 2 job), `release:assemble` (106 s), `release:snapshot` (195 s: 29 s artifact download, 140 s of uploads). The Windows chain (`build:windows` 282 to 444 s, then the Woven zips and `package:nsis-woven`) ends 6 to 11 minutes before the Linux builds | 1834 s (pipeline 1567, the first green run); 1333 s (1561) and 1581 s (1565) failed at `package:docker` |
| `develop` push, expected | The same path with `package:nsis-server` building both setups at once (est. 105 to 115 s); `build:linux` keeps 4 build jobs (998 to 1164 s cold, 723 s warm); wave 2 then ends with `package:nsis-server` or `package:server-linux` (81 s) | est. 27 min on a cold cache, 20 min on a warm one |
| `main` push | `release:prepare` (est. 30 s), `web:build` (about 100 s), then `build:linux-release` x86_64 and aarch64 with thin LTO, 16 codegen units, `CARGO_BUILD_JOBS=8` and no cache (to be measured) beside `build:windows` with thin LTO on a clean workspace (to be measured), then `package:woven-linux`, `package:woven-bundle`, `release:sign-woven-bundle`, wave 2 (est. 2 min), `release:assemble` (106 s), `release:sign` and `release:publish` (est. 3 to 4 min: the release is about 1.5 GB and `release:snapshot` uploads at about 13 MB/s) | to be measured, thin LTO |
| Release dry run | As `main`, with `dryrun:sign-woven-bundle`, `dryrun:sign`, `dryrun:publish` and then `dryrun:verify` (est. 2 to 4 min) | to be measured, thin LTO |
| Schedule | No budget: `test:rust-coverage` (725 to 1100 s), `fuzz:run`, `build:windows-tls-smoke` and the audits and re-scans run side by side | not measured |

How the `develop` times were derived: job start and finish times of pipelines 1561, 1565 and 1567 (`/pipelines/<id>/jobs?include_retried=false`) along the `needs` chains of `.gitlab/ci/*.yml`. In pipeline 1567 the path was `web:build` 9851 (6 to 107 s after the pipeline was created), `build:linux` aarch64 9853 (110 to 1274 s), `package:woven-linux` 9859 (1276 to 1300 s), `package:woven-bundle` 9860 (1301 to 1323 s), `package:nsis-server` 9864 (1324 to 1539 s), `release:assemble` 9868 (1540 to 1647 s) and `release:snapshot` 9870 (1648 to 1844 s); `package:docker` (62 s) ran beside `package:nsis-server` and was not on it. Inside each `build:linux` job, `gw-server` compiles alone for 7.2 to 7.8 minutes, warm or cold, and a cold cache adds 5 to 7 minutes of third-party crates.

Changes made for the budget:

- `build:linux-smoke` runs only when a merge request changes a build input, and with the unoptimised `smoke` profile: `test:rust` already compiles and links every workspace binary natively for the musl host of the pipeline image ([Build](#build))
- `develop` snapshots use the `snapshot` profile instead of `dist`; the release dry run still builds with `dist`, so the release path keeps its rehearsal
- `test:rust-coverage` runs in the scheduled pipeline, and `test:rust` runs both backends on `develop` pushes
- The two Windows targets build in parallel: every Windows job that writes a `target/` subtree uses the resource group `windows-build-<target triple>` (the matrix jobs expand `$TARGET`), so the two separate Windows runners each take one target while two builds of the same target never run at once
- Windows jobs set `core.longPaths` through `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_0` and `GIT_CONFIG_VALUE_0` (`.windows` in `.gitlab/ci/templates.yml`), so the runner's `git clean` can delete the deep paths under `.cache/cargo/registry/src/`; the clean flags keep `.cache/` and `target/` in every job except the `main` and dry-run release jobs
- `build:windows-smoke` and `build:windows-arm64-smoke` no longer run on `develop` pushes, where `build:windows` builds the same binaries for both targets; `build:windows-tls-smoke` runs in the scheduled pipeline (manual on merge requests and web runs), and `test:rust-windows` runs the TLS tests on every pipeline
- `scripts/ci/package-nsis.sh` builds the two architectures' setups at the same time (separate stage directories, logs and outputs, so the files are the same as before). In pipeline 1567 `package:nsis-server` built the x64 setup in 104 s and then the arm64 one in 93 s, on every pipeline that packages
- `build:linux` keeps `CARGO_BUILD_JOBS=4`. A trial with 8 is the next lever after the first release: the snapshot profile has no LTO, and the build ends with `gw-server` compiling alone, whose 16 codegen units get as many threads as the job has build tokens. The jobs peaked at 4356 to 5278 MiB with 4, and both matrix targets can share one runner host, so watch the logged peak and revert on any OOM kill

Remaining gaps, for the owner:

- `develop` stays over budget on a cold cache. Runner caches are local to each host and concurrent slot, so 5 of the 6 `build:linux` jobs in pipelines 1561, 1565 and 1567 started with an empty `target/`; the one warm job took 723 s against 998 to 1164 s. A cache that every slot shares (a host directory mounted as the runner's cache directory, or an S3-compatible cache server in the runner configuration) would let the third-party crates hit on every `develop` build: a runner change
- `gw-server` compiles alone for 7.2 to 7.8 minutes in every Linux build and is the largest step of `test:rust` too; splitting the crate is in the backlog
- `release:snapshot` uploads about 1.5 GB at about 13 MB/s (140 s); every server package carries the 115 MB Woven bundle, and the upload rate is the GitLab server's
- The release pipelines (`main` push and the release dry run) are not measured since `dist` moved to thin LTO; see the owner decision below

Considered and not done:

- Workspace crates at `opt-level = 0` in `snapshot`: larger binaries in every package, and each server package carries the Woven binaries again, so compression, assembly and upload grow
- Third-party crates at `opt-level = 1` in `snapshot`: it helps only cold caches and invalidates every cached snapshot target once, including the Windows `develop` `target/` the runner keeps
- Parallel uploads in `release:snapshot`: `upload-generic.sh` is shared with `release:publish`, and concurrent first uploads to a new version risk two package records
- Dropping the `develop` aarch64 or rpm packages: they are the only `develop` coverage of those packages
- More than 8 build jobs for `build:linux-release`: both targets can share one 15.5 GB host

The single-threaded fat-LTO step of `gw-server` alone took 23 minutes (pipeline 1489), and the `gw-server` crate is the largest single compile step of every Rust job. Owner decision (2026-12-22, confirmed 2026-12-23 for v0.1.0): release builds use the `dist` profile with thin LTO and 16 codegen units, and `CARGO_BUILD_JOBS=8` on `build:linux-release` (8 is the conservative end of the owner's 8 to 16 range because both targets can share one host). An earlier local measurement of thin LTO with 16 codegen units (2454 s against 1725 s with fat LTO on the runner) did not show a gain; the runner measurement of the new setting is pending. Building the two Windows targets in parallel halves the Windows chain; nothing caps cargo jobs on the Windows builds, so they use every CPU of their VM. Splitting the `gw-server` crate is in the backlog.

Not run on every pipeline:

| Job | Runs | Why |
| --- | --- | --- |
| `test:rust-coverage` | Schedule | A second, instrumented build (725 to 1100 s) |
| `fuzz:run` | Schedule | 13 targets of 120 s each, plus a nightly build |
| `build:windows-tls-smoke` | Schedule; manual on MR and web | Builds aws-lc for both Windows targets; `build:windows` and `test:rust-windows` cover the build and the handshake on `develop` |
| `build:windows-arm64-smoke` | Manual on MR | `build:windows` builds arm64 on `develop` |
| `build:linux-smoke` | MR that changes a build input; manual on other MRs | See above |
| `lint:docs-external-links`, `container:rescan`, `release:cleanup`, `maintenance:windows-sweep` | Schedule | Third-party requests, re-scans of published images and housekeeping |
| `audit:cargo-deny`, `audit:osv` | Schedule, `main` push, release dry run; a warning on `develop` | Advisories change without a commit |

## Global variables

| Variable | Value | Purpose |
| --- | --- | --- |
| `CARGO_INCREMENTAL` | `0` | No incremental builds in CI |
| `CARGO_TERM_COLOR` | `always` | Coloured logs |
| `CARGO_NET_RETRY` | `5` | Retry registry fetches |
| `CARGO_HOME` | `$CI_PROJECT_DIR/.cache/cargo` | Project-local registry so it can be cached; installed cargo tools stay on `PATH` from the image |
| `PNPM_STORE_DIR`, `pnpm_config_store_dir` | `$CI_PROJECT_DIR/.cache/pnpm` | Project-local pnpm store so it can be cached |
| `GIT_DEPTH` | `20` | Shallow clones; jobs that need history (versioning, commit lint) fetch more |
| `PIPELINE_IMAGE` | `registry.gitlab.wobig.tech/public-registry/pipeline-web:latest` | Build image for MR and develop jobs |
| `PIPELINE_IMAGE_DIGEST`, `DIND_IMAGE`, `TRIVY_IMAGE` | `name:tag@sha256:...` | Digest pins for release jobs, the dind service and the Trivy scans; generated from `ci/image-pins.env` (see Image pinning) |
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

## Preflight

`scripts/ci/linux-preflight.sh <tool>...` checks each tool with `command -v` and a version probe, with no downloads and in well under a second.

- Missing tool: fails and names the tool and `$PIPELINE_IMAGE`
- Version mismatch: warns on merge request and `develop` pipelines, fails on the `main` pipeline (override with `GW_PREFLIGHT_STRICT=1` or `0`)
- Minimum version: `makensis` below `NSIS_MIN_VERSION` (`ci/tool-versions.env`, 3.11) or with an unreadable version fails on every pipeline, whatever `GW_PREFLIGHT_STRICT` says; older NSIS creates its plugins temp dir under `%WINDIR%\Temp`, where a local user can win a race against an elevated installer (CVE-2025-43715). `scripts/ci/tests/package-nsis.sh` checks it with a fake `makensis` reporting 3.10
- Pins: `ci/tool-versions.env`, `rust-toolchain.toml`, `.node-version` (major only) and the `packageManager` field in `web/package.json`
- The cargo tool pins in `ci/tool-versions.env` must equal those in `scripts/setup-dev.sh`

Run it locally to see what a machine has, for example `bash scripts/ci/linux-preflight.sh rust cargo-nextest`.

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

The "merge checks" section sets `only_allow_merge_if_pipeline_succeeds` and `only_allow_merge_if_all_discussions_are_resolved` to true and verifies `merge_method` is `ff` and `squash_option` is `never`. A second run reports no changes.

Run record: not yet run.

## Rust toolchain on linux jobs

The pipeline image ships rustup with a different stable release than `rust-toolchain.toml` pins, and the file lists four cross targets. Linux Rust jobs extend `.rust-host-toolchain` (in `lint.yml`), which exports `RUSTUP_TOOLCHAIN` to the pinned channel and runs `rustup toolchain install` for the host target and the components in `RUST_COMPONENTS` only. This avoids downloading the cross targets on every job and is a no-op once the image ships the pinned release. Build jobs that need a cross target run `rustup target add` themselves.

Cache policy: merge request, `main` and web jobs pull only; on `develop` pushes `lint:rust` (key `clippy`), `lint:codegen-drift` (key `codegen`), `test:rust` (key `test`), `build:linux` (keys `snapshot-<target>`) and `lint:web` (pnpm) refresh their cache with `pull-push`, and the scheduled `test:rust-coverage` refreshes key `coverage`. Every job of the `.rust-host-toolchain` template also runs `ci-cache.sh cargo-prepare` after the preflight (see Runner storage).

## Rust test jobs

The Linux test binaries compile once per pipeline: `test:rust` (`.gitlab/ci/test.yml`) builds them and runs every Linux test phase from that build through `scripts/ci/test-rust.sh pipeline` (see [testing.md](testing.md#pipeline-jobs)).

| Job | Runs | Does |
| --- | --- | --- |
| `test:rust` | MR, `main` and `develop` pushes, web | One build, then the doc tests and one nextest run per backend in `GW_TEST_BACKENDS`: `sqlite postgres` on MRs targeting `develop` and on `develop` pushes, `sqlite` elsewhere |
| `test:rust-coverage` | Schedule only | `test-rust.sh coverage`: instrumented build and SQLite run with the `ci` profile (JUnit, Cobertura) |

Behaviour:

- The doc tests, the SQLite run and the PostgreSQL run all execute even when an earlier one fails; the job prints a summary line per step and fails at the end. A failed build stops the job
- The SQLite run unsets `GW_TEST_PG_URL`; the PostgreSQL run sets `GW_TEST_SKIP_SQLITE=1` against the job's PostgreSQL service (durability off, `max_connections=300`), so each dual-backend test body runs once per backend across the two runs
- Each run keeps its own JUnit report, `target/nextest/ci/junit-sqlite.xml` and `junit-postgres.xml`; the PostgreSQL report's suite and class names start with `postgres/` so the merge request test widget keeps both. Both runs use the `ci` profile (one retry) and list every test that passed only on a retry
- Before the SQLite run the job runs `sync` and logs `disk ...` lines (dirty and writeback pages, in-flight I/Os and busy milliseconds per disk), then repeats the sample every 5 s during the run. In pipeline 1550 no test finished on any slot for about 34 s right after a cold build (`Sqlx(PoolTimedOut)` opening a SQLite file, a 408), while the PostgreSQL run was fine; it did not recur in pipelines 1560 to 1567 (SQLite run 56 to 94 s), so fsync pressure from the build's dirty pages is the working cause, not a proven one. The run also puts `TMPDIR`, where the tests create their databases, on `/dev/shm` when that has at least 1 GiB free (not the 64 MiB container default), which removes the fsyncs. If a stall recurs, the `disk` lines in the job log show whether the disk was busy
- Merge requests into `main`, `main` pushes and web runs skip the PostgreSQL run: `main` only receives `develop`, which already passed it
- Coverage cannot reuse the `test:rust` build because `cargo llvm-cov` needs instrumented binaries. That second build (725 to 1100 s on `develop` in pipelines 1410 to 1418) runs in the scheduled pipeline only, so `develop` pushes compile the tests once ([Pipeline time budget](#pipeline-time-budget))
- Filters in CI and docs use packages and nextest filtersets (`GW_TEST_PACKAGES`, `GW_NEXTEST_FILTER`, for example `package(gw-server) and test(/^servers_api::/)`), never per-file `--test` names, because each crate's integration tests build into one test binary

Every job keeps `needs: []`. The merge request critical path is `test:rust`: the build (13 to 14 minutes on a cold cache with 4 build jobs in pipelines 1417 and 1418, expected lower with `CARGO_BUILD_JOBS=8` and one integration test binary per crate), the doc tests (about 15 s), the SQLite run (about 50 s) and the PostgreSQL run (423 s in pipeline 1417, before the template database harness). Before, `test:rust` and `test:rust-postgres` each compiled the same ~360 crates in parallel, and `test:rust-postgres` set the critical path at about 22 minutes.

Reproduce locally with `just ci-ready --full --postgres`, a one-off check (see [testing.md](testing.md#check-readiness-before-pushing)), or on a host with `GW_TEST_PG_URL` set and `bash scripts/ci/test-rust.sh pipeline`.

### Cargo cache hits

Findings from pipelines 1415 to 1418:

- The runners have no shared cache server ("No URL provided"), so caches are local to the runner host and to the docker executor's concurrent slot (`runner-<id>-project-111-concurrent-<n>`). A job only finds a cache written by an earlier job on the same host and slot; most Rust jobs missed both the registry and the target cache.
- A hit can be stale. `test:rust-postgres` in pipeline 1418 extracted the slot's `cargo-target-test-develop` cache, last written two days earlier before `.rust-test-memory` set `CARGO_PROFILE_*_DEBUG=0`. The profile is part of every unit's fingerprint and file name hash, so all ~360 crates rebuilt. `ci-cache.sh cargo-prepare` now starts such a target clean on the saving job instead of carrying both generations (see Runner storage).
- Merge request pipelines started by a Maintainer or Owner read the `-protected` cache entries that `develop` writes (the project keeps protected and unprotected caches separate); pipelines started by a Developer read `-non_protected` entries, which nothing writes.
- Real reuse needs a cache shared across slots and hosts: a distributed cache for the runners (`[runners.cache]` with an S3-compatible store such as MinIO and `Shared = true`). With it, the `test` cache that `test:rust` writes on `develop` reaches every merge request, and its compile drops to the workspace crates.

To see why cargo rebuilt, run a pipeline with the variable `CI_CARGO_FINGERPRINT_LOG=1` (Build > Pipelines > Run pipeline). `test-rust.sh` then sets `CARGO_LOG` for cargo's fingerprint module during the build and afterwards prints the number of rebuilt units and their first 40 reasons instead of the whole log. Units "without a usable fingerprint" were not in the restored target (a cache miss or a changed profile, toolchain or flags); "dirty" units name the changed input. Workspace crates are always dirty in CI: a fresh checkout gives every source file a newer mtime than the cached outputs.

## Runner storage

The runners keep caches on local docker volumes and GitLab never deletes a cache entry, so the pipeline is built not to add entries over time.

Cache keys are stable, without a lockfile hash, ref or commit, so each save replaces the previous entry on that runner slot:

| Key | Contents | Written by (`develop` pushes only) | Expected size |
| --- | --- | --- | --- |
| `cargo-registry` | `.cache/cargo/registry/index`, `registry/cache` (the `.crate` files `Cargo.lock` lists), `git/db` | every saving Rust job | Estimate 0.1 to 0.3 GB (76 MB for the gw-db dependency graph alone, 2026-12-20); extracted sources, about four times that, are not saved |
| `cargo-target-<kind>` | `target/` of `clippy`, `codegen`, `test`, `coverage`, `snapshot-<target>` | the job of that kind (`coverage`: the scheduled pipeline; `smoke-<target>`, read by `build:linux-smoke`, is never written) | Estimate 1 to 2 GB per kind, third-party crates only (0.6 GB for the gw-db dependency graph alone); the workspace outputs it drops were about 2.2 GB of test binaries in `test` |
| `pnpm-store` | `.cache/pnpm` | `lint:web` | the packages `web/pnpm-lock.yaml` uses |

GitLab appends `-protected` or `-non_protected` to each key and stores it per runner and concurrent slot, so the most a runner holds is one entry per key, protection suffix and slot.

Each job log prints the restored sizes (`cargo cache restored: ...`) and, on saving jobs, the sizes before and after pruning (`cargo cache saved: target A -> B, registry C -> D`), so the estimates can be replaced with measured values.

Bounding each entry (`scripts/ci/ci-cache.sh`, only on jobs that save):

- `cargo-prepare` (before the build) starts `target/` clean when the stamp `target/.gw-cache-stamp` shows another toolchain (`rustc -vV`), other profile or flag variables (`CARGO_PROFILE_*`, `RUSTFLAGS` and similar; not `CARGO_BUILD_JOBS`) or a generation older than 14 days (`GW_CACHE_MAX_AGE_DAYS`). The age limit bounds artifacts of dependency versions `Cargo.lock` no longer uses; a clean start costs one cold build on that `develop` job
- `cargo-prune` (`after_script`, before the save) drops everything each pipeline rebuilds anyway: the workspace crates' libraries, test binaries, binaries, build script runs and fingerprints (each workspace package's unit directory `build/<package>/` in every profile directory, so test binary names do not matter; the older `deps/` layout is handled through dep-info files), `incremental/`, `examples/`, `target/tmp`, coverage `*.profraw` files and extracted registry sources (`registry/src`, `git/checkouts`), plus `.crate` files `Cargo.lock` no longer lists. It keeps `target/nextest` and `target/coverage` because artifacts upload after the cache is saved
- `pnpm-prune` runs `pnpm store prune`, which removes packages no installed project references

Artifacts hold only reports (JUnit, Cobertura) and expire after one week; no job passes build outputs between jobs.

Windows jobs use no `cache:`. The shell executor keeps one checkout per runner slot, `target/` and `.cache/` survive between jobs (`GIT_CLEAN_FLAGS`), files are overwritten in place, and the daily scheduled `maintenance:windows-sweep` removes `target/` subtrees older than 14 days and unreferenced tool versions. Cargo's automatic cache cleaning removes registry files there that no build has used for one to three months.

### Owner checks on the runner hosts

These are runner-side tasks the pipeline cannot do. Schedule them on every linux runner host (docker executor):

1. Once, after this change: remove the cache entries under the old key names (`cargo-registry-<hash>`, `cargo-target-*-develop`, `cargo-target-*-<branch>`, `pnpm-store-<hash>`). They sit in the runner's cache volumes (`docker volume ls --filter name=runner-`, under `<volume>/_data/applications/gameweaver/<key>/cache.zip`) and are never read again. Deleting the cache volumes with the weekly step below removes them too; the next `develop` pipeline rebuilds the caches
2. Weekly (cron): `/usr/share/gitlab-runner/clear-docker-cache` (default `prune-volumes`: unused runner containers and volumes). It also removes the cache volumes of idle slots, including those of removed projects, so the next `develop` pipeline starts those caches cold. Run `clear-docker-cache space` first to see what it reclaims
3. Weekly (cron): `docker image prune -f` for dangling images, such as the previous `pipeline-web:latest` after the tag moved
4. Monthly: check `docker system df` and the size of each `runner-*-cache-*` volume against the expected sizes above; a volume that keeps growing points at a cache key or path that changed

The Windows runner needs no extra schedule beyond the `maintenance:windows-sweep` pipeline schedule; check the free space of the runner's builds directory monthly.

## Rust test memory

`just ci-ready --full` reproduces these limits locally as a one-off; the default `just ci-ready` is the fast pre-push check and runs without them (warm: 107 s for a small one-crate change, 225 s for a web-only change, 8 s without changes; a `gw-server` change exceeds 20 minutes even with warm dependencies; see [testing.md](testing.md#check-readiness-before-pushing)). It keeps one cargo target volume per toolchain, `gw-ci-ready-target-<channel>`, shared by every branch and worktree, prints `cargo cache: cold` with a hint when that volume has not yet seen a passing Rust run and ends with `ci-ready PASS (<s>s, cargo cache cold|warm)`.

The compiling Rust test jobs, `test:rust` and `test:rust-coverage`, extend `.rust-test-memory` (`.gitlab/ci/test.yml`): `CARGO_BUILD_JOBS=4`, `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`. The linux runner runs several jobs at once on shared memory; a cold-cache develop pipeline had rustc and `ld` OOM-killed (SIGKILL) and the coverage job thrash until its timeout. The linux preflight logs `MemTotal`, `MemAvailable`, the cgroup limit and the CPU count, so check a job log before changing the cap. The pipeline run of `test-rust.sh` ends with an `[info]` line giving the job cgroup's peak memory in MiB. `test:rust` alone trials `CARGO_BUILD_JOBS=8`: compare its peak memory with the other jobs' and revert to 4 if it nears the runner limit or any job is OOM-killed. The template sets a 45 minute timeout and `test:rust-coverage` raises it to 60 minutes for cold caches.

## Generated files

`lint:codegen-drift` (`.gitlab/ci/lint.yml`, merge requests and protected branches) runs `scripts/ci/check-codegen.sh`: it regenerates the web bindings with `scripts/ci/gen.sh` (the script behind `just gen`) and fails when `git status` reports any change, untracked or deleted file under `web/src/lib/api/gen` or `web/src/lib/protocol/gen`. The log lists the differing files; run `just gen` locally and commit the result. See [api.md](api.md) for what is generated.

The job builds `gw-server`, so it uses the Rust toolchain template with its own cargo target cache key (`codegen`) and pulls the cache only.

## Documentation links

`lint:docs-links` (`.gitlab/ci/lint.yml`) runs `bash scripts/ci/check-docs.sh links` on merge requests that change `docs/**`, a root Markdown file, `web/src/**` or the script itself, and on every `main` and `develop` push and web run. It is offline and needs only bash, git, find, grep and awk, so it runs in the pipeline image. It fails on a relative link or image that does not resolve, an anchor that is not a heading of the target file and a `docs/...` page named in `web/src` that does not exist. A change outside those paths that breaks a docs link (a moved script, say) is caught on the next `develop` push. Reproduce a failure locally with `bash scripts/ci/check-docs.sh`.

`lint:docs-external-links` runs only in scheduled pipelines, may fail without failing the pipeline, and reports external links that no longer answer. It sends a HEAD request per URL and no credentials, so merge request content never triggers requests to third parties. What the check covers and the known documentation gaps are in [docs-coverage.md](docs-coverage.md).

## Rustdoc

`docs:rustdoc` (`.gitlab/ci/docs.yml`, stage `build`, `develop` pushes and web runs) runs `cargo doc --workspace --no-deps --locked` with `RUSTDOCFLAGS=-D warnings`, so a broken intra-doc link, an invalid HTML tag in a doc comment or a link from public docs to a private item fails the job. Its artifact `rustdoc` holds `target/doc/` for one week.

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
| `fuzz:run` | schedule only | `scripts/ci/fuzz.sh run`: every cargo-fuzz target in `fuzz/` for `FUZZ_SECONDS` (120) each on the pinned nightly; a crash fails the job and keeps `fuzz/artifacts/` for a week |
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
- Findings that cannot be fixed go in `.trivyignore` at the repository root as `CVE-... exp:YYYY-MM-DD` with a comment saying why; pick an expiry a few months out
- The vulnerability database is downloaded for each run from the public mirrors Trivy defaults to (`mirror.gcr.io/aquasec/trivy-db`, then `ghcr.io/aquasecurity/trivy-db`), so the runners need outbound access to both
- Locally: `docker run --rm -v "$PWD:/repo:ro" -w /repo --entrypoint sh <TRIVY_IMAGE> scripts/ci/container-scan.sh config`

### Adding an ignore with an expiry

- Advisory (cargo-deny): add `{ id = "RUSTSEC-...", reason = "why", expiry = "YYYY-MM-DD" }` to `[advisories] ignore` in `deny.toml`
- Advisory (osv-scanner): add a `[[IgnoredVulns]]` table with `id`, `effectiveUntil` and `reason` to `osv-scanner.toml`
- Pick an expiry no more than a few months out and review the entry when it lapses

## Runner and project hardening

The "hardening" section of `scripts/setup-gitlab-project.sh` verifies the settings below and enforces them when they drift. It reads the project, compares, and sends one `PUT` for project fields plus direct calls to the job token scope API. `--dry-run` prints the intended changes without sending them. A second run reports no changes.

| Setting | Value | Applied through |
| --- | --- | --- |
| `ci_allow_fork_pipelines_to_run_in_parent_project` | `false` | Projects API `PUT` (API-only setting); applied 2026-12-17 |
| `public_jobs` | `false` (job logs and artifacts visible to members only) | Projects API `PUT`; applied 2026-12-17 |
| `keep_latest_artifact` | `true` | Projects API `PUT`; pending first script run |
| Job token allowlist | enforced (`inbound_enabled=true`), allowlist holds only this project, no groups | `PATCH /job_token_scope`, `DELETE` on `allowlist` and `groups_allowlist`; pending first script run |
| Registry cleanup policy | enabled, cadence `1d`, keep 10 tags, remove older than `14d`, keep tags matching `^(v\d+\.\d+\.\d+\|latest\|develop\|main\|buildcache)$` | `container_expiration_policy_attributes` on the Projects API `PUT`; pending first script run |

The cleanup policy uses RE2 and anchors the pattern itself; `latest` is always kept. Verify with `GET /projects/:id`: `ci_allow_fork_pipelines_to_run_in_parent_project`, `public_jobs`, `keep_latest_artifact` and `container_expiration_policy` show the values above, and `GET /projects/:id/job_token_scope` shows `inbound_enabled: true`.

Run record: not yet run. The owner runs the script and records the date and outcome here.

### Manual admin steps

The API script cannot change runner settings. A GitLab admin sets `run_untagged=false` on every runner (Admin > CI/CD > Runners > edit) so a job without tags never lands on the privileged linux or the windows shell runner. Runners are deliberately not protected.

Recommended owner action, not enforced here: place the privileged linux runner on a dedicated VM or VLAN, because privileged dind is root-equivalent on the runner host.

### Windows jobs and forks

`.no-fork-mr` in `.gitlab/ci/templates.yml` skips a job for merge requests whose source project is not this project. Windows jobs list it first in `rules`: `rules: [!reference [.no-fork-mr, rules], !reference [.mr-and-protected, rules]]`.

### Variable policy

- Every secret is Protected, Masked and hidden, never echoed, and used only in jobs on protected refs.
- Release secrets (`GW_MINISIGN_SECRET_KEY`, `GW_MINISIGN_PASSWORD`, `GW_RPM_SIGNING_KEY`, `GW_RPM_SIGNING_PASSPHRASE`) are additionally scoped to environment `production`. Only `release:sign-woven-bundle`, `release:sign`, `release:rpm-woven` and `release:rpm-server` declare it, automatically and on `main` pushes only; `scripts/ci/check-environment-scope.sh` (in `lint:ci-config`) fails any other job or template that names it, a variable environment name, a manual or extra rule on those jobs, a reuse of them through `extends`, `!reference` or anchors, and remote or project includes.
- `WT_GITHUB_MIRROR_TOKEN` belongs to environment `github`. Only `mirror:github`, `release:github` and `release:github-backfill` may declare it, each with one fixed rule on protected branches and `action: access`; the same script refuses any other job that declares the environment, names the variable or reuses one of those jobs. Token, rotation and refused pushes: [GitHub mirror](#github-mirror)
- Generated secrets use hex so the value fits the masking charset.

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
| `build:linux-smoke` | MR that changes a build input (Cargo manifests and lockfile, `build.rs` files, `.cargo/config.toml`, `rust-toolchain.toml`, `keys/`, `ci/tool-versions.env`, `build-linux.sh`, `set-version.sh`, `scripts/lib/common.sh`, the root CI file, `build.yml`, `lint.yml`, `templates.yml`); manual on other MRs | `scripts/ci/build-linux.sh x86_64-unknown-linux-musl --smoke`: the unoptimised `smoke` profile with plain `cargo zigbuild` (no `cargo auditable`), x86_64 only. `needs: [web:build]`. `test:rust` already compiles and links every workspace binary natively for the musl host, so this job adds only the zig toolchain and the script's checks |
| `build:linux` | `develop` pushes, web | `parallel:matrix` over both musl targets, `cargo auditable zigbuild` with the `snapshot` profile. Target cache key `snapshot-<target>`, refreshed on `develop`. Artifact `dist/<target>/` for 1 week |
| `build:linux-release` | `main` pushes, release dry run | Same matrix with the `dist` profile on `$PIPELINE_IMAGE_DIGEST` with `cache: []` and no `after_script`: nothing is read from or saved to a cache, and a new commit does not cancel it |
| `build:windows-tls-smoke` | Schedule; manual on MR and web | Windows runner, `PREFLIGHT_TOOLS: "rust msvc-x64 msvc-arm64 aws-lc-rs"`; `scripts/ci/tls-smoke.ps1` builds both MSVC targets and runs the x64 binary; a matrix over both targets, each with `resource_group: windows-build-$TARGET`; `scripts/ci/tls-smoke.ps1 -Target` builds that target (the x64 one runs) |

`scripts/ci/build-linux.sh <target> [--smoke | --profile <dist|snapshot>]` builds `gw-server`, `gw-woven`, `gw-shim`, `gw-update-helper` and `gw-verify` with `--locked` and leaves them in `dist/<target>/`. Cargo profiles (root `Cargo.toml`):

| Profile | Settings | Used by |
| --- | --- | --- |
| `dist` (default) | `release` (stripped, overflow checks) with thin LTO and 16 codegen units | `build:linux-release` and the `main` and dry-run `build:windows`: every published release |
| `snapshot` | `release` with third-party crates at `opt-level = 3` and the workspace crates at `opt-level = 1`, no LTO, 16 codegen units | `build:linux` and the `develop` `build:windows`: the `gameweaver-dev` snapshots. The target cache keeps the optimised third-party crates, so a warm build compiles only the workspace crates |
| `smoke` | `release` with `opt-level = 0`, no LTO, 16 codegen units; debug assertions stay off, so `web/dist` is still embedded | `build:linux-smoke` (`--smoke`) |

The script also:

- stamps the version first (`scripts/ci/set-version.sh`, see [release.md](release.md#linux-release-builds))
- sets `RUSTFLAGS=--remap-path-prefix=<checkout>=/build` (plus cargo and rustup home), `SOURCE_DATE_EPOCH` from the commit time, `CARGO_INCREMENTAL=0`, `AWS_LC_SYS_USE_SYSTEM=0` and `AWS_LC_SYS_NO_JITTER_ENTROPY=1`
- fails when a binary is not static, when aws-lc was built with jitterentropy objects, or when `web/dist/build-id.txt` is missing
- prints every file's size and SHA-256 and, on an x86_64 runner, checks `gw-server version` against the stamped version and prints `gw-verify keys`

`CARGO_BUILD_JOBS=4` bounds the Linux smoke and snapshot builds on the shared runner and `CARGO_BUILD_JOBS=8` the Linux release builds (thin LTO links are far lighter than fat LTO ones); the Windows builds set no cap. Only x86_64 is validated; the aarch64 build is best effort. The release job's image variable `PIPELINE_IMAGE_DIGEST` is pinned in the root variables (see Image pinning). The Windows smoke build compiles the `tls_smoke` binary from `gw-testkit`, which pins the aws-lc-rs crypto provider, completes an in-process mutual TLS 1.3 handshake, checks that a client without a certificate is rejected and opens a bundled in-memory SQLite database; provider choice and per-runner prerequisites: [ADR 0001](adr/0001-tls-crypto-provider.md). The job sets `AWS_LC_SYS_USE_SYSTEM=0` and `AWS_LC_SYS_PREBUILT_NASM=0` so the x64 assembly is built with NASM. Run locally with `bash scripts/ci/tls-smoke.sh x86_64-unknown-linux-musl` (needs zig and cargo-zigbuild) or `./scripts/ci/tls-smoke.ps1` after the Windows preflight.

## Windows installers

`package:nsis-woven` (end of `.gitlab/ci/build.yml`, stage `package`, `develop` and `main` pushes, `$PIPELINE_IMAGE_DIGEST`) needs both `build:windows` jobs, runs `scripts/ci/tests/package-nsis.sh` and then `scripts/ci/package-nsis.sh woven <version>` with `PREFLIGHT_TOOLS: "makensis git"`. The version is the first line of `dist/windows-version.txt` (what `build:windows` stamped, so a release on `main` and `0.0.0-dev.<commit>` elsewhere); a pre-release builds nothing. The artifact is `dist/packages/gameweaver-woven-<version>-<x86_64|aarch64>-setup.exe` for one week; the server setups come from a job in `package.yml` that has the signed Woven bundle. Details: [windows-packaging.md](windows-packaging.md#nsis-installers), NSIS version: [release.md](release.md#windows-installers-nsis).

## Packaging and signing

Defined in `.gitlab/ci/package.yml`, stage `package`, `develop` and `main` pushes only. The order comes from `needs`; every job is `interruptible: false`, uncached and, except the Windows zips and the validation job, on `$PIPELINE_IMAGE_DIGEST`. On a `main` push without `VERSION` every job here succeeds without output. Files and verification: [release.md](release.md#packaging-signing-and-sbom)

| Job | Runs | Needs | Does |
| --- | --- | --- | --- |
| `package:licenses` | `develop`, `main` | - | `licenses.sh`: `THIRD_PARTY_LICENSES.md` (artifact for one day), an input of every package job below; fails on a licence outside the `deny.toml` allow list ([release.md](release.md#third-party-licences)) |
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
- `package:docker` uses the `docker:29.5.2-dind` service pinned by digest over TLS (`DOCKER_TLS_CERTDIR=/certs`). The runner must be privileged and share `/certs/client` (`volumes = ["/certs/client"]` in its `config.toml`). The service sets its own `DOCKER_HOST: unix:///var/run/dind.sock`, so its daemon socket stays off `/var/run/docker.sock` and the job works on runners that mount the host socket into every container
- `test:docker-build` (end of `package.yml`, stage `test`, merge requests only) builds the image without pushing, so a change to the image build is proven before merge. It runs only when a merge request changes `scripts/ci/docker-build.sh`, `scripts/lib/package.sh`, `packaging/docker/`, `ci/tool-versions.env`, `ci/image-pins.env` (the dind pin) or `package.yml`; it needs no other job and compiles no Rust. It uses the same dind service, buildx builder, Dockerfile, build context staging and attestations as `package:docker` (`docker-build.sh --no-push` writes an OCI archive instead of pushing), with stand-in `gw-server` files and a stub bundle and licence file, because merge requests build no release binaries for both platforms and no bundle. It proves the dind and TLS setup, the builder, both platform builds and the attestations; it does not prove the real binaries, the signed bundle, the registry login, the pushes or the tag rules, which `package:docker` covers on `develop` and `main`.
- Artifact size: the Woven bundle holds every Woven and helper package, and each server package carries it, so the bundle, server and release artifacts exceed GitLab's 100 MB default. Raise the project's maximum artifact size before the first full pipeline (Settings > CI/CD > General pipelines > Maximum artifacts size, or the instance limit as admin)

## Package tests

The `package-tests` section of `.gitlab/ci/package.yml` (stage `test`, merge requests, `main` and `develop` pushes and web runs, never scheduled, interruptible, uncached) runs the behavioural tests of the install and packaging scripts with stand-in binaries. They are the only tests of CA pinning before the enrollment token is sent, of the checker hash comparison and of the package scripts.

| Job | Image | Runs |
| --- | --- | --- |
| `test:install-scripts` | Ubuntu 24.04 (index digest) with `curl` and `openssl` installed | `scripts/ci/test-install-scripts.sh` with `GW_REQUIRE_TLS_CASES=1` |
| `test:ci-script-fixtures` | `$PIPELINE_IMAGE_DIGEST` | `scripts/ci/tests/check-environment-scope.sh` |
| `test:nfpm-keys` | Fedora 44 (index digest) | `test-nfpm-packages.sh keys`: throwaway rpm signing keys, artifact `dist/nfpm-test/keys/` |
| `test:nfpm-build` | `$PIPELINE_IMAGE_DIGEST` | `test-nfpm-packages.sh build`: the deb and rpm packages of three versions, artifact for the two install jobs |
| `test:nfpm-deb` | Ubuntu 24.04 | `test-nfpm-packages.sh deb`: apt install, upgrade, downgrade, remove and purge as root |
| `test:nfpm-rpm` | Fedora 44 | `test-nfpm-packages.sh rpm`: dnf and rpm with signature checks, foreign key refused |
| `test:windows-packaging` (`.gitlab/ci/windows.yml`) | windows runner | `scripts/ci/test-windows-packaging.ps1` with `GW_REQUIRE_TLS_CASES=1` |

- No docker-in-docker: every job is a plain container on the linux runner; the package chain passes files through 1 hour artifacts
- The Ubuntu and Fedora images carry `@sha256:` index digests so `pin-images.sh check` accepts them; refresh a tag and its digest together (`docker buildx imagetools inspect <name:tag>`), they are not in `ci/image-pins.env`
- The Windows job needs openssl (the Git for Windows copy under `%ProgramFiles%\Git\usr\bin` is found); with `GW_REQUIRE_TLS_CASES=1` a runner without it fails the job loudly
- The containers run no systemd, so the scripts' systemd branches, polkit and real rollbacks stay owner checks ([hardening report](security/hardening-report.md#owner-checks))

## Image pinning

Release-producing jobs, the dind service, the Trivy jobs and the fuzz job use images pinned by digest (`name:tag@sha256:...`, the tag is for readers). `ci/image-pins.env` is the source with five entries: `PIPELINE_IMAGE_DIGEST` (the pipeline-web release), `DIND_IMAGE`, `TRIVY_IMAGE`, `DISTROLESS_IMAGE` (the server image base) and `FUZZ_IMAGE` (the glibc Rust image of `fuzz:run`). GitLab resolves `image:` before any script runs, so a dotenv file cannot feed it; `scripts/ci/pin-images.sh` therefore copies the values into the block between the `image-pins` markers of the root `variables:` (a root variable replaces the same name from an included file) and into the `FROM` line of `packaging/docker/Dockerfile.server`.

- `bash scripts/ci/pin-images.sh check` runs in `lint:ci-config` and is offline: entries are well formed, the root block and the Dockerfile equal the env file, and in `package.yml` and `release.yml` every `image:` and service `name:` is a pinned variable or an `@sha256:` literal, and a job that extends `.linux` directly sets its own image (`release:test-scripts` is exempt)
- `bash scripts/ci/pin-images.sh update [--dry-run] [NAME=name:tag ...]` resolves each entry with `docker buildx imagetools inspect` (or `skopeo`; nothing is pulled) and rewrites the three places. Without arguments it refreshes every entry at its current tag; `NAME=name:tag` moves one entry, for example `PIPELINE_IMAGE_DIGEST=registry.gitlab.wobig.tech/public-registry/pipeline-web:1.5.0` after a new pipeline-web release. Commit the result and check that `develop` still builds
- A tag may move (security rebuilds), so the owner refreshes the pins deliberately; a scheduled job that opens the MR is not set up
- MR and develop jobs keep the moving `$PIPELINE_IMAGE` (`:latest`)
- `CYCLONEDX_CLI_IMAGE` (`package.yml`) and the BuildKit and syft images in `docker-build.sh` carry their own digests

## Release preparation

Defined in `.gitlab/ci/release.yml`. `release:prepare` runs in stage `.pre` on `main` pushes only, on `$PIPELINE_IMAGE_DIGEST` with `GIT_DEPTH: 0` and `interruptible: false`, and runs `scripts/ci/release-prepare.sh`. Its artifact (`VERSION`, `RELEASE_NOTES.md`, `CHANGELOG.md`, 1 week) is read by `web:build` and the Linux build jobs through an optional `needs`, so they stamp the release version on `main` and `0.0.0-dev+<commit>` elsewhere. `release:test-scripts` (MR, `main` and `develop` pushes) runs `scripts/ci/tests/release-versioning.sh` on throwaway repositories. Version rules, files and the optional `GITLAB_TOKEN` variable: [release.md](release.md#versioning-and-release-notes).

## Windows runner

Jobs in `.gitlab/ci/windows.yml` run on the `windows` runner (PowerShell shell executor, persistent workspace). Every job extends `.windows-preflight`, which runs `scripts/ci/windows-preflight.ps1` before the job script. The scripts are compatible with Windows PowerShell 5.1; `pwsh` 7 is only installed when a job asks for it (the `just` Windows shell).

| Job | Runs | Notes |
| --- | --- | --- |
| `lint:rust-windows` | MR, `main` and `develop` pushes, web | Required. `cargo clippy --locked --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings` |
| `test:rust-windows` | MR, `main` and `develop` pushes, web | Required. `cargo nextest run --locked --profile ci --target x86_64-pc-windows-msvc`; JUnit published to the MR widget |
| `build:windows-smoke` | MR, web | `cargo build --locked -p gw-woven -p gw-server --target x86_64-pc-windows-msvc`. Not on `develop` pushes, where `build:windows` builds the same binaries |
| `build:windows-arm64-smoke` | Manual on MR | Same build for `aarch64-pc-windows-msvc`; best effort (build only, the binary is not run or validated) |
| `build:windows` | `develop` and `main` pushes, release dry run | Release build, matrix over both MSVC targets (`scripts/ci/build-windows.ps1 -BuildProfile`: `snapshot` on `develop`, `dist` on `main` and in the dry run); `needs: [web:build]`; `PREFLIGHT_TOOLS: "rust msvc-x64 msvc-arm64 cargo-auditable aws-lc-rs"`; artifact `dist/<target>/` for 1 week; on `main` `GIT_CLEAN_FLAGS: -ffdx`; not cancelled by new commits. Details: [release.md](release.md#windows-release-builds) |
| `package:woven-windows-zip` | `develop` and `main` pushes | `scripts/ci/package-zip.ps1 -Component woven -VerifierDir dist` per target; `needs` both `build:windows` jobs; artifact `dist/packages/*.zip` for 1 week |
| `maintenance:windows-sweep` | Schedule only | `cargo sweep` when installed, `target/` subtrees older than 14 days, unreferenced cached tool versions |

All jobs use `GIT_CLEAN_FLAGS: -ffdx -e .cache/ -e target/` (from `.windows`) and `CARGO_INCREMENTAL=0`; the build and check jobs use `resource_group` (`windows-build-<target triple>`, `windows-rust-checks`) so jobs sharing a `target/` subtree run one at a time while the two targets build in parallel on the two runners. `.windows` also sets `GIT_CONFIG_COUNT=1` with `core.longPaths=true` so the runner's `git clean` can delete the deep cargo registry paths. `scripts/ci/rust-windows.ps1 -Task lint|test|build|sweep` holds the cargo commands; it lints and tests the whole workspace and has a switch to narrow both to the crates with `cfg(windows)` code.

### Preflight

`windows-preflight.ps1 -Require "<tool> ..."` (default `$env:PREFLIGHT_TOOLS`) ensures the listed tools and prepends them to `PATH` for the current process. Invoke it with `&` or `./`, not in a child process.

| Tool | Source | Pin |
| --- | --- | --- |
| `rust` | `rustup`: toolchain, `rustfmt`, `clippy` and both Windows MSVC targets | `rust-toolchain.toml` |
| `msvc-x64`, `msvc-arm64` | Detect only through `vswhere` (`VC.Tools.x86.x64`, `VC.Tools.ARM64`) | - |
| `node` | nodejs.org zip | `.node-version` |
| `pnpm` | GitHub release zip (standalone binary; Node 26 no longer ships corepack) | `web/package.json` `packageManager` |
| `pwsh` | PowerShell zip | `windows-tools.psd1` |
| `cargo-nextest`, `cargo-auditable` | GitHub release zips | `ci/tool-versions.env` |
| `llvm`, `nasm` | Portable archives, installed for the `aws-lc-rs` feature (`-Require aws-lc-rs`): clang-cl for `aarch64-pc-windows-msvc`, NASM for x64 | `windows-tools.psd1` |
| `cmake` | Portable archive, requested by name; only a FIPS build of aws-lc-rs needs it | `windows-tools.psd1` |

Behaviour:

- Fast path: the stamp in `GW_TOOLS_DIR` (the SHA256 of the manifest and every pin file) matches and each requested tool is present. Nothing is downloaded or spawned; about 1 s including PowerShell start-up.
- Slow path: each missing tool is downloaded to a temporary directory, its SHA256 is compared with the hash pinned in `windows-tools.psd1`, and only then extracted to `GW_TOOLS_DIR\<tool>\<version>`. A mismatch aborts before extraction. A version with no pinned hash fails before any download.
- It never installs machine-wide, never edits the system `PATH` and never runs a downloaded installer.
- `-Check` reports what is missing without installing; `-Prune` removes cached versions the manifest no longer references (used by the sweep job).
- The cache defaults to `%LOCALAPPDATA%\gameweaver-ci\tools` of the runner account and is shared by every job that runs as that account, including other projects. Run the runner under an account used only for trusted projects.

### One-time owner steps

Run once on each Windows runner machine, as an administrator (the preflight cannot elevate):

1. Add the x64 and ARM64 C++ tools to the existing Visual Studio or Build Tools install through its installer (`vs_buildtools.exe` is only the download bootstrapper and is usually not on the machine):

   ```powershell
   $installer = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer"
   $path = & "$installer\vswhere.exe" -latest -products * -property installationPath
   Start-Process -Wait -FilePath "$installer\setup.exe" -ArgumentList "modify", "--installPath", "`"$path`"", "--add", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "--add", "Microsoft.VisualStudio.Component.VC.Tools.ARM64", "--includeRecommended", "--passive", "--norestart"
   ```

   With no Visual Studio install at all, download the Build Tools bootstrapper from https://aka.ms/vs/stable/vs_buildtools.exe and run it with the same `--add` arguments.
2. Make sure `rustup` is installed for the runner account. The preflight installs the pinned toolchain and targets itself.
3. `build:windows-arm64-smoke` and any job that needs `llvm` need roughly 3 GB extra under the tool cache; enable long paths (`HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled = 1`) if an archive fails to extract.

### Bumping a tool

1. Change the pin: `ci/tool-versions.env` (nextest, auditable), `.node-version`, the `packageManager` field in `web/package.json`, or the `Version` field in `scripts/ci/windows-tools.psd1` (`pwsh`, `llvm`, `cmake`, `nasm`).
2. Add the new version to that tool's `Sha256` table in `windows-tools.psd1`, using the hash the publisher lists (the `Source` comment on each tool says where) and never a hash computed from an untrusted mirror.
3. Run `./scripts/ci/windows-preflight.ps1 -Require <tool> -Check` locally to confirm the entry is found, then let the first job install it. Remove the old `Sha256` entry once nothing references it; `maintenance:windows-sweep` deletes the old cached version.

## Publishing

Defined in `.gitlab/ci/release.yml`, stage `publish`. The jobs run on `$PIPELINE_IMAGE_DIGEST`, are `interruptible: false` and uncached. The two GitHub jobs declare environment `github` for its [token](#github-token); the others declare no environment and use only the job token. Flow, registry layout, the GitLab settings they need and how to retry: [release.md](release.md#publishing)

| Job | Runs | Needs | Does |
| --- | --- | --- | --- |
| `release:publish` | `main` pushes, `resource_group: release` | `release:prepare`, `release:assemble`, `release:sign` (artifacts), every packaging and signing job and the audits and container scan, and the lint, test and security jobs listed in `.publish-gate` (no artifacts) | `upload-generic.sh release`, `create-tag.sh`, `create-release.sh`, `upload-generic.sh latest` |
| `release:github` | `main` pushes, `resource_group: release` | `release:publish` (no artifacts), `release:prepare`, `release:assemble`, `release:sign` (artifacts) | `copy-image-github.sh` (server image to GHCR), then `publish-github.sh`: the same release on GitHub, public only when complete ([release.md](release.md#github-release)) |
| `release:github-backfill` | web run on `develop` with `GITHUB_BACKFILL_VERSION`, `resource_group: release` | none | `fetch-release.sh`, `copy-image-github.sh`, `publish-github.sh` for a release GitLab already has |
| `release:snapshot` | `develop` pushes | `release:assemble`, `dev:sign` (optional) | `upload-generic.sh release` to `gameweaver-dev` |
| `release:cleanup` | scheduled pipelines | none | `cleanup-snapshots.sh`: snapshots and dry-run uploads older than 7 days, superseded pointer copies |
| `release:test-publish` | MR, `main` and `develop` pushes (stage `test`) | none | `scripts/ci/tests/publish-release.sh` against a stub GitLab and `scripts/ci/tests/github.sh` against a stub GitHub and a stub docker |

- `needs` ignores stage order, so a job that is not listed does not hold publishing back. `.publish-gate` (hidden job in `release.yml`) lists every lint, test and security job that runs in both a `main` push and the release dry run (`lint:*`, `test:*`, `security:gate`, `container:config-scan`, `release:test-*`); `release:publish` and `dryrun:publish` both take it with `!reference`, so a failing test or SAST finding blocks publishing. A need on a job the pipeline does not contain fails pipeline creation, so a new lint, test or security job with `.mr-and-protected` rules must be added to the list, and merge-request-only or develop-only jobs must not be
- `GW_RELEASE_MANIFEST_URL` and `GW_RELEASE_FALLBACK_MANIFEST_URL` (global variables in `release.yml`) are the `manifest-github.json` of the newest release on GitHub and the `gameweaver-latest` pointer on GitLab. The release builds pass them as `GW_UPDATE_MANIFEST_URL` and, in the `main` rules only, `GW_UPDATE_FALLBACK_MANIFEST_URL`; `release:assemble` checks every `gw-server` for them ([release.md](release.md#latest-pointer)). `GW_DOWNLOAD_BASE`, in the `main` rules of `.package-rules` and `.windows-release-rules`, stamps the install scripts with the GitHub address and the registry as the fallback ([release.md](release.md#two-manifests-and-the-addresses-they-use))
- `release:github` is a job of its own, so a GitHub outage does not hold the GitLab release back. It still fails the pipeline, because update checks that reach GitHub do not see the release before it passed
- The image copy to GHCR (`release:github`, `release:github-backfill`) uses `docker buildx imagetools` and `docker login`, which talk to the registries and no daemon. The jobs therefore have no dind service, and the script points `DOCKER_HOST` at a socket that does not exist, so a runner that mounts its own daemon socket never receives the logins ([release.md](release.md#server-image-on-ghcr))
- `release:cleanup` runs in every scheduled pipeline, so the schedule owner needs the Maintainer role to delete packages
- The tag push does not start a pipeline: GitLab starts none for job token pushes, and `workflow:rules` has no tag rule

## GitHub mirror

https://github.com/rwobig93/Gameweaver is a public, read-only mirror. GitLab stays the source: code reaches GitHub only through `mirror:github` (`.gitlab/ci/release.yml`, region `github`), which runs `scripts/ci/mirror-github.sh` with the library `scripts/lib/github.sh`. The release jobs push `main` and their tag with the same checks ([release.md](release.md#github-release)).

| Topic | Behaviour |
| --- | --- |
| Runs | Pushes to `main` and `develop`, and schedules on those branches. It starts at once, and no job needs it: a failure turns the pipeline red but does not hold back a GitLab release |
| Pushes | `main`, `develop` and every `v*` tag, as they are on GitLab when the job starts. Other branches and tags are never pushed, tags are never created by the job and nothing is deleted on GitHub |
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

Rotate it before it expires, or at once after a suspected leak:

1. After a leak, delete the old token first: GitHub > Settings > Developer settings > Personal access tokens > Tokens (classic)
2. Create a new classic token there with the same three scopes and an expiry date
3. In GitLab, Settings > CI/CD > Variables, replace the value of `WT_GITHUB_MIRROR_TOKEN`. Keep it protected, masked and hidden with "Expand variable reference" off
4. Run the pipeline schedule and check that `mirror:github` passes. It checks the token even when there is nothing to push
5. Delete the old token on GitHub

### Fixing a refused mirror push

| Message | Cause and fix |
| --- | --- |
| `has diverged` | Somebody pushed to GitHub, or a branch was rewritten on GitLab. Bring a wanted commit to GitLab through a merge request, then have the owner reset the branch on GitHub by hand |
| `tags are never moved` | The tag differs from GitLab, for example because GitHub created it for a release. Find out which one is right, then delete the wrong one on GitHub by hand; the next run pushes the GitLab tag |
| `.github/workflows` | Remove the file on GitLab. When a commit in the history changes it, that commit must not reach `main` or `develop` |
| `expired or was revoked`, `may not push` | Rotate the token |

## Release dry run

A web pipeline on `develop` with the variable `RELEASE_DRY_RUN=1` runs the `main` release path without publishing a release. Procedure, isolation and checks: [release.md](release.md#release-dry-run); the gate before the first release: [first-release-checklist.md](first-release-checklist.md)

- Rules: the jobs of the `main` path (`release:prepare`, `build:linux-release`, `build:windows`, `package:*`, `release:sbom*`, `release:assemble`, `container:scan`) carry one extra rule, `$CI_PIPELINE_SOURCE == "web" && $CI_COMMIT_BRANCH == "develop" && $RELEASE_DRY_RUN == "1"`, with variables that point every stamp, manifest URL and upload at `gameweaver-dryrun` (`GW_REGISTRY_PACKAGE`, `GW_RELEASE_MANIFEST_URL`, `PACKAGE_NAME`) and without the update fallback; `build:linux` leaves the run
- Own jobs (`release.yml`, region `dryrun`, `$PIPELINE_IMAGE_DIGEST`, no environment): `dryrun:sign-woven-bundle`, `dryrun:sign`, `dryrun:publish` (`resource_group: dryrun`) and `dryrun:verify` (with the dind service); all call `scripts/ci/dryrun.sh`
- Secrets: none of the production-scoped variables reach these jobs; `dryrun.sh guard` fails when one is set
