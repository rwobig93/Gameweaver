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
| `.gitlab/ci/security.yml` | SAST, secret detection, security gate, scheduled audit |
| `.gitlab/ci/windows.yml` | Windows runner preflight template, Rust lint/test, smoke builds, maintenance sweep |
| `.gitlab/ci/build.yml` | Build stage: TLS and SQLite toolchain smoke builds for the four release targets (see Build) |
| `.config/nextest.toml` | nextest profiles; `ci` writes JUnit to `target/nextest/ci/junit.xml` |
| `ci/tool-versions.env` | Pinned CI tool versions read by the preflight scripts |
| `scripts/ci/linux-preflight.sh` | Presence and version check for tools in the pipeline image |
| `scripts/ci/check-yaml.sh` | `yq` syntax check of the CI YAML (skips when `yq` is absent) |
| `scripts/ci/ci-cache.sh` | Keeps the cargo and pnpm caches bounded (see Runner storage) |

The package and release stages are added to the `include:` list by the change that creates them; see [release.md](release.md) for the release flow.

Stages in order: `lint`, `test`, `build`, `package`, `publish`. Jobs use `needs` for a DAG where it helps rather than waiting for whole stages.

## When pipelines run

| Event | Pipeline |
| --- | --- |
| Push to a branch with an open merge request | One merge request pipeline; the branch pipeline is suppressed |
| Push to `main` or `develop` with no open merge request | Branch pipeline |
| Push to any other branch with no open merge request | None |
| Schedule | Scheduled pipeline; only jobs using `.schedule-only` run |
| Run pipeline button (`web`) | Pipeline on the chosen branch |

Notes:

- While a `develop` to `main` merge request is open, pushes to `develop` get the merge request pipeline instead of a branch pipeline
- The suppression rule only matches `push` events, so schedules and web runs on a branch with an open merge request still run
- Tags do not start pipelines; the release flow tags from a job on `main`
- `workflow:auto_cancel:on_new_commit: interruptible` cancels running pipelines on a new commit, but only jobs marked `interruptible: true`; release and secret-holding jobs are never cancelled

## Global variables

| Variable | Value | Purpose |
| --- | --- | --- |
| `CARGO_INCREMENTAL` | `0` | No incremental builds in CI |
| `CARGO_TERM_COLOR` | `always` | Coloured logs |
| `CARGO_NET_RETRY` | `5` | Retry registry fetches |
| `CARGO_HOME` | `$CI_PROJECT_DIR/.cache/cargo` | Project-local registry so it can be cached; installed cargo tools stay on `PATH` from the image |
| `PNPM_STORE_DIR`, `pnpm_config_store_dir` | `$CI_PROJECT_DIR/.cache/pnpm` | Project-local pnpm store so it can be cached |
| `GIT_DEPTH` | `20` | Shallow clones; jobs that need history (versioning, commit lint) fetch more |
| `PIPELINE_IMAGE` | `registry.gitlab.wobig.tech/public-registry/pipeline-web:latest` | Build image; release jobs pin a version tag or digest |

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

`scripts/setup-gitlab-project.sh` applies settings YAML cannot enforce. It is human-run and idempotent.

```bash
GITLAB_TOKEN=... scripts/setup-gitlab-project.sh --dry-run   # print intended changes
scripts/setup-gitlab-project.sh                              # prompts for the token
```

Env: `GITLAB_URL` (default `https://gitlab.wobig.tech`), `PROJECT_PATH` (default `applications/gameweaver`), `GITLAB_TOKEN` (token with `api` scope and Maintainer role; prompted when unset). Requires `curl` and `jq`.

The "merge checks" section sets `only_allow_merge_if_pipeline_succeeds` and `only_allow_merge_if_all_discussions_are_resolved` to true and verifies `merge_method` is `ff` and `squash_option` is `never`. A second run reports no changes.

Run record: not yet run.

## Rust toolchain on linux jobs

The pipeline image ships rustup with a different stable release than `rust-toolchain.toml` pins, and the file lists four cross targets. Linux Rust jobs extend `.rust-host-toolchain` (in `lint.yml`), which exports `RUSTUP_TOOLCHAIN` to the pinned channel and runs `rustup toolchain install` for the host target and the components in `RUST_COMPONENTS` only. This avoids downloading the cross targets on every job and is a no-op once the image ships the pinned release. Build jobs that need a cross target run `rustup target add` themselves.

Cache policy: merge request, `main` and web jobs pull only; on `develop` pushes `lint:rust` (key `clippy`), `lint:codegen-drift` (key `codegen`), `test:rust` (key `test`), `test:rust-coverage` (key `coverage`), `build:linux-smoke` (keys `smoke-<target>`) and `lint:web` (pnpm) refresh their cache with `pull-push`. Every job of the `.rust-host-toolchain` template also runs `ci-cache.sh cargo-prepare` after the preflight (see Runner storage).

