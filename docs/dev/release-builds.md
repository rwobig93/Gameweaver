# Release builds and packages

Audience: maintainers and developers. How each artifact of a release is built and what it contains. The flow from pipeline to published release: [release.md](release.md).

## Server image

`packaging/docker/Dockerfile.server` builds the server image from prebuilt static musl binaries (`dist/<amd64|arm64>/gw-server`) and the signed Woven bundle (`woven-bundle/`); nothing is compiled in the image. The pipeline job `package:docker` builds both platforms, the amd64 image is the validated one. Design points:

- Base `gcr.io/distroless/static-debian12:nonroot` pinned by index digest in the `FROM` line; refresh it with `scripts/ci/pin-images.sh update` (entry `DISTROLESS_IMAGE` in `ci/image-pins.env`, [ci.md](ci.md#image-pinning)); `container:scan` checks the pushed image for High and Critical findings with a fix ([ci.md](ci.md#container-scans))
- Runs as uid 65532 with no shell. The bundle layer is root-owned, directories 0755 and files 0644 (the staging script sets the modes first, a numeric `--chmod` would also change the directories), and sits before the binary layer so both platforms share it. `/data` is created owned by 65532
- `GW_INSTALL_KIND=docker` selects the bundle location `/usr/share/gameweaver/woven-bundle/` and makes self-update answer 409 (see [architecture.md](architecture.md#self-update)). Environment sets `GW__HTTP__BIND=0.0.0.0:7080` and `GW__PATHS__DATA_DIR=/data`; the entrypoint reads `/config/server.toml` when present rather than requiring it
- The health check runs `gw-server healthcheck`, which reads the port from `http.bind` (environment and config file) and asks over plain HTTP, so built-in TLS breaks it
- The Docker socket is never mounted anywhere: the server starts no containers and the socket is root on the host
- `compose.example.yaml` pulls `ghcr.io/rwobig93/gameweaver:${GAMEWEAVER_VERSION}` and stops with a message when the variable is unset. The reader sets it to a release in `.env`, so the file holds no version and no release step has to stamp it. `GAMEWEAVER_DIR` moves every host path of the file to another folder. `scripts/ci/check-compose.sh` (`lint:structure`) checks the file with SQLite, with the PostgreSQL parts uncommented and with another folder. Its PostgreSQL version must be the one `test:rust` runs on, so a new major version changes both together; installs then need [Move to a newer PostgreSQL version](../user/upgrade-postgresql.md)
- The `org.opencontainers.image.source` label names the GitHub repository. It does not link the GHCR package to it: the owner connects the package once by hand ([release.md](release.md#make-the-image-package-public))
- The build context is deny-by-default (`Dockerfile.server.dockerignore`, which BuildKit reads next to the Dockerfile)
- `just docker-build` (`scripts/docker-build-local.sh`) builds one architecture from a local binary and bundle for testing; an unsigned bundle is reported `invalid` by the server. Users: [install-server-docker.md](../user/install-server-docker.md)

## Linux release builds

The web bundle is built once (`web:build`, `scripts/ci/build-web.sh`) and passed as an artifact, because `gw-server` embeds `web/dist`. `scripts/ci/build-linux.sh <target> [--smoke | --profile <dist|snapshot>]` then builds `gw-server`, `gw-woven`, `gw-shim`, `gw-update-helper` and `gw-verify` for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` into `dist/<target>/` (job layout: [ci.md](ci.md#build)). Only x86_64 is validated; aarch64 is best effort and does not block a release

- Version: `scripts/ci/set-version.sh [<version>]` rewrites the workspace version in `Cargo.toml`, the workspace entries in `Cargo.lock` (so `--locked` holds) and `web/package.json` in the working tree only; git keeps `0.0.0`. The version is the argument, `$GW_VERSION`, the first line of a `VERSION` file in the repository root, or `0.0.0-dev+<short commit>` on develop and merge requests. `gw-server version` prints it
- Reproducibility settings: `--locked`, `RUSTFLAGS` with `--remap-path-prefix` for the checkout, cargo home and rustup home, `SOURCE_DATE_EPOCH` from the commit time, `CARGO_INCREMENTAL=0`, the `dist` profile (thin LTO, 16 codegen units, stripped), and no cache in the release job (`build:linux-release` on `main`, pinned image `$PIPELINE_IMAGE_DIGEST`). Develop snapshots use the `snapshot` profile (optimized third-party crates, workspace crates at `opt-level = 1`, no LTO) and merge request builds the unoptimized `smoke` profile ([ci.md](ci.md#build))
- Dependency metadata: develop and release builds use `cargo auditable zigbuild`, which embeds the dependency list in each binary. Read it with `rust-audit-info <binary>` or scan it with `trivy rootfs <dir>`. Merge request builds skip it
- TLS: aws-lc is built from the bundled sources without CPU jitter entropy (`AWS_LC_SYS_NO_JITTER_ENTROPY=1`, also in `.cargo/config.toml`). Run cargo from the repository root, and the script fails when the build tree holds jitterentropy objects
- Checks in the job log: every file is static (`file`), each size and SHA-256 is printed, `gw-server version` matches the stamped version and `gw-verify keys` prints the version and both release key IDs (x86_64 runner only)
- Artifacts: one `dist-<target>` artifact per matrix job, kept for one week, so GitLab's 100 MB artifact limit applies to the five binaries together; check the sizes in the log when adding a crate
- Reproducibility of `gw-woven` between two builds of one commit is best effort and not measured yet; compare the printed SHA-256 of two runs and record any difference here

## Windows release builds

`scripts/ci/build-windows.ps1 -Target <triple> [-Version <v>] [-BuildProfile <dist|snapshot>]` builds `gw-server.exe`, `gw-woven.exe`, `gw-shim.exe`, `gw-update-helper.exe` and `gw-verify.exe` for `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` into `dist\<target>\`, from the `web:build` artifact (the runner needs no Node). The jobs `build:windows` and `package:woven-windows-zip` run on `develop` and `main` pushes ([ci-runners.md](ci-runners.md#windows-runner)). Only x64 is validated; arm64 is best effort and does not block a release

- Version: `GwVersion::Set` in `scripts/lib/common.ps1` ports `set-version.sh` for `Cargo.toml` and `Cargo.lock` (the web bundle is already built). Resolution order: `-Version`, `$env:GW_VERSION`, the first line of the `VERSION` file in the repository root (written by the release preparation job on `main`), then `0.0.0-dev+<short commit>`. The stamped version is also written to `dist\windows-version.txt`
- Reproducibility settings match the Linux build: `--locked`, the `dist` profile on `main` and in the dry run (`snapshot` on `develop`), `CARGO_INCREMENTAL=0`, `SOURCE_DATE_EPOCH` from the commit time and path remapping through `CARGO_ENCODED_RUSTFLAGS` (checkout, cargo home and rustup home). On `main` the job starts from a clean workspace (`GIT_CLEAN_FLAGS: -ffdx`); on `develop` `target\` is kept
- Parallel targets: the x64 and arm64 jobs use the resource group `windows-build-<target triple>`, so the two Windows runners build one target each; the `dist` profile uses thin LTO with 16 codegen units (owner decision) ([ci.md](ci.md#pipeline-time-budget))
- Dependency metadata: `cargo auditable build` embeds the dependency list in each binary (`cargo-auditable` preflight tool)
- TLS: aws-lc builds from the bundled sources without CPU jitter entropy (`AWS_LC_SYS_NO_JITTER_ENTROPY=1`); the script fails when the build tree holds jitterentropy objects. x64 assembles with NASM and arm64 with clang-cl (the `aws-lc-rs` preflight feature)
- Checks in the job log: size and SHA-256 of every file; on x64, `gw-woven.exe version` must print the stamped version and `gw-verify.exe keys` both release key IDs
- Checkers: `gw-verify.exe` is also copied to `dist\gw-verify-<target>.exe`. `package:woven-windows-zip` needs both build jobs and runs `package-zip.ps1 -Component woven -VerifierDir dist`, so the x64 and arm64 Woven zips carry byte-identical `install.ps1` files. The zip version replaces `+` with `.` (zip names allow no build metadata). The server zips are packaged after the Woven bundle is signed
- Runner prerequisites: the Windows runner needs the MSVC x64 and ARM64 build tools (installed once by the owner, see [ci-runners.md](ci-runners.md#windows-runner)); the preflight installs Rust, NASM, LLVM and `cargo-auditable` on demand
- Manual smoke (not automated): run `gw-server.exe` from a build, open its HTTPS or HTTP address in a browser and check that the web interface loads; the SPA is embedded in the binary

## Windows installers (NSIS)

`scripts/ci/package-nsis.sh <server|woven> <version> [--woven-bundle <dir>]` builds `gameweaver-<component>-<version>-<x86_64|aarch64>-setup.exe` with `makensis` on the Linux runner; the Woven setups come from `package:nsis-woven` ([ci.md](ci.md#windows-installers)). Install flow, switches and exit codes: [windows-packaging.md](windows-packaging.md#nsis-installers).

- NSIS version: the pipeline image builds NSIS 3.13 from source with the Windows stubs and plugins (`NSIS_VERSION` in `ci/tool-versions.env`, which the preflight warns on when it differs). The hard minimum is 3.11 (`NSIS_MIN_VERSION`): older releases create the plugins temp dir under `%WINDIR%\Temp`, where a local user can win a race against an elevated or SYSTEM installer (CVE-2025-43715). `linux-preflight.sh makensis` fails below it on every pipeline. Bump both values with the image
- Plugins: only those NSIS ships (`nsExec`, `System`, `nsDialogs`); no third-party plugin is downloaded or pinned
- Versions: a release `X.Y.Z` and a develop snapshot `0.0.0-dev.<commit>` (the `+` of the stamped version becomes `.`) build; any other pre-release builds nothing, so a pre-release bundle has no `nsis` entries
- Reproducibility: every staged file gets `SOURCE_DATE_EPOCH` (default the commit time), and two builds of the same inputs give identical bytes (checked in `scripts/ci/tests/package-nsis.sh`)
- Setups are not code signed: SmartScreen warns, and users verify `SHA256SUMS` and its signature first ([install-server-windows.md](../user/install-server-windows.md#install-with-the-setup-program))

## Windows zips

`scripts/ci/package-zip.ps1 -Component <c> -Target <t> -Version <v> -VerifierDir <dir> [-WovenBundle <dir>]` builds `gameweaver-<component>-<version>-<target>.zip` from the release binaries and stamps `install.ps1` with the version, registry location, package name, both release keys and the hash and size of the Windows `gw-verify.exe` of both targets. The server zip needs the signed Woven bundle (`REQUIRE_SIGNED_BUNDLE=1` also demands its signature). Layout and verification: [windows-packaging.md](windows-packaging.md).

## Linux tarballs

`scripts/ci/package-tarball.sh <server|woven> <target> <version> --verifier-dir <dir> [--woven-bundle <dir>]` builds `gameweaver-<component>-<version>-<target>.tar.gz` from the release binaries (`target/<target>/release`, or `--bin-dir`) and stamps `install.sh` with the version, registry location, package name, both release keys and the hash and size of the Linux `gw-verify` of both targets (`gameweaver-verify-<version>-<target>` files in the verifier dir). The server tarball needs the signed Woven bundle (`REQUIRE_SIGNED_BUNDLE=1` also demands its signature). Layout and verification: [linux-packaging.md](linux-packaging.md).

## Third-party licenses

`scripts/ci/licenses.sh` generates `THIRD_PARTY_LICENSES.md` in `package:licenses`: the Rust crates of the release dependency graph (cargo-about, configured in `packaging/licenses/about.toml`, all four targets, no build-only or dev-only crates) and the production web packages (`pnpm licenses list --prod --json`), rendered by `packaging/licenses/render.mjs` with every license text and the components under it, followed by the notices of bundled data (`data` in `packaging/licenses/policy.json`). The file is not committed. The job fails when a crate or package has a license outside the `deny.toml` allow list (plus the web-only extras in `packaging/licenses/policy.json`: Unlicense and OFL-1.1), when it has none, or when the `about.toml` accepted list drifts from `deny.toml`. cargo-about is pinned in `ci/tool-versions.env` (`ABOUT_VERSION`, `ABOUT_SHA256_X86_64_LINUX_MUSL`); the job downloads that release and checks its hash.

Every package carries the file; the package scripts refuse to build without it (`GW_THIRD_PARTY_LICENSES` overrides the default `dist/THIRD_PARTY_LICENSES.md`):

| Package | Location | Proven by |
| --- | --- | --- |
| tarballs | `THIRD_PARTY_LICENSES.md` beside `LICENSE` | `scripts/ci/test-install-scripts.sh` (`test:install-scripts`) |
| deb, rpm (server, woven, update helper) | `/usr/share/doc/<package>/THIRD_PARTY_LICENSES.md` | `scripts/ci/test-nfpm-packages.sh` (`test:nfpm-deb`, `test:nfpm-rpm`) |
| zips (`install.ps1` also copies it next to the binary) | zip root | `scripts/ci/test-windows-packaging.ps1` (`test:windows-packaging`) |
| NSIS setups | install directory, beside the binaries | `scripts/ci/tests/package-nsis.sh` (setup size grows with the file) |
| server image | `/licenses/THIRD_PARTY_LICENSES.md` | `docker-build.sh` stages it into the build context |

The Woven bundle ships the Woven packages, which carry the file themselves.

## SBOM and release features

`release:sbom` runs `scripts/ci/assert-release-features.sh`, which fails when `cargo tree -e normal,build,features` of any shipped crate enables `test-keys`, when `gw-server` enables `demo` or `test-support` or pulls `gw-testkit`, or when the x86_64 `gw-verify keys` does not print the IDs in `keys/release-signing*.pub`. It then runs `scripts/ci/sbom.sh generate`: `cargo cyclonedx --spec-version 1.6 --target all` gives one SBOM per shipped crate (cargo-cyclonedx cannot merge), and `pnpm sbom --lockfile-only` the web SBOM (`@cyclonedx/cyclonedx-npm` does not read pnpm projects). `release:sbom-validate` checks every file against the CycloneDX 1.6 schema with `cyclonedx-cli` (image pinned by digest)

## Server image tags

`scripts/ci/docker-build.sh` builds `linux/amd64` and `linux/arm64` in a throwaway docker-container builder (`moby/buildkit` pinned by digest) against the TLS dind service, from a staged context with every mtime and the image timestamps set to `SOURCE_DATE_EPOCH`

- `develop`: `:develop` only, pushed while the commit is still the head of `develop`, so a late older pipeline cannot move it back
- Release `X.Y.Z`: pushed by digest, then tagged `:X.Y.Z` and `:latest-vX`. When `:X.Y.Z` exists, its two platform digests must equal the new build (a rerun is a no-op), otherwise the job fails and no tag moves. A pre-release gets only its own tag
- Attestations: provenance `mode=max` and an SBOM from `docker/buildkit-syft-scanner` (pinned by digest). If the build or push with them fails, the job retries once without them and says so in the log
- The digest goes to `image-digest.txt`, a release file that `container:scan` and the dry run read
- These tags are in the GitLab registry. A release is also copied to `ghcr.io/rwobig93/gameweaver` ([Server image on GHCR](release.md#server-image-on-ghcr))
- Release notes, asset links and the compose example name the image by version tag, not by digest. Only the pipeline keeps a version tag immutable (the check above); the registry does not. Whoever needs a content address takes the reference from `image-digest.txt`

## Rpm signing

The rpms of a release are signed in `release:rpm-woven` and `release:rpm-server` with the GPG key in `keys/rpm-signing.asc` (RSA 4096, key ID `6AE0C302FC40B443`). `scripts/ci/package-nfpm.sh` decodes `GW_RPM_SIGNING_KEY` (base64 of the armored secret key) into a private temporary directory that is deleted on exit, and nfpm reads the passphrase from `NFPM_RPM_PASSPHRASE`; `REQUIRE_SIGNED_RPM=1` fails a build without the key. Every package installs the public key under `/usr/share/gameweaver/rpm-gpg/` and imports it after the install transaction ([linux-packaging.md](linux-packaging.md#rpm-signatures)). Debs are not signed; `SHA256SUMS` and its signature cover them

## Develop pipelines

Develop builds the same files unsigned, with the version `0.0.0-dev.<commit>` and unsigned rpms. With the CI variable `DEV_SIGNING=1` set for a pipeline, `dev:sign-woven-bundle` and `dev:sign` sign with a throwaway key made in the job and ship its public half as `dist/dev-signing/*.pub`. Release binaries trust neither, so a develop server reports its bundle `invalid`, which is expected. Develop snapshot setups (`0.0.0-dev.<commit>`) are in the develop bundle like every other develop package, so a develop server can push a matching Woven setup to Windows hosts

## Test locally

```bash
bash scripts/ci/check-environment-scope.sh
bash scripts/ci/sign.sh --test-key temp/sign-test <file>                  # throwaway key, never trusted
GW_VERSION=1.2.3 bash scripts/ci/assert-release-features.sh
GW_IMAGE=localhost:5000/gw/server GW_BUILDX_DRIVER_OPTS=network=host GW_VERSION=1.2.3 bash scripts/ci/docker-build.sh
```

## Container registry cleanup

Image tags in `$CI_REGISTRY_IMAGE/<image>`:

- `develop` - one tag per image, overwritten by every develop pipeline, never versioned
- `X.Y.Z` - immutable release tag, optionally with a pre-release suffix such as `0.2.0-rc.1`
- `latest-v<major>` - moves to the newest release of that major, such as `latest-v0`

The project cleanup policy is applied by `scripts/setup-gitlab-project.sh` (see [ci.md](ci.md)): it runs daily and deletes every tag older than one day except `develop`, `latest-v[0-9]+` and semver release tags; `keep_n` is unset so only the keep rule decides
Patterns are RE2 and match the whole tag name; GitLab itself always keeps a tag named `latest`
Read with the GitLab API on 2026-12-29, the policy of the project is disabled (`enabled: false`), so no tag is removed until it is enabled

Cleanup policies delete tags only. Overwriting `develop` leaves the previous manifest untagged, and its layers stay on storage until the registry garbage collects them

### Untagged manifests (instance admin)

GitLab 19.0 and later enables the registry metadata database in `prefer` mode for new installs; online garbage collection then deletes untagged, unreferenced manifests and layers after about 24 hours with no action needed. An instance upgraded from an older install keeps its previous setting

Check as an admin on the GitLab host:

```sh
grep -n "registry\['database'\]" /etc/gitlab/gitlab.rb
gitlab-ctl registry-database migrate status
```

If the database is not enabled, enable it (requires a registry database and a metadata import, see the GitLab "Container registry metadata database" admin guide) with this in `/etc/gitlab/gitlab.rb`, then run `gitlab-ctl reconfigure`:

```ruby
registry['database'] = { 'enabled' => 'prefer', 'host' => '<db host>', 'port' => 5432, 'user' => '<db user>', 'password' => '<db password>', 'dbname' => '<db name>' }
```

Fallback while the database is off: offline garbage collection removes untagged manifests, stops the registry briefly, so run it in a quiet window, for example weekly:

```sh
gitlab-ctl registry-garbage-collect -m
```

Back to the [developer guide](README.md).
