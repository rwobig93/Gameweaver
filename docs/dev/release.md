# Release

## Server image

`packaging/docker/Dockerfile.server` builds the server image from prebuilt static musl binaries (`dist/<amd64|arm64>/gw-server`) and the signed Woven bundle (`woven-bundle/`); nothing is compiled in the image. The pipeline job `package:docker` builds both platforms, the amd64 image is the validated one. Design points:

- Base `gcr.io/distroless/static-debian12:nonroot` pinned by index digest in the `FROM` line; refresh it with `scripts/ci/pin-images.sh update` (entry `DISTROLESS_IMAGE` in `ci/image-pins.env`, [ci.md](ci.md#image-pinning)); `container:scan` checks the pushed image for High and Critical findings with a fix ([ci.md](ci.md#container-scans))
- Runs as uid 65532 with no shell. The bundle layer is root-owned, directories 0755 and files 0644 (the staging script sets the modes first, a numeric `--chmod` would also change the directories), and sits before the binary layer so both platforms share it. `/data` is created owned by 65532
- `GW_INSTALL_KIND=docker` selects the bundle location `/usr/share/gameweaver/woven-bundle/` and makes self-update answer 409 (see [architecture.md](architecture.md#self-update)). Environment sets `GW__HTTP__BIND=0.0.0.0:8080` and `GW__PATHS__DATA_DIR=/data`; the entrypoint reads `/config/server.toml` when present rather than requiring it
- The health check runs `gw-server healthcheck` against plain HTTP on 127.0.0.1:8080, so built-in TLS breaks it
- The Docker socket is never mounted anywhere: the server starts no containers and the socket is root on the host
- `compose.example.yaml` pulls `ghcr.io/rwobig93/gameweaver:${GAMEWEAVER_VERSION}` and stops with a message when the variable is unset. The reader sets it to a release in `.env`, so the file holds no version and no release step has to stamp it
- The `org.opencontainers.image.source` label names the GitHub repository, which is how GHCR links the package to it
- The build context is deny-by-default (`Dockerfile.server.dockerignore`, which BuildKit reads next to the Dockerfile)
- `just docker-build` (`scripts/docker-build-local.sh`) builds one architecture from a local binary and bundle for testing; an unsigned bundle is reported `invalid` by the server. Users: [install-server-docker.md](../user/install-server-docker.md)

## Container registry cleanup

Image tags in `$CI_REGISTRY_IMAGE/<image>`:

- `develop` - one tag per image, overwritten by every develop pipeline, never versioned
- `X.Y.Z` - immutable release tag, optionally with a pre-release suffix such as `0.2.0-rc.1`
- `latest-v<major>` - moves to the newest release of that major, such as `latest-v0`

The project cleanup policy is applied by `scripts/setup-gitlab-project.sh` (see [ci.md](ci.md)): it runs daily and deletes every tag older than one day except `develop`, `latest-v[0-9]+` and semver release tags; `keep_n` is unset so only the keep rule decides
Patterns are RE2 and match the whole tag name; GitLab itself always keeps a tag named `latest`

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

## Windows zips

`scripts/ci/package-zip.ps1 -Component <c> -Target <t> -Version <v> -VerifierDir <dir> [-WovenBundle <dir>]` builds `gameweaver-<component>-<version>-<target>.zip` from the release binaries and stamps `install.ps1` with the version, registry location, package name, both release keys and the hash and size of the Windows `gw-verify.exe` of both targets. The server zip needs the signed Woven bundle (`REQUIRE_SIGNED_BUNDLE=1` also demands its signature). Layout and verification: [windows-packaging.md](windows-packaging.md).

## Linux release builds

The web bundle is built once (`web:build`, `scripts/ci/build-web.sh`) and passed as an artifact, because `gw-server` embeds `web/dist`. `scripts/ci/build-linux.sh <target> [--smoke | --profile <dist|snapshot>]` then builds `gw-server`, `gw-woven`, `gw-shim`, `gw-update-helper` and `gw-verify` for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` into `dist/<target>/` (job layout: [ci.md](ci.md#build)). Only x86_64 is validated; aarch64 is best effort and does not block a release

- Version: `scripts/ci/set-version.sh [<version>]` rewrites the workspace version in `Cargo.toml`, the workspace entries in `Cargo.lock` (so `--locked` holds) and `web/package.json` in the working tree only; git keeps `0.0.0`. The version is the argument, `$GW_VERSION`, the first line of a `VERSION` file in the repository root, or `0.0.0-dev+<short commit>` on develop and merge requests. `gw-server version` prints it
- Reproducibility settings: `--locked`, `RUSTFLAGS` with `--remap-path-prefix` for the checkout, cargo home and rustup home, `SOURCE_DATE_EPOCH` from the commit time, `CARGO_INCREMENTAL=0`, the `dist` profile (thin LTO, 16 codegen units, stripped), and no cache in the release job (`build:linux-release` on `main`, pinned image `$PIPELINE_IMAGE_DIGEST`). Develop snapshots use the `snapshot` profile (optimised third-party crates, workspace crates at `opt-level = 1`, no LTO) and merge request builds the unoptimised `smoke` profile ([ci.md](ci.md#build))
- Dependency metadata: develop and release builds use `cargo auditable zigbuild`, which embeds the dependency list in each binary. Read it with `rust-audit-info <binary>` or scan it with `trivy rootfs <dir>`. Merge request builds skip it
- TLS: aws-lc is built from the bundled sources without CPU jitter entropy (`AWS_LC_SYS_NO_JITTER_ENTROPY=1`, also in `.cargo/config.toml`). Run cargo from the repository root, and the script fails when the build tree holds jitterentropy objects
- Checks in the job log: every file is static (`file`), each size and SHA-256 is printed, `gw-server version` matches the stamped version and `gw-verify keys` prints the version and both release key IDs (x86_64 runner only)
- Artifacts: one `dist-<target>` artifact per matrix job, kept for one week, so GitLab's 100 MB artifact limit applies to the five binaries together; check the sizes in the log when adding a crate
- Reproducibility of `gw-woven` between two builds of one commit is best effort and not measured yet; compare the printed SHA-256 of two runs and record any difference here

## Windows release builds

`scripts/ci/build-windows.ps1 -Target <triple> [-Version <v>] [-BuildProfile <dist|snapshot>]` builds `gw-server.exe`, `gw-woven.exe`, `gw-shim.exe`, `gw-update-helper.exe` and `gw-verify.exe` for `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` into `dist\<target>\`, from the `web:build` artifact (the runner needs no Node). The jobs `build:windows` and `package:woven-windows-zip` run on `develop` and `main` pushes ([ci.md](ci.md#windows-runner)). Only x64 is validated; arm64 is best effort and does not block a release

- Version: `GwVersion::Set` in `scripts/lib/common.ps1` ports `set-version.sh` for `Cargo.toml` and `Cargo.lock` (the web bundle is already built). Resolution order: `-Version`, `$env:GW_VERSION`, the first line of the `VERSION` file in the repository root (written by the release preparation job on `main`), then `0.0.0-dev+<short commit>`. The stamped version is also written to `dist\windows-version.txt`
- Reproducibility settings match the Linux build: `--locked`, the `dist` profile on `main` and in the dry run (`snapshot` on `develop`), `CARGO_INCREMENTAL=0`, `SOURCE_DATE_EPOCH` from the commit time and path remapping through `CARGO_ENCODED_RUSTFLAGS` (checkout, cargo home and rustup home). On `main` the job starts from a clean workspace (`GIT_CLEAN_FLAGS: -ffdx`); on `develop` `target\` is kept
- Parallel targets: the x64 and arm64 jobs use the resource group `windows-build-<target triple>`, so the two Windows runners build one target each; the `dist` profile uses thin LTO with 16 codegen units (owner decision) ([ci.md](ci.md#pipeline-time-budget))
- Dependency metadata: `cargo auditable build` embeds the dependency list in each binary (`cargo-auditable` preflight tool)
- TLS: aws-lc builds from the bundled sources without CPU jitter entropy (`AWS_LC_SYS_NO_JITTER_ENTROPY=1`); the script fails when the build tree holds jitterentropy objects. x64 assembles with NASM and arm64 with clang-cl (the `aws-lc-rs` preflight feature)
- Checks in the job log: size and SHA-256 of every file; on x64, `gw-woven.exe version` must print the stamped version and `gw-verify.exe keys` both release key IDs
- Checkers: `gw-verify.exe` is also copied to `dist\gw-verify-<target>.exe`. `package:woven-windows-zip` needs both build jobs and runs `package-zip.ps1 -Component woven -VerifierDir dist`, so the x64 and arm64 Woven zips carry byte-identical `install.ps1` files. The zip version replaces `+` with `.` (zip names allow no build metadata). The server zips are packaged after the Woven bundle is signed
- Runner prerequisites: the Windows runner needs the MSVC x64 and ARM64 build tools (installed once by the owner, see [ci.md](ci.md#windows-runner)); the preflight installs Rust, NASM, LLVM and `cargo-auditable` on demand
- Manual smoke (not automated): run `gw-server.exe` from a build, open its HTTPS or HTTP address in a browser and check that the web interface loads; the SPA is embedded in the binary

## Windows installers (NSIS)

`scripts/ci/package-nsis.sh <server|woven> <version> [--woven-bundle <dir>]` builds `gameweaver-<component>-<version>-<x86_64|aarch64>-setup.exe` with `makensis` on the Linux runner; the Woven setups come from `package:nsis-woven` ([ci.md](ci.md#windows-installers)). Install flow, switches and exit codes: [windows-packaging.md](windows-packaging.md#nsis-installers).

- NSIS version: the pipeline image builds NSIS 3.13 from source with the Windows stubs and plugins (`NSIS_VERSION` in `ci/tool-versions.env`, which the preflight warns on when it differs). The hard minimum is 3.11 (`NSIS_MIN_VERSION`): older releases create the plugins temp dir under `%WINDIR%\Temp`, where a local user can win a race against an elevated or SYSTEM installer (CVE-2025-43715). `linux-preflight.sh makensis` fails below it on every pipeline. Bump both values with the image
- Plugins: only those NSIS ships (`nsExec`, `System`, `nsDialogs`); no third-party plugin is downloaded or pinned
- Versions: a release `X.Y.Z` and a develop snapshot `0.0.0-dev.<commit>` (the `+` of the stamped version becomes `.`) build; any other pre-release builds nothing, so a pre-release bundle has no `nsis` entries
- Reproducibility: every staged file gets `SOURCE_DATE_EPOCH` (default the commit time), and two builds of the same inputs give identical bytes (checked in `scripts/ci/tests/package-nsis.sh`)
- Setups are not code signed: SmartScreen warns, and users verify `SHA256SUMS` and its signature first ([install-server-windows.md](../user/install-server-windows.md#install-with-the-setup-program))

## Linux tarballs

`scripts/ci/package-tarball.sh <server|woven> <target> <version> --verifier-dir <dir> [--woven-bundle <dir>]` builds `gameweaver-<component>-<version>-<target>.tar.gz` from the release binaries (`target/<target>/release`, or `--bin-dir`) and stamps `install.sh` with the version, registry location, package name, both release keys and the hash and size of the Linux `gw-verify` of both targets (`gameweaver-verify-<version>-<target>` files in the verifier dir). The server tarball needs the signed Woven bundle (`REQUIRE_SIGNED_BUNDLE=1` also demands its signature). Layout and verification: [linux-packaging.md](linux-packaging.md).

## Packaging, signing and SBOM

`.gitlab/ci/package.yml` turns the build outputs into a release on `develop` and `main` pushes. Job order and the variable policy: [ci.md](ci.md#packaging-and-signing). Every packaging and signing job succeeds without output on a `main` push without `VERSION`

0. `package:licenses` (`scripts/ci/licenses.sh`) writes `THIRD_PARTY_LICENSES.md` once per pipeline (artifact for one day); every package job below needs it and ships it ([Third-party licences](#third-party-licences))
1. Wave 1, the Woven inputs: Woven tarballs, Woven and update-helper debs and rpms (`scripts/ci/package-linux.sh woven`), Woven zips and Woven setups
2. `package:woven-bundle` (`scripts/ci/make-woven-bundle.sh`) copies them into `woven-bundle/` with the stamped `install.sh` (from the x86_64 Woven tarball) and `install.ps1` (from the x64 Woven zip), the four checkers as `gameweaver-verify-<version>-<target>[.exe]`, and writes `woven-bundle.json`. It fails when an artifact is missing, when the other-arch archives carry a different install script, or when a stamped checker hash differs from the bundled checker or the copy next to the script. The log prints every file, the manifest SHA-256 and the bundle size
3. `release:sign-woven-bundle` signs `woven-bundle.json` and verifies it against `keys/release-signing.pub`
4. Wave 2, the server packages, each with the bundle and its signature: server tarballs, debs, rpms, zips, setups and the image
5. `release:assemble` (`scripts/ci/collect-release.sh`, `make-manifest.sh`, `checksums.sh`) gathers `dist/release/`, checks that every tarball and zip carries the bundled `install.sh`/`install.ps1`, checker and `woven-bundle.json` byte for byte and that binaries and scripts carry the right [addresses](#two-manifests-and-the-addresses-they-use), writes `manifest.json` and `manifest-github.json` (their Woven entries must equal the bundle's) and `SHA256SUMS`, and prints every file size
6. `release:sign` signs `SHA256SUMS` and both manifests; the log shows the SHA-256, size and version of what was signed and the `SHA256SUMS` content

### Third-party licences

`scripts/ci/licenses.sh` generates `THIRD_PARTY_LICENSES.md` in `package:licenses`: the Rust crates of the release dependency graph (cargo-about, configured in `packaging/licenses/about.toml`, all four targets, no build-only or dev-only crates) and the production web packages (`pnpm licenses list --prod --json`), rendered by `packaging/licenses/render.mjs` with every licence text and the components under it. The file is not committed. The job fails when a crate or package has a licence outside the `deny.toml` allow list (plus the web-only extras in `packaging/licenses/policy.json`: Unlicense and OFL-1.1), when it has none, or when the `about.toml` accepted list drifts from `deny.toml`. cargo-about is pinned in `ci/tool-versions.env` (`ABOUT_VERSION`, `ABOUT_SHA256_X86_64_LINUX_MUSL`); the job downloads that release and checks its hash.

Every package carries the file; the package scripts refuse to build without it (`GW_THIRD_PARTY_LICENSES` overrides the default `dist/THIRD_PARTY_LICENSES.md`):

| Package | Location | Proven by |
| --- | --- | --- |
| tarballs | `THIRD_PARTY_LICENSES.md` beside `LICENSE` | `scripts/ci/test-install-scripts.sh` (`test:install-scripts`) |
| deb, rpm (server, woven, update helper) | `/usr/share/doc/<package>/THIRD_PARTY_LICENSES.md` | `scripts/ci/test-nfpm-packages.sh` (`test:nfpm-deb`, `test:nfpm-rpm`) |
| zips (`install.ps1` also copies it next to the binary) | zip root | `scripts/ci/test-windows-packaging.ps1` (`test:windows-packaging`) |
| NSIS setups | install directory, beside the binaries | `scripts/ci/tests/package-nsis.sh` (setup size grows with the file) |
| server image | `/licenses/THIRD_PARTY_LICENSES.md` | `docker-build.sh` stages it into the build context |

The Woven bundle ships the Woven packages, which carry the file themselves.

### Release files

| File | Content |
| --- | --- |
| `gameweaver-<server\|woven>-<v>-<target>.tar.gz`, `.zip` | archives with `install.sh` or `install.ps1` and the checker |
| `gameweaver-<server\|woven\|update-helper>-<v>-<arch>.deb`, `.rpm` | packages; rpms carry an OpenPGP signature |
| `gameweaver-<server\|woven>-<v>-<arch>-setup.exe` | NSIS setups (X.Y.Z releases and develop snapshots only) |
| `gameweaver-verify-<v>-<target>[.exe]` | the four checkers the install scripts are stamped with |
| `woven-bundle.json`, `.minisig2` | the bundle manifest the server packages carry |
| `manifest.json`, `.minisig2` | the update manifest (scope `release`) with generic registry URLs |
| `manifest-github.json`, `.minisig2` | the same manifest with GitHub URLs; not in `0.1.0` and develop snapshots |
| `sbom-rust-<crate>.cdx.json`, `sbom-web.cdx.json` | CycloneDX 1.6 SBOMs |
| `RPM-GPG-KEY-gameweaver` | the rpm signing public key (`keys/rpm-signing.asc`) |
| `image-digest.txt` | `<image>@sha256:<index digest>` of the server image |
| `<artifact>-metadata.json` | runner provenance statements (SLSA, `RUNNER_GENERATE_ARTIFACTS_METADATA`) |
| `SHA256SUMS`, `SHA256SUMS.minisig2` | hashes of every file above and their signature |

File names of a release use `A-Z a-z 0-9 . _ -` only and do not end in a period: GitHub renames other assets, and the signed hashes and URLs would then name a missing file. `release:assemble` and the publishing scripts refuse such a name (`check_release_names`); a snapshot may also use `+`

`min_version_allowed` of every manifest comes from `release/min-version` (a version floor, never above the release; a develop snapshot uses its own version). `released_at` is the commit time, so a rerun writes the same bytes. Record the bundle size and every server package size here after the first release

### Two manifests and the addresses they use

Every release is published on GitLab and on GitHub with the same files, so each place holds both manifests. `make-manifest.sh` writes them from the same entries: only the start of the artifact URLs and `notes_url` differ

| File | Artifact URLs | `notes_url` | Read by |
| --- | --- | --- | --- |
| `manifest.json` | `<registry>/gameweaver/<version>/<file>` | GitLab release page | `0.1.0` installs, later releases when GitHub gives no answer, and servers whose `updates.manifest_url` is set to GitLab |
| `manifest-github.json` | `https://github.com/<repository>/releases/download/v<version>/<file>` | GitHub release page | every later release by default |

`<repository>` is `GW_GITHUB_REPOSITORY` (`release.yml`). What each pipeline builds with:

| | `main` | Release dry run | Develop snapshot |
| --- | --- | --- | --- |
| Update check baked into `gw-server` (`GW_UPDATE_MANIFEST_URL`) | `https://github.com/<repository>/releases/latest/download/manifest-github.json` | `<registry>/gameweaver-dryrun-latest/stable/manifest.json` | none |
| Its fallback (`GW_UPDATE_FALLBACK_MANIFEST_URL`) | `<registry>/gameweaver-latest/stable/manifest.json` | none | none |
| Address stamped into `install.sh` and `install.ps1` | `https://github.com/<repository>/releases/download` (`GW_DOWNLOAD_BASE`) | `<registry>` | `<registry>` |
| Its fallback, stamped next to it | `<registry>` | none | none |
| `manifest-github.json` | yes | yes, signed with the test key and uploaded to `gameweaver-dryrun` only | no |

- The install scripts know both layouts: a base that ends in `/releases/download` gives `<base>/v<version>/<file>`, any other `<base>/<package>/<version>/<file>`. `GW_DOWNLOAD_BASE` is set in the `main` rule of `.package-rules` (`package.yml`) and of `.windows-release-rules` (`windows.yml`), and the packaging scripts ignore it for any package but `gameweaver`. Do not use `GW_REGISTRY_BASE` for this: it would also move the URLs of `manifest.json`
- When a server asks the fallback, and when it must not: [security.md](security.md#fallback-address-of-the-update-check)
- `release:assemble` fails when a `gw-server` or an install script carries another address than the table says, or one where the table says none ([latest pointer](#latest-pointer))
- `check_release_dir` (`scripts/lib/publish.sh`) fails before anything is published when a manifest is missing, is for another version, has a URL outside its own address, lists a file with a hash or size that `SHA256SUMS` and the directory do not have, or is not signed, and when the two manifests disagree on anything but their addresses

### Verify a release

```bash
minisign -Vm SHA256SUMS -x SHA256SUMS.minisig2 -p keys/release-signing.pub
sha256sum --check --ignore-missing SHA256SUMS
rpm --import RPM-GPG-KEY-gameweaver && rpm -K gameweaver-server-<v>-x86_64.rpm
docker buildx imagetools inspect "$(cat image-digest.txt)"   # both platforms and the attestations
```

### Develop pipelines

Develop builds the same files unsigned, with the version `0.0.0-dev.<commit>` and unsigned rpms. With the CI variable `DEV_SIGNING=1` set for a pipeline, `dev:sign-woven-bundle` and `dev:sign` sign with a throwaway key made in the job and ship its public half as `dist/dev-signing/*.pub`. Release binaries trust neither, so a develop server reports its bundle `invalid`, which is expected. Develop snapshot setups (`0.0.0-dev.<commit>`) are in the develop bundle like every other develop package, so a develop server can push a matching Woven setup to Windows hosts

### Rpm signing

The rpms of a release are signed in `release:rpm-woven` and `release:rpm-server` with the GPG key in `keys/rpm-signing.asc` (RSA 4096, key ID `6AE0C302FC40B443`). `scripts/ci/package-nfpm.sh` decodes `GW_RPM_SIGNING_KEY` (base64 of the armoured secret key) into a private temporary directory that is deleted on exit, and nfpm reads the passphrase from `NFPM_RPM_PASSPHRASE`; `REQUIRE_SIGNED_RPM=1` fails a build without the key. Every package installs the public key under `/usr/share/gameweaver/rpm-gpg/` and imports it after the install transaction ([linux-packaging.md](linux-packaging.md#rpm-signatures)). Debs are not signed; `SHA256SUMS` and its signature cover them

### Server image tags

`scripts/ci/docker-build.sh` builds `linux/amd64` and `linux/arm64` in a throwaway docker-container builder (`moby/buildkit` pinned by digest) against the TLS dind service, from a staged context with every mtime and the image timestamps set to `SOURCE_DATE_EPOCH`

- `develop`: `:develop` only, pushed while the commit is still the head of `develop`, so a late older pipeline cannot move it back
- Release `X.Y.Z`: pushed by digest, then tagged `:X.Y.Z` and `:latest-vX`. When `:X.Y.Z` exists, its two platform digests must equal the new build (a rerun is a no-op), otherwise the job fails and no tag moves. A pre-release gets only its own tag
- Attestations: provenance `mode=max` and an SBOM from `docker/buildkit-syft-scanner` (pinned by digest). If the build or push with them fails, the job retries once without them and says so in the log
- The digest goes to `image-digest.txt`, a release file that `container:scan` and the dry run read
- These tags are in the GitLab registry. A release is also copied to `ghcr.io/rwobig93/gameweaver` ([Server image on GHCR](#server-image-on-ghcr))
- Release notes, asset links and the compose example name the image by version tag, not by digest. Only the pipeline keeps a version tag immutable (the check above); the registry does not. Whoever needs a content address takes the reference from `image-digest.txt`

### SBOM and release features

`release:sbom` runs `scripts/ci/assert-release-features.sh`, which fails when `cargo tree -e normal,build,features` of any shipped crate enables `test-keys`, when `gw-server` enables `demo` or pulls `gw-testkit`, or when the x86_64 `gw-verify keys` does not print the IDs in `keys/release-signing*.pub`. It then runs `scripts/ci/sbom.sh generate`: `cargo cyclonedx --spec-version 1.6 --target all` gives one SBOM per shipped crate (cargo-cyclonedx cannot merge), and `pnpm sbom --lockfile-only` the web SBOM (`@cyclonedx/cyclonedx-npm` does not read pnpm projects). `release:sbom-validate` checks every file against the CycloneDX 1.6 schema with `cyclonedx-cli` (image pinned by digest)

### Test locally

```bash
bash scripts/ci/check-environment-scope.sh
bash scripts/ci/sign.sh --test-key temp/sign-test <file>                  # throwaway key, never trusted
GW_VERSION=1.2.3 bash scripts/ci/assert-release-features.sh
GW_IMAGE=localhost:5000/gw/server GW_BUILDX_DRIVER_OPTS=network=host GW_VERSION=1.2.3 bash scripts/ci/docker-build.sh
```

## Self-update compatibility

A server rolls back by starting the previous version on a database restored from the pre-update snapshot, so the previous version must be able to restore it:

- The first release that can update itself must already contain the database restore code (`updates::db_restore`, run by `updates::self_update::prepare_boot` before migrations). Never ship self-update before restore
- Every release must read the update records of newer releases (`gw-update` `records.rs`: `update-request.json`, the helper's published status, `health.json`, `restore.json`). Add fields only with `#[serde(default)]`, never rename or remove one, and bump `RECORD_SCHEMA` only together with a reader for the old schema
- The update check URL and its fallback are compiled in from `GW_UPDATE_MANIFEST_URL` and `GW_UPDATE_FALLBACK_MANIFEST_URL` at build time ([addresses](#two-manifests-and-the-addresses-they-use)). The first is only the default of `updates.manifest_url`: an update changes the default, never a value an admin has set, and a set value is asked without the fallback. A build without them checks only after an admin sets one
- `0.1.0` has the `gameweaver-latest` address compiled in and finds the previous package only behind registry URLs. Later releases have it compiled in as the fallback. Keep the pointer published, and keep registry URLs in `manifest.json`
- Every release manifest lists the `update-helper-deb` and `update-helper-rpm` artifacts next to the server packages, and each release keeps its packages, `SHA256SUMS` and `SHA256SUMS.minisig2` next to each other: the server stages the installed release's package from there so the helper can roll back a package install. On GitHub they must be assets of the same `v<version>` release, so never remove assets from an older release

## Release keys

Releases are signed with minisign 2 SLH-DSA-SHA2-128s keys, and every binary embeds the current and the next public key from `keys/`. The key slots, offline generation, CI storage, rotation, the compromise playbook and the test keys are in [release-keys.md](release-keys.md); how the keys are checked is in [security.md](security.md#update-signing)

## Versioning and release notes

`release:prepare` (`.gitlab/ci/release.yml`, stage `.pre`, `main` pushes only) runs `scripts/ci/release-prepare.sh`, which calls `scripts/ci/next-version.sh` and then `scripts/ci/release-notes.sh`. Both use [git-cliff](https://git-cliff.org) with `cliff.toml`; the version is pinned in `ci/tool-versions.env` and checked by the preflight (`git-cliff`). Nothing is committed back to `main`: the version comes from tags and commits, and `Cargo.toml` keeps `0.0.0`

### Version rules

The base is the highest strict `vMAJOR.MINOR.PATCH` tag reachable from `HEAD`; pre-release tags and other tags are ignored. Every commit on `main` counts because merges are fast-forward only. With no release tag the first version is `0.1.0`

| Commit | Bump |
| --- | --- |
| `feat` | minor |
| `fix`, `perf`, `revert` | patch |
| `!` before the colon or a `BREAKING CHANGE` footer | minor while the major version is 0, major from 1.0.0 |
| `docs`, `chore`, `ci`, `build`, `test`, `refactor`, `style` | none, and not listed in the notes (a breaking one is kept) |
| not a conventional commit | ignored |

Before 1.0.0 `cliff.toml` has `breaking_always_bump_major = false`; set it to `true` in the v1.0.0 release commit so later breaking changes bump the major version. With nothing releasable since the latest tag the job succeeds and writes no `VERSION`, so the release jobs must skip when the file is absent. Re-running the pipeline of an already tagged commit also finds nothing to release, so the publishing job must be idempotent on the tag

### Handover to later jobs

`release:prepare` publishes these files as its artifact (kept for one week) in the repository root:

| File | Content |
| --- | --- |
| `VERSION` | the next version without a leading `v`, one line, for example `0.2.0`; absent when nothing is releasable |
| `RELEASE_NOTES.md` | the notes of this release without a title, for the release description; an "Upgrade notes" section comes first when a commit has an `Upgrade-Note:` footer |
| `CHANGELOG.md` | every release, newest first; published as a release asset, never committed |

A job reads them with `needs: [{job: release:prepare, artifacts: true, optional: true}]`; `optional: true` keeps the job valid in pipelines where `release:prepare` does not run (merge requests and `develop`). `web:build` and the Linux build jobs already do this, and `scripts/ci/set-version.sh` stamps the version from `VERSION` when it exists, otherwise `0.0.0-dev+<commit>`. The Windows build jobs and the packaging and publishing jobs use the same `needs` entry and read `VERSION` from the repository root (Windows: `GwVersion` in `scripts/lib/common.ps1` and `scripts/ci/build-windows.ps1`). A job that needs the notes or must skip without a release checks that `VERSION` exists

### Notes and changelog

- Sections in order: Breaking changes, What's new (`feat`), Fixes (`fix`, `revert`), Improvements (`perf`). Every entry starts with its category, the commit scope (`general` without one), and the first letter of the text is capitalised. Each section is sorted by category, oldest first within one. Every releasable commit is listed, `fix(ci)` and similar included
- A `Release-Note:` footer replaces the subject, so the notes read well for users; see [CONTRIBUTING.md](../../CONTRIBUTING.md#release-notes)
- When the GitLab API run that links merge requests fails, `release-notes.sh` logs a warning with git-cliff's error (token masked) and writes the notes and changelog again without the links
- An `Upgrade-Note:` footer adds a line to the "Upgrade notes" section at the top of `RELEASE_NOTES.md`
- Commit text is untrusted. `<` is escaped (`&lt;`) so a commit cannot put HTML into the release page; GitLab also sanitises release descriptions, which is not relied on
- Merge request links (`!123`) need the GitLab API: set the masked CI variable `GITLAB_TOKEN` (read-only API scope) on the project. It exists since 2026-12-21 (project access token "release-notes (read_api)", Reporter role; protected, masked, hidden, all environments) and expires 2027-12-21: rotate it before then. Without it no API call is made and entries have no links. The API address and project come from the CI variables `CI_API_V4_URL`, `CI_PROJECT_NAMESPACE` and `CI_PROJECT_NAME`, never from a committed file; without an address git-cliff would send the token to gitlab.com, so the script sets all of them or none

### Test locally

```bash
bash scripts/ci/tests/release-versioning.sh   # fixture repositories, no network (CI job release:test-scripts)
GW_OUT_DIR=temp/release bash scripts/ci/release-prepare.sh --no-fetch   # real history, writes to temp/release
```

`GW_REPO` selects another repository and `GW_OUT_DIR` the output directory; by default the files go to the repository root, where git ignores them

## Publishing

`release:publish` (`.gitlab/ci/release.yml`, stage `publish`, `main` pushes only) publishes a release once every packaging and signing job, the audits, the container scan and every lint, test and security job of the pipeline passed: it needs all of them (the lint, test and security jobs through the shared `.publish-gate` list, which `dryrun:publish` uses too), runs on `$PIPELINE_IMAGE_DIGEST` with `resource_group: release` and `interruptible: false`, and holds no signing variable. Every call uses the job token (`CI_JOB_TOKEN`), which acts as the user who merged to `main`. On a `main` push without `VERSION` it succeeds without doing anything. Job layout: [ci.md](ci.md#publishing)

1. `scripts/ci/upload-generic.sh release dist/release CHANGELOG.md` checks the release directory (`SHA256SUMS` lists and matches every file, [both manifests](#two-manifests-and-the-addresses-they-use) are for this version, use their own addresses and agree, and the signatures of all three verify with `keys/release-signing.pub`), then uploads every file to the generic package `gameweaver/<version>`
2. `scripts/ci/create-tag.sh` creates the annotated tag `v<version>` on the pipeline commit and pushes it over https as `gitlab-ci-token`; the token comes from a one-shot git credential helper that reads the variable, so it is never in a URL, an argument or the log
3. `scripts/ci/create-release.sh dist/release CHANGELOG.md` creates the GitLab release with `RELEASE_NOTES.md`, a "Downloads" section and one asset link per file
4. `scripts/ci/upload-generic.sh latest dist/release` moves the latest pointer to the new `manifest.json` and its signature

Then `release:github` publishes the same release on GitHub ([GitHub release](#github-release)). **Update checks see the new release only after `release:github` passed**, unless GitHub gives no answer and they ask GitLab. When it fails, the pipeline fails: the release is on GitLab, but installs that reach GitHub are not offered it until the job is retried

Every curl call uses `--fail-with-body`, passes the token header from a private file with `--header @file`, never uses `-v` and does not follow redirects. JSON is handled with node, because the pipeline image has no jq

### Generic registry layout

`<registry>` is `$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic`. The paths are built in `scripts/lib/publish.sh`, `scripts/lib/package.sh` and the stamped install scripts

| Path | Content |
| --- | --- |
| `<registry>/gameweaver/<version>/<file>` | every release file (the table in [Release files](#release-files)) and `CHANGELOG.md`; immutable |
| `<registry>/gameweaver-latest/stable/manifest.json`, `.minisig2` | the newest release's `manifest.json` and signature, which `0.1.0` installs check and later ones ask when GitHub gives no answer; `manifest-github.json` is not here |
| `<registry>/gameweaver-dev/0.0.0-dev.<commit>/<file>` | develop snapshots, deleted after 7 days |
| `<registry>/gameweaver-dryrun/<version>/<file>`, `gameweaver-dryrun-latest/stable/` | release dry run uploads, deleted after 7 days |

The checker names and path `<registry>/gameweaver/<version>/gameweaver-verify-<version>-<target>` (`.exe` on Windows) are a stable contract: install scripts of every older release download their own checker from there when no matching copy is next to them. Never rename the checkers or move releases to another package or path

### Release page

The release is named `Gameweaver <version>`. Its description is `RELEASE_NOTES.md` followed by a "Downloads" section: every server package includes the Woven bundle of the same version, the file groups, how to check the files with the `gameweaver-verify-<version>-<target>` checker the install scripts use (minisign 2.0 or newer as the optional independent check) and the server image as `<image>:<version>`, with `latest-v<major>` for an `X.Y.Z` release. `<image>` is the repository of the reference in `image-digest.txt`. `write_release_description` in `scripts/lib/publish.sh` writes the description. Asset links point at the generic registry and are grouped by name prefix:

| Prefix | Files | Link type |
| --- | --- | --- |
| `Linux:` | tarballs, `.deb`, `.rpm` | package |
| `Windows:` | zips, setup programs | package |
| `Checksums and signatures:` | `SHA256SUMS`, `manifest.json`, `manifest-github.json`, `woven-bundle.json`, their `.minisig2`, `RPM-GPG-KEY-gameweaver`, the four checkers | other |
| `SBOM:`, `Provenance:`, `Changelog:` | `*.cdx.json`, `*-metadata.json`, `CHANGELOG.md` | other |
| `Docker image:` | `image-digest.txt`, and a link named after `<image>:<version>` to the project's container registry | image |

Links with plain file names also get a direct asset path, so `<project>/-/releases/permalink/latest/downloads/<file>` resolves to the newest release's file

### GitHub release

`release:github` runs after `release:publish`. It first [copies the server image to GHCR](#server-image-on-ghcr), because the release notes name it, then runs `scripts/ci/publish-github.sh dist/release CHANGELOG.md`. Servers and install scripts read the newest published release on GitHub, so that script makes a release public only when it is complete:

1. Checks the release directory and its signatures, as before the upload to GitLab
2. Pushes `main` and the annotated tag ([GitHub mirror](ci.md#github-mirror)). Without the tag, GitHub would create a lightweight one
3. Finds the release of the tag, or creates it as a draft, which only the repository owner sees
4. Uploads the files that are missing, one at a time, and tries a failed upload again. It deletes what a broken upload left in the draft
5. Reads the list of assets back and compares name, size and SHA-256 of every file
6. Publishes the draft. It becomes the latest release only when it is no pre-release and no newer version is published. The job then checks that the latest release is the right one

The files are the same as on GitLab. The description is the same text with three changes: `(!12)` links the merge request on GitLab, the server image is `ghcr.io/rwobig93/gameweaver:<version>`, and an invisible character after `@` and before the number in `#12` keeps commit text from notifying people on GitHub or linking unrelated issues

**Retry:** retry `release:github` after any failure; it continues with what is missing. When a job says that GitHub limits the rate of requests, wait for the time it names. On a release that is already published the job only checks the files and adds a missing one; it changes neither the files nor the notes. These messages need a decision first:

| Message | Meaning |
| --- | --- |
| `published files are never replaced` | A public file differs from the release on GitLab. Find out why before anything else: servers refuse it, because its hash is signed |
| `is no file of this release` | GitHub renamed an upload, or somebody added a file. Delete the asset on GitHub when you know where it is from |
| `the latest release on GitHub is`, `is the latest release on GitHub although` | The release is public, but another one is marked as the latest. Edit the newest version on GitHub and select **Set as the latest release** |

### Server image on GHCR

Users pull `ghcr.io/rwobig93/gameweaver`. `scripts/ci/copy-image-github.sh dist/release` copies the image there from the GitLab registry, by the digest in `image-digest.txt`, after checking the release directory and its signatures. `docker buildx imagetools` copies between the two registries, so the job needs no dind service and pulls nothing to the runner. The index digest is the same on both, and so are the platform images and attestations; the script reads each tag back and fails when the digest differs

| Tag | Rule |
| --- | --- |
| `X.Y.Z` | written once; a tag with other content fails the job |
| `latest-v<major>` | `X.Y.Z` releases only; moves only to a newer version, judged by the `org.opencontainers.image.version` label of the image it holds, so a backfill or a retried older pipeline leaves it |

Develop and dry-run images stay on GitLab, so GHCR needs no cleanup. The login is `WT_GITHUB_MIRROR_TOKEN` (scope `write:packages`), sent on stdin into a `DOCKER_CONFIG` that the script removes. Retrying is safe

| Message | Meaning |
| --- | --- |
| `release tags are never overwritten` | GHCR holds another image under this version. Find out where it is from before you delete the tag on GitHub |
| `GitLab's registry no longer has` | The image named by the release was deleted on GitLab, for example with its tag. This release cannot be published on GitHub without it |
| `CANNOT BE PULLED WITHOUT A LOGIN` (warning) | The package is private, or GHCR did not answer. The job passes; [make the package public](#make-the-image-package-public) |

#### Make the image package public

Once, after the first copy. A new package of a user account is private, and until it is public nobody can pull the image the release notes name

1. On GitHub, open your profile, then **Packages > gameweaver**
2. Select **Package settings**
3. Under **Danger Zone**, select **Change visibility**, then **Public**, and confirm with the package name. **This cannot be undone**
4. Check from a machine without a GHCR login: `docker buildx imagetools inspect ghcr.io/rwobig93/gameweaver:<version>`

The first copy should be a [backfill](#publish-an-older-release-on-github) from `develop`, so the package is public before `main` publishes the next release

### Publish an older release on GitHub

`release:github-backfill` copies a release that GitLab already has: `0.1.0`, which is older than the mirror, or one whose `release:github` can no longer be retried because its artifacts expired

1. Open **Build > Pipelines > New pipeline**
2. Select the branch `develop` and add the variable `GITHUB_BACKFILL_VERSION` with the version, for example `0.1.0`, without a `v`
3. Follow the job `release:github-backfill`. The lint and test jobs of a web pipeline run too, and the job does not wait for them

`scripts/ci/fetch-release.sh` (`--notes-only` makes just the notes, from the tag, without a token) downloads the files from `gameweaver/<version>`, compares each with the SHA-256 of the registry and verifies `SHA256SUMS` and the signatures. `copy-image-github.sh` then copies the image to GHCR; the GitLab registry must still hold the digest of `image-digest.txt`. It makes the notes again from the commits of the tag with the present `cliff.toml`, so they can differ from the notes on GitLab. `publish-github.sh` then does the steps above; an older version never becomes the latest. Retrying is safe

### Latest pointer

Release builds bake in the default of `updates.manifest_url` and the fallback for it. Both are global variables in `release.yml`:

| Variable | Passed to the build jobs as | Set in |
| --- | --- | --- |
| `GW_RELEASE_MANIFEST_URL` | `GW_UPDATE_MANIFEST_URL` | `build:linux-release`, `build:windows` on `main` |
| `GW_RELEASE_FALLBACK_MANIFEST_URL` | `GW_UPDATE_FALLBACK_MANIFEST_URL` | the `main` rule of the same jobs, so no other pipeline has a fallback |

A missing fallback gives no error at run time, so the pipeline checks it:

- `release:assemble` (`check_baked_manifest_urls` in `scripts/lib/publish.sh`) fails when a variable does not hold the [address of the pipeline](#two-manifests-and-the-addresses-they-use), when a `gw-server` lacks one of its addresses, and when it carries one it must not have: a fallback in a dry run, any address in a develop snapshot
- A search in a binary finds both addresses but not which one is the default. `scripts/ci/tests/publish-release.sh` therefore compares every assignment of the two `GW_UPDATE_*` variables in `.gitlab/ci/`, and the rule it is under, with the expected list. Change the list there together with the jobs

On GitHub, `releases/latest` is the pointer: it skips drafts and pre-releases. On GitLab it is the package `gameweaver-latest`, which `0.1.0` installs check and later ones use as the fallback:

- The pointer only moves forward: a retried pipeline of an older release leaves a newer pointer alone, and pre-releases never move it
- Any job token in the project can overwrite the pointer (accepted risk, see [ci.md](ci.md#accepted-residual-risks)); clients still verify the manifest signature and refuse versions below the highest they have seen
- The two files are uploaded one after the other, so for a few seconds a client can fetch a new manifest with the old signature. The server then fetches both once more; `0.1.0` reports a failed check instead, and its next check succeeds

### GitLab settings

Set once by a Maintainer or Owner; the pipeline cannot set them

1. Job token push: **Settings > CI/CD > Job token permissions > Allow Git push requests to the repository** (`ci_push_repository_for_job_token_allowed`, enabled). `main` and `develop` stay protected, so job tokens cannot push to them
2. Protected tag `v*`: **Settings > Repository > Protected tags**, allowed to create: the role of the users who merge to `main` (Developers + Maintainers). A job token pushes as the merging user, so a role missing here makes the tag push fail
3. Duplicate generic files: the pointer replaces files of the same name. With duplicates refused in the group (**Group > Settings > Packages and registries > Duplicate packages**, generic), add the exception `gameweaver-latest` (also `gameweaver-dryrun-latest` for the dry run); the exception `^gameweaver(-dryrun)?-latest$` has been in place in the group `applications` since 2026-12-21 and `scripts/setup-gitlab-project.sh` keeps it; otherwise the job deletes the old pointer file first, which needs the Maintainer role
4. Deleting packages needs the Maintainer role: the owner of the pipeline schedule that runs `release:cleanup` must have it

### Retry a failed release

Retry `release:publish` from the pipeline page. Every step is idempotent:

- files already in `gameweaver/<version>` with the same SHA-256 are skipped; a file with other content fails the job, because release files are immutable
- a tag `v<version>` on the same commit is kept; on another commit the job fails and the tag is never moved
- an existing release gets its name and description updated, and only missing or changed links are written
- the pointer is skipped when it already holds this or a newer version

`release:github` has its own retry ([GitHub release](#github-release))

When a later job of the pipeline must change a release file, publish a new version instead. Re-running the whole pipeline of a tagged commit publishes nothing, because `release:prepare` finds no releasable change and writes no `VERSION`

### Develop snapshots and cleanup

`release:snapshot` (`develop` pushes) uploads the develop release directory to `gameweaver-dev/0.0.0-dev.<commit>` for test installs, unsigned unless `DEV_SIGNING=1`. It creates no tag, release or pointer. `release:cleanup` (scheduled pipelines) runs `scripts/ci/cleanup-snapshots.sh`, which deletes `gameweaver-dev` and `gameweaver-dryrun` versions older than 7 days and every superseded copy of a pointer file; `gameweaver` releases are never touched. Container tags are cleaned by the registry policy ([Container registry cleanup](#container-registry-cleanup))

### Dry run

Every publishing script prints its requests instead of sending them with `--dry-run` or `GW_DRY_RUN=1`, and needs no token then: `[dry-run] PUT <url> (file, size, sha256)`, the JSON body of every POST and PUT, the `git tag` and `git push` it would run and the image copy to GHCR. `GW_REGISTRY_PACKAGE=gameweaver-dryrun` diverts real uploads to `gameweaver-dryrun` and the pointer to `gameweaver-dryrun-latest`; `release:assemble` must then run with the same value so the URLs of `manifest.json` match, and `GW_RELEASE_MANIFEST_URL` must name the dry-run pointer; there is no fallback. `GW_RELEASE_PUBKEY` selects the key the signatures must verify with (a dry-run test key)

### Test locally

```bash
bash scripts/ci/tests/publish-release.sh   # stub GitLab and a local bare repository (CI job release:test-publish)
bash scripts/ci/tests/github.sh            # stub GitHub and docker: mirror, releases, image copy and backfill (same CI job)
```

They need node, git, git-cliff, curl and minisign 2; when they are missing, run it in the pipeline image (`<pipeline image>` is `PIPELINE_IMAGE` from [ci.md](ci.md#global-variables)):

```bash
docker run --rm -v "$PWD:/w:ro" -w /w --entrypoint bash <pipeline image> scripts/ci/tests/publish-release.sh
```

## Release dry run

A dry run exercises the whole `main` release path on `develop` without publishing a release: `release:prepare`, the release builds, both packaging waves, both signing points, the image and its scan, the upload, the tag and the release calls, and checks of the results. Run it before the first `develop` to `main` merge and before any release that changes the pipeline. The checklist that gates the first release is [first-release-checklist.md](first-release-checklist.md)

### Start it

1. Open the project's **Build > Pipelines > New pipeline** (the Run pipeline button)
2. Branch `develop`, variable (type Variable) `RELEASE_DRY_RUN` = `1`
3. The pipeline needs a releasable commit (a `feat`, `fix`, `perf` or breaking change) since the latest `v*` tag; `release:prepare` fails with that message otherwise

Only this button works: the dry-run rules match `$CI_PIPELINE_SOURCE == "web"` on `develop` with `RELEASE_DRY_RUN == "1"`, and the workflow rules start no pipeline from the API or a trigger. A web pipeline on any other branch, or on `develop` without the variable, runs no dry-run job. The pipeline also runs the usual lint, test and security jobs of a web run, so allow for the full duration of a release pipeline

### What it runs

| Job | Difference from `main` |
| --- | --- |
| `release:prepare` | Runs on `develop`; fails unless it wrote a `VERSION` of the form `X.Y.Z` |
| `build:linux-release`, `build:windows`, `package:*`, `release:sbom*`, `release:assemble`, `container:scan` | The same jobs, with the rules and variables of the `main` path: release binaries (only the real keys embedded), rpms unsigned (the rpm key is never used), every URL of `manifest.json`, install script stamp and upload under `gameweaver-dryrun`, the update URL baked into the binaries is `gameweaver-dryrun-latest`, without a fallback, so a dry-run server never looks at a real release. `manifest-github.json` has the GitHub URLs the release would get; nothing in the dry run reads them |
| `package:docker` | Pushes only `:dryrun` (`docker-build.sh` with `GW_REGISTRY_PACKAGE=gameweaver-dryrun`), never `:X.Y.Z`, `:latest-vX` or `:develop`; the registry cleanup policy removes it after a day |
| `dryrun:sign-woven-bundle` | Signing point 1 after `package:woven-bundle` and before every server package: creates a throwaway unencrypted test key and signs `woven-bundle.json` with it |
| `dryrun:sign` | Signing point 2: `SHA256SUMS`, `manifest.json` and `manifest-github.json` with the same test key |
| `dryrun:publish` | Deletes the previous dry-run upload, uploads `dist/release` and `CHANGELOG.md` to `gameweaver-dryrun/<version>` and the manifest to `gameweaver-dryrun-latest/stable` (real requests), and runs `create-tag.sh` and `create-release.sh` with `--dry-run` (print only). The output is `dryrun-publish.log` |
| `dryrun:verify` | Reads the results back (below) and writes `dryrun-report.txt` |

What does not run: `release:rpm-woven`, `release:rpm-server`, `release:sign-woven-bundle`, `release:sign` and `release:publish` (their rules are `main` pushes only), and `build:linux` (replaced by `build:linux-release`)

### How it is isolated

- Rules: every dry-run job needs a web pipeline on `develop` with the variable. No push, merge request, schedule or other ref reaches them, so a dry run cannot create the real tag or release, upload to `gameweaver`, move `gameweaver-latest` or tag `:X.Y.Z` images
- Secrets: no dry-run job declares an environment, and the signing variables are scoped to environment `production`, so GitLab injects none of them (`develop` is a protected branch, which would otherwise expose protected variables). `scripts/ci/dryrun.sh guard` fails when `GW_MINISIGN_SECRET_KEY`, `GW_MINISIGN_PASSWORD`, `GW_RPM_SIGNING_KEY`, `GW_RPM_SIGNING_PASSPHRASE` or `WT_GITHUB_MIRROR_TOKEN` is set, and `sign.sh --test-key` refuses to run when the release key is set. The throwaway key is made in `dryrun:sign-woven-bundle`, travels in the `dryrun-signing/` artifact to `dryrun:sign` and the packaging jobs, expires after one day and is never uploaded or committed. `check-environment-scope.sh` keeps the dry-run jobs out of `environment: production`
- Pushes: `create-tag.sh`, `create-release.sh` and `publish-github.sh` run with `--dry-run` and print `git tag`, `git push` and the API bodies instead of sending them, so the job token push permission is never used and nothing reaches GitHub
- Variables the starter adds in the form cannot redirect the uploads: `dryrun.sh publish` exports `GW_REGISTRY_PACKAGE=gameweaver-dryrun` and unsets `GW_DRY_RUN`, and the guard and the verification fail on any other package
- Retention: each dry run first deletes every earlier `gameweaver-dryrun` version (`cleanup-snapshots.sh --package gameweaver-dryrun --days 0`), because release files are immutable and every dry run builds new bytes; `release:cleanup` deletes what is left after 7 days. The package and its pointer therefore always hold the latest dry run

Servers built by the dry run report the test-key bundle `invalid`: release binaries embed only the real keys (that is the point of testing them). The same holds for the release `gw-verify`, which rejects the test signatures, so `dryrun:verify` checks signatures with minisign and the test key, and checks the checker by hash and by `gw-verify keys` instead. The end-to-end checker path runs with `test-keys` builds in the install script tests

### What `dryrun:verify` checks

Each check is one `PASS`, `FAIL` or `SKIP` line of the job log and `dryrun-report.txt`; the job fails on any `FAIL`

| Check | Detail |
| --- | --- |
| Signatures | `woven-bundle.json`, `SHA256SUMS`, `manifest.json` and `manifest-github.json` verify with the test key and fail against `keys/release-signing.pub`; no key file is in `dist/release` |
| Bundle copies | every server tarball, zip, deb and both image platforms carry the signed `woven-bundle.json` and its signature byte for byte (`SKIP` for the rpms when the pipeline image has neither `rpm2cpio` nor `bsdtar`; NSIS setups cannot be opened in the job) |
| Checkers, all four targets | the stamp in `install.sh` and `install.ps1` of every Woven and server tarball and zip, the bundled checker, the copy next to the script and the file uploaded to `gameweaver-dryrun/<version>` are the same bytes; the scripts are stamped for `gameweaver-dryrun`, without a fallback address; the x86_64 checker prints `current 072DE7A6B20128EC` and the next key ID (the other three cannot run in the job) |
| Update addresses | the `gw-server` in every tarball and zip carries the dry-run pointer and no address of a real release |
| Order | through the jobs API: the bundle job started after every Woven packaging job finished, `dryrun:sign-woven-bundle` after the bundle, every server packaging job (Linux, Windows zip, NSIS, Docker) after the bundle signature, `release:assemble` after them and `dryrun:sign` last. `SKIP` when the job token cannot read the pipeline jobs: compare job times on the pipeline page |
| Print-only calls | `dryrun-publish.log` holds `git tag -a v<version>` and the push, one release `POST` naming `v<version>`, one link per release file plus `CHANGELOG.md` and the image, every link under `<registry>/gameweaver-dryrun/<version>/`, and no `gameweaver/` or `gameweaver-latest/` path |
| Print-only GitHub release | the push of `main` and of `v<version>`, one draft, one upload per release file plus `CHANGELOG.md`, and the publication after all of them |
| Uploads | every file of `dist/release` is in `gameweaver-dryrun/<version>` with the same SHA-256; the dry-run pointer holds `manifest.json` and its signature, which verifies with the test key |
| Isolation | no `gameweaver/<version>` package, `v<version>` tag or release exists (`SKIP` for the tag and release when the job token cannot read them: check the project pages) |

Read these job logs besides the report: `release:prepare` (the version), `package:woven-bundle` (every file, the manifest SHA-256, the bundle size), `release:assemble` (checks and every file size), `container:scan` (no High or Critical findings), `dryrun:sign-woven-bundle` and `dryrun:sign` (what was signed, the test key ID), `dryrun:publish` (uploads, then the print-only tag, release and links, then the print-only GitHub release)

### Retry and cleanup

- Retry a failed `dryrun:*` job from the pipeline page: `dryrun:publish` clears and re-uploads
- Start a new pipeline after a code change; a dry run is only evidence for the commit it ran on
- To clear the upload by hand, delete the `gameweaver-dryrun` and `gameweaver-dryrun-latest` packages in **Deploy > Package registry**; the `:dryrun` image tag is removed by the container cleanup policy

### Recorded sizes

Copy the sizes `dryrun:verify` prints ("sizes for docs/dev/release.md") and `release:assemble` logs from the dry run that gates the first release, with its date, then state whether the owner accepts the release storage they imply (the first release checklist asks for it)

Dry run pipeline 1611 on commit `29823f8`, 2026-12-25, owner acceptance: pending

| Item | Bytes |
| --- | --- |
| Woven bundle (`woven-bundle.json` itself is 4143) | 110482543 |
| `gameweaver-server-0.1.0-aarch64-pc-windows-msvc.zip` | 131660065 |
| `gameweaver-server-0.1.0-aarch64-setup.exe` | 123788476 |
| `gameweaver-server-0.1.0-aarch64-unknown-linux-musl.tar.gz` | 131122131 |
| `gameweaver-server-0.1.0-aarch64.rpm` | 131526817 |
| `gameweaver-server-0.1.0-amd64.deb` | 131423914 |
| `gameweaver-server-0.1.0-arm64.deb` | 130785272 |
| `gameweaver-server-0.1.0-x86_64-pc-windows-msvc.zip` | 133108457 |
| `gameweaver-server-0.1.0-x86_64-setup.exe` | 125723753 |
| `gameweaver-server-0.1.0-x86_64-unknown-linux-musl.tar.gz` | 132081791 |
| `gameweaver-server-0.1.0-x86_64.rpm` | 132335576 |
| `gameweaver-woven-0.1.0-aarch64-pc-windows-msvc.zip` | 11333869 |
| `gameweaver-woven-0.1.0-aarch64-setup.exe` | 7201406 |
| `gameweaver-woven-0.1.0-aarch64-unknown-linux-musl.tar.gz` | 11183913 |
| `gameweaver-woven-0.1.0-aarch64.rpm` | 10544288 |
| `gameweaver-woven-0.1.0-amd64.deb` | 10855818 |
| `gameweaver-woven-0.1.0-arm64.deb` | 10324242 |
| `gameweaver-woven-0.1.0-x86_64-pc-windows-msvc.zip` | 11992547 |
| `gameweaver-woven-0.1.0-x86_64-setup.exe` | 8159409 |
| `gameweaver-woven-0.1.0-x86_64-unknown-linux-musl.tar.gz` | 11866697 |
| `gameweaver-woven-0.1.0-x86_64.rpm` | 11177672 |
| Total of the 20 release files above (without the Woven bundle) | 1408196113 |
| Server image (compressed, both platforms, from the registry tag list) | not recorded |
