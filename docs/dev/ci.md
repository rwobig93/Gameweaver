# CI

GitLab CI at gitlab.wobig.tech (Free tier). The root `.gitlab-ci.yml` holds only workflow rules, stages, shared variables and includes; jobs live in `.gitlab/ci/*.yml`, one file per concern. Job scripts call `scripts/ci/*.sh` so the same checks run locally and in CI.

## Pipeline map

| File | Contents |
| --- | --- |
| `.gitlab-ci.yml` | `workflow:rules`, `stages`, global `variables`, `default`, `include` list |
| `.gitlab/ci/templates.yml` | Hidden job templates (see Templates) |
| `.gitlab/ci/lint.yml` | Lint stage jobs |
| `.gitlab/ci/guards.yml` | Merge request guards (commit lint, main source) |
| `.gitlab/ci/test.yml` | Test stage jobs |
| `.gitlab/ci/security.yml` | SAST, secret detection, security gate, scheduled audit |
| `.config/nextest.toml` | nextest profiles; `ci` writes JUnit to `target/nextest/ci/junit.xml` |
| `ci/tool-versions.env` | Pinned CI tool versions read by the preflight scripts |
| `scripts/ci/linux-preflight.sh` | Presence and version check for tools in the pipeline image |
| `scripts/ci/check-yaml.sh` | `yq` syntax check of the CI YAML (skips when `yq` is absent) |

Later pipeline files (test, guards, security, windows, build, package, release) are added to the `include:` list by the change that creates them.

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
| `.cargo-cache` | Registry cache keyed on `Cargo.lock`; `target/` cache keyed on `CARGO_TARGET_KEY` and the ref, falling back to `develop` then `main`; pull-only unless `CARGO_CACHE_POLICY: pull-push` |
| `.pnpm-cache` | pnpm store cache keyed on `web/pnpm-lock.yaml`; pull-only unless `PNPM_CACHE_POLICY: pull-push` |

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

Cache policy: merge request jobs pull only; on `develop` pushes `lint:rust` (key `clippy`), `test:rust` (key `test`), `test:rust-coverage` (key `coverage`) and `lint:web` (pnpm) refresh their cache with `pull-push`.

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
