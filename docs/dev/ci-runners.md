# CI runners and caches

Audience: maintainers of the runners and the pipeline. Windows runner setup, tool preflight, cache bounds and runner-side tasks. Pipelines and jobs: [ci.md](ci.md).

## Windows runner

Jobs in `.gitlab/ci/windows.yml` run on the `windows` runner (PowerShell shell executor, persistent workspace). Every job extends `.windows-preflight`, which runs `scripts/ci/windows-preflight.ps1` before the job script. The scripts are compatible with Windows PowerShell 5.1; `pwsh` 7 is only installed when a job asks for it (the `just` Windows shell).

| Job | Runs | Notes |
| --- | --- | --- |
| `lint:rust-windows` | MR, `main` and `develop` pushes, web; after `build:windows` on `main` and in the dry run | Required. `cargo clippy --locked --target x86_64-pc-windows-msvc --workspace --all-targets -- -D warnings` |
| `test:rust-windows` | MR, `main` and `develop` pushes, web; after `build:windows` on `main` and in the dry run | Required. `cargo nextest run --locked --profile ci --target x86_64-pc-windows-msvc`; JUnit published to the MR widget. Sets `GW_REQUIRE_SERVICE_TEST=1`, so the runner account must be allowed to create services: two tests register a service named `GameweaverTest-*`, never start it and delete it again ([testing.md](testing.md#windows-packaging-tests)) |
| `build:windows-smoke` | MR, web | `cargo build --locked -p gw-woven -p gw-server --target x86_64-pc-windows-msvc`. Not on `develop` pushes, where `build:windows` builds the same binaries. Fails when the built `gw-server` (no `demo` feature) carries an update check address, which `release:assemble` would only refuse after the merge |
| `build:windows-arm64-smoke` | Manual on MR | Same build for `aarch64-pc-windows-msvc`; best effort (build only, the binary is not run or validated) |
| `build:windows` | `develop` and `main` pushes, release dry run | Release build, matrix over both MSVC targets (`scripts/ci/build-windows.ps1 -BuildProfile`: `snapshot` on `develop`, `dist` on `main` and in the dry run); `needs: [web:build]`; `PREFLIGHT_TOOLS: "rust msvc-x64 msvc-arm64 cargo-auditable aws-lc-rs"`; artifact `dist/<target>/` for 1 week; on `main` `GIT_CLEAN_FLAGS: -ffdx`; not canceled by new commits. Details: [release-builds.md](release-builds.md#windows-release-builds) |
| `package:woven-windows-zip` | `develop` and `main` pushes | `scripts/ci/package-zip.ps1 -Component woven -VerifierDir dist` per target; `needs` both `build:windows` jobs; artifact `dist/packages/*.zip` for 1 week |
| `maintenance:windows-sweep` | Schedule only | `cargo sweep` when installed, `target/` subtrees older than 14 days, unreferenced cached tool versions |

All jobs use `GIT_CLEAN_FLAGS: -ffdx -e .cache/ -e target/` (from `.windows`) and `CARGO_INCREMENTAL=0`; the build and check jobs use `resource_group` (`windows-build-<target triple>`, `windows-rust-checks`) so jobs sharing a `target/` subtree run one at a time while the two targets build in parallel on the two runners. `lint:rust-windows` and `test:rust-windows` are in the `build` stage, because on `main` and in the release dry run their rules make them need both `build:windows` jobs and GitLab allows no need on a later stage; a matrix job is needed by its instance names there, so a change of the matrix changes those names too. `.windows` also sets `GIT_CONFIG_COUNT=1` with `core.longPaths=true` so the runner's `git clean` can delete the deep cargo registry paths. `scripts/ci/rust-windows.ps1 -Task lint|test|build|sweep` holds the cargo commands; it lints and tests the whole workspace and has a switch to narrow both to the crates with `cfg(windows)` code.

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

Behavior:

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

### Runner host maintenance

These are runner-side tasks the pipeline cannot do. Schedule them on every linux runner host (docker executor):

1. Once: remove the cache entries under key names that are no longer used (`cargo-registry-<hash>`, `cargo-target-*-develop`, `cargo-target-*-<branch>`, `pnpm-store-<hash>`). They sit in the runner's cache volumes (`docker volume ls --filter name=runner-`, under `<volume>/_data/applications/gameweaver/<key>/cache.zip`) and are never read again. Deleting the cache volumes with the weekly step below removes them too; the next `develop` pipeline rebuilds the caches
2. Weekly (cron): `/usr/share/gitlab-runner/clear-docker-cache` (default `prune-volumes`: unused runner containers and volumes). It also removes the cache volumes of idle slots, including those of removed projects, so the next `develop` pipeline starts those caches cold. Run `clear-docker-cache space` first to see what it reclaims
3. Weekly (cron): `docker image prune -f` for dangling images, such as the previous `pipeline-web:latest` after the tag moved
4. Monthly: check `docker system df` and the size of each `runner-*-cache-*` volume against the expected sizes above; a volume that keeps growing points at a cache key or path that changed

The Windows runner needs no extra schedule beyond the `maintenance:windows-sweep` pipeline schedule; check the free space of the runner's builds directory monthly.

## Cargo cache hits

Findings from pipelines 1415 to 1418:

- The runners have no shared cache server ("No URL provided"), so caches are local to the runner host and to the docker executor's concurrent slot (`runner-<id>-project-111-concurrent-<n>`). A job only finds a cache written by an earlier job on the same host and slot; most Rust jobs missed both the registry and the target cache.
- A hit can be stale. `test:rust-postgres` in pipeline 1418 extracted the slot's `cargo-target-test-develop` cache, last written two days earlier before `.rust-test-memory` set `CARGO_PROFILE_*_DEBUG=0`. The profile is part of every unit's fingerprint and file name hash, so all ~360 crates rebuilt. `ci-cache.sh cargo-prepare` now starts such a target clean on the saving job instead of carrying both generations (see Runner storage).
- Merge request pipelines started by a Maintainer or Owner read the `-protected` cache entries that `develop` writes (the project keeps protected and unprotected caches separate); pipelines started by a Developer read `-non_protected` entries, which nothing writes.
- Real reuse needs a cache shared across slots and hosts: a distributed cache for the runners (`[runners.cache]` with an S3-compatible store such as MinIO and `Shared = true`). With it, the `test` cache that `test:rust` writes on `develop` reaches every merge request, and its compile drops to the workspace crates.

To see why cargo rebuilt, run a pipeline with the variable `CI_CARGO_FINGERPRINT_LOG=1` (Build > Pipelines > Run pipeline). `test-rust.sh` then sets `CARGO_LOG` for cargo's fingerprint module during the build and afterward prints the number of rebuilt units and their first 40 reasons instead of the whole log. Units "without a usable fingerprint" were not in the restored target (a cache miss or a changed profile, toolchain or flags); "dirty" units name the changed input. Workspace crates are always dirty in CI: a fresh checkout gives every source file a newer mtime than the cached outputs.

Back to the [developer guide](README.md).