## Rust test jobs

The Linux test binaries compile once per pipeline: `test:rust` (`.gitlab/ci/test.yml`) builds them and runs every Linux test phase from that build through `scripts/ci/test-rust.sh pipeline` (see [testing.md](testing.md#pipeline-jobs)).

| Job | Runs | Does |
| --- | --- | --- |
| `test:rust` | MR, `main` and `develop` pushes, web | One build, then the doc tests and one nextest run per backend in `GW_TEST_BACKENDS`: `sqlite postgres` on MRs targeting `develop`, `postgres` on `develop` pushes, `sqlite` elsewhere |
| `test:rust-coverage` | `develop` pushes | `test-rust.sh coverage`: instrumented build and run with the `ci` profile (JUnit, Cobertura); the SQLite run on `develop` |

Behaviour:

- The doc tests, the SQLite run and the PostgreSQL run all execute even when an earlier one fails; the job prints a summary line per step and fails at the end. A failed build stops the job
- The SQLite run unsets `GW_TEST_PG_URL`; the PostgreSQL run sets `GW_TEST_SKIP_SQLITE=1` against the job's PostgreSQL service (durability off, `max_connections=300`), so each dual-backend test body runs once per backend across the two runs
- Each run keeps its own JUnit report, `target/nextest/ci/junit-sqlite.xml` and `junit-postgres.xml`; the PostgreSQL report's suite and class names start with `postgres/` so the merge request test widget keeps both. Both runs use the `ci` profile (one retry) and list every test that passed only on a retry
- On `develop` pushes `test:rust-coverage` runs the SQLite tests with the same profile, so `test:rust` skips its SQLite run there and the SQLite suite runs once per pipeline. Merge requests into `main`, `main` pushes and web runs skip the PostgreSQL run, as before: `main` only receives `develop`, which already passed it
- Coverage cannot reuse the `test:rust` build because `cargo llvm-cov` needs instrumented binaries, so `develop` compiles twice, in parallel, with separate target caches
- Filters in CI and docs use packages and nextest filtersets (`GW_TEST_PACKAGES`, `GW_NEXTEST_FILTER`, for example `package(gw-server) and test(/^servers_api::/)`), never per-file `--test` names, because each crate's integration tests build into one test binary

Every job keeps `needs: []`. The merge request critical path is `test:rust`: the build (13 to 14 minutes on a cold cache with 4 build jobs in pipelines 1417 and 1418, expected lower with `CARGO_BUILD_JOBS=8` and one integration test binary per crate), the doc tests (about 15 s), the SQLite run (about 50 s) and the PostgreSQL run (423 s in pipeline 1417, before the template database harness). Before, `test:rust` and `test:rust-postgres` each compiled the same ~360 crates in parallel, and `test:rust-postgres` set the critical path at about 22 minutes.

Reproduce locally with `just ci-ready --postgres` (see [testing.md](testing.md#check-readiness-before-pushing)), or on a host with `GW_TEST_PG_URL` set and `bash scripts/ci/test-rust.sh pipeline`.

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
| `cargo-target-<kind>` | `target/` of `clippy`, `codegen`, `test`, `coverage`, `smoke-<target>` | the job of that kind | Estimate 1 to 2 GB per kind, third-party crates only (0.6 GB for the gw-db dependency graph alone); the workspace outputs it drops were about 2.2 GB of test binaries in `test` |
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

Run `just ci-ready` to reproduce these limits locally before pushing (see [testing.md](testing.md)).

The compiling Rust test jobs, `test:rust` and `test:rust-coverage`, extend `.rust-test-memory` (`.gitlab/ci/test.yml`): `CARGO_BUILD_JOBS=4`, `CARGO_PROFILE_DEV_DEBUG=0` and `CARGO_PROFILE_TEST_DEBUG=0`. The linux runner runs several jobs at once on shared memory; a cold-cache develop pipeline had rustc and `ld` OOM-killed (SIGKILL) and the coverage job thrash until its timeout. The linux preflight logs `MemTotal`, `MemAvailable`, the cgroup limit and the CPU count, so check a job log before changing the cap. The pipeline run of `test-rust.sh` ends with an `[info]` line giving the job cgroup's peak memory in MiB. `test:rust` alone trials `CARGO_BUILD_JOBS=8`: compare its peak memory with the other jobs' and revert to 4 if it nears the runner limit or any job is OOM-killed. The template sets a 45 minute timeout and `test:rust-coverage` raises it to 60 minutes for cold caches.

## Generated files

`lint:codegen-drift` (`.gitlab/ci/lint.yml`, merge requests and protected branches) runs `scripts/ci/check-codegen.sh`: it regenerates the web bindings with `scripts/ci/gen.sh` (the script behind `just gen`) and fails when `git status` reports any change, untracked or deleted file under `web/src/lib/api/gen` or `web/src/lib/protocol/gen`. The log lists the differing files; run `just gen` locally and commit the result. See [api.md](api.md) for what is generated.

The job builds `gw-server`, so it uses the Rust toolchain template with its own cargo target cache key (`codegen`) and pulls the cache only.

## Security jobs

Defined in `.gitlab/ci/security.yml`, stage `test`. Details and coverage: [security.md](security.md).

| Job | Runs | Purpose |
|---|---|---|
| `semgrep-sast` | MR, main and develop pushes, web | GitLab SAST template, JSON report artifact `gl-sast-report.json` |
| `secret_detection` | MR, main and develop pushes, web | GitLab Secret Detection template, `gl-secret-detection-report.json` |
| `security:gate` | MR, main and develop pushes, web | `scripts/ci/gate-report.sh`; fails on SAST findings at High or above and on any secret |
| `audit:cargo-deny` | schedule only | `scripts/ci/audit.sh deny` |
| `audit:osv` | schedule only | `scripts/ci/audit.sh osv` |

Run the audit locally with `bash scripts/ci/audit.sh [deny|osv|all]`.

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
- Release secrets (`GW_MINISIGN_SECRET_KEY`, `GW_MINISIGN_PASSWORD`) are additionally scoped to environment `production`.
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

Defined in `.gitlab/ci/build.yml`, stage `build`. Both jobs build the `tls_smoke` binary from `gw-testkit`, which pins the aws-lc-rs crypto provider, completes an in-process mutual TLS 1.3 handshake, checks that a client without a certificate is rejected and opens a bundled in-memory SQLite database. Provider choice and per-runner prerequisites: [ADR 0001](adr/0001-tls-crypto-provider.md).

| Job | Runs | Notes |
| --- | --- | --- |
| `build:linux-smoke` | MR, `main` and `develop` pushes, web | `parallel:matrix` over `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`; `scripts/ci/tls-smoke.sh <target>` adds the target, runs `cargo zigbuild` and runs the x86_64 binary. Target cache key `smoke-<target>`, refreshed on `develop` |
| `build:windows-tls-smoke` | `develop` pushes; manual on MR and web | Windows runner, `PREFLIGHT_TOOLS: "rust msvc-x64 msvc-arm64 aws-lc-rs"`; `scripts/ci/tls-smoke.ps1` builds both MSVC targets and runs the x64 binary; shares `resource_group: windows-build` |

Both jobs set `AWS_LC_SYS_USE_SYSTEM=0` so aws-lc-sys never links an AWS-LC found on the runner; the Windows job also sets `AWS_LC_SYS_PREBUILT_NASM=0` so the x64 assembly is built with NASM. Run locally with `bash scripts/ci/tls-smoke.sh x86_64-unknown-linux-musl` (needs zig and cargo-zigbuild) or `./scripts/ci/tls-smoke.ps1` after the Windows preflight.

## Windows runner

Jobs in `.gitlab/ci/windows.yml` run on the `windows` runner (PowerShell shell executor, persistent workspace). Every job extends `.windows-preflight`, which runs `scripts/ci/windows-preflight.ps1` before the job script. The scripts are compatible with Windows PowerShell 5.1; `pwsh` 7 is only installed when a job asks for it (the `just` Windows shell).

| Job | Runs | Notes |
| --- | --- | --- |
| `lint:rust-windows` | MR, `main` and `develop` pushes, web | Required. `cargo clippy --locked --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings` |
| `test:rust-windows` | MR, `main` and `develop` pushes, web | Required. `cargo nextest run --locked --profile ci --target x86_64-pc-windows-msvc`; JUnit published to the MR widget |
| `build:windows-smoke` | MR, `develop` pushes, web | `cargo build --locked -p gw-woven -p gw-server --target x86_64-pc-windows-msvc` |
| `build:windows-arm64-smoke` | `develop` pushes; manual on MR | Same build for `aarch64-pc-windows-msvc`; best effort (build only, the binary is not run or validated) |
| `maintenance:windows-sweep` | Schedule only | `cargo sweep` when installed, `target/` subtrees older than 14 days, unreferenced cached tool versions |

All jobs use `GIT_CLEAN_FLAGS: -ffdx -e .cache/ -e target/` and `CARGO_INCREMENTAL=0`; the build and check jobs use `resource_group` (`windows-build`, `windows-rust-checks`) so jobs sharing a `target/` directory run one at a time. `scripts/ci/rust-windows.ps1 -Task lint|test|build|sweep` holds the cargo commands; it lints and tests the whole workspace and has a switch to narrow both to the crates with `cfg(windows)` code.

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
