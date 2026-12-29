# Release dry run

Audience: maintainers. A dry run exercises the whole `main` release path on `develop` without publishing a release: `release:prepare`, the release builds, both packaging waves, both signing points, the image and its scan, the upload, the tag and the release calls, and checks of the results. Run it before any release that changes the pipeline, on the commit that will be merged. The release flow itself: [release.md](release.md).

## Start it

1. Open the project's **Build > Pipelines > New pipeline** (the Run pipeline button)
2. Branch `develop`, variable (type Variable) `RELEASE_DRY_RUN` = `1`
3. The pipeline needs a releasable commit (a `feat`, `fix`, `perf` or breaking change) since the latest `v*` tag; `release:prepare` fails with that message otherwise

Only this button works: the dry-run rules match `$CI_PIPELINE_SOURCE == "web"` on `develop` with `RELEASE_DRY_RUN == "1"`, and the workflow rules start no pipeline from the API or a trigger. A web pipeline on any other branch, or on `develop` without the variable, runs no dry-run job. The pipeline also runs the usual lint, test and security jobs of a web run, so allow for the full duration of a release pipeline

## What it runs

| Job | Difference from `main` |
| --- | --- |
| `release:prepare` | Runs on `develop`; fails unless it wrote a `VERSION` of the form `X.Y.Z` |
| `build:linux-release`, `build:windows`, `package:*`, `release:sbom*`, `release:assemble`, `container:scan` | The same jobs, with the rules and variables of the `main` path: release binaries (only the real keys embedded), rpms unsigned (the rpm key is never used), every URL of `manifest.json`, install script stamp and upload under `gameweaver-dryrun`, the update URL baked into the binaries is `gameweaver-dryrun-latest`, without a fallback, so a dry-run server never looks at a real release. `manifest-github.json` has the GitHub URLs the release would get; nothing in the dry run reads them |
| `package:docker` | Pushes only `:dryrun` (`docker-build.sh` with `GW_REGISTRY_PACKAGE=gameweaver-dryrun`), never `:X.Y.Z`, `:latest-vX` or `:develop`; the registry cleanup policy, when enabled ([ci.md](ci.md#runner-and-project-hardening)), removes it after a day |
| `dryrun:sign-woven-bundle` | Signing point 1 after `package:woven-bundle` and before every server package: creates a throwaway unencrypted test key and signs `woven-bundle.json` with it |
| `dryrun:sign` | Signing point 2: `SHA256SUMS`, `manifest.json` and `manifest-github.json` with the same test key |
| `dryrun:publish` | Deletes the previous dry-run upload, uploads `dist/release` and `CHANGELOG.md` to `gameweaver-dryrun/<version>` and the manifest to `gameweaver-dryrun-latest/stable` (real requests), and runs `create-tag.sh` and `create-release.sh` with `--dry-run` (print only). The output is `dryrun-publish.log` |
| `dryrun:verify` | Reads the results back (below) and writes `dryrun-report.txt` |

What does not run: `release:rpm-woven`, `release:rpm-server`, `release:sign-woven-bundle`, `release:sign` and `release:publish` (their rules are `main` pushes only), and `build:linux` (replaced by `build:linux-release`)

## How it is isolated

- The jobs of the `main` path take part through one extra rule in `build.yml`, `windows.yml`, `package.yml` and `security.yml`, with variables that point every stamp, manifest URL and upload at `gameweaver-dryrun` (`GW_REGISTRY_PACKAGE`, `GW_RELEASE_MANIFEST_URL`, `PACKAGE_NAME`). The dry run's own jobs are in `release.yml` (region `dryrun`), run on `$PIPELINE_IMAGE_DIGEST` with no environment and call `scripts/ci/dryrun.sh`; `dryrun:publish` uses `resource_group: dryrun`
- Rules: every dry-run job needs a web pipeline on `develop` with the variable. No push, merge request, schedule or other ref reaches them, so a dry run cannot create the real tag or release, upload to `gameweaver`, move `gameweaver-latest` or tag `:X.Y.Z` images
- Secrets: no dry-run job declares an environment, and the signing variables are scoped to environment `production`, so GitLab injects none of them (`develop` is a protected branch, which would otherwise expose protected variables). `scripts/ci/dryrun.sh guard` fails when `GW_MINISIGN_SECRET_KEY`, `GW_MINISIGN_PASSWORD`, `GW_RPM_SIGNING_KEY`, `GW_RPM_SIGNING_PASSPHRASE` or `WT_GITHUB_MIRROR_TOKEN` is set, and `sign.sh --test-key` refuses to run when the release key is set. The throwaway key is made in `dryrun:sign-woven-bundle`, travels in the `dryrun-signing/` artifact to `dryrun:sign` and the packaging jobs, expires after one day and is never uploaded or committed. `check-environment-scope.sh` keeps the dry-run jobs out of `environment: production`
- Pushes: `create-tag.sh`, `create-release.sh` and `publish-github.sh` run with `--dry-run` and print `git tag`, `git push` and the API bodies instead of sending them, so the job token push permission is never used and nothing reaches GitHub
- Variables the starter adds in the form cannot redirect the uploads: `dryrun.sh publish` exports `GW_REGISTRY_PACKAGE=gameweaver-dryrun` and unsets `GW_DRY_RUN`, and the guard and the verification fail on any other package
- Retention: each dry run first deletes every earlier `gameweaver-dryrun` version (`cleanup-snapshots.sh --package gameweaver-dryrun --days 0`), because release files are immutable and every dry run builds new bytes; `release:cleanup` deletes what is left after 7 days. The package and its pointer therefore always hold the latest dry run

Servers built by the dry run report the test-key bundle `invalid`: release binaries embed only the real keys (that is the point of testing them). The same holds for the release `gw-verify`, which rejects the test signatures, so `dryrun:verify` checks signatures with minisign and the test key, and checks the checker by hash and by `gw-verify keys` instead. The end-to-end checker path runs with `test-keys` builds in the install script tests

## What `dryrun:verify` checks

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

## Retry and cleanup

- Retry a failed `dryrun:*` job from the pipeline page: `dryrun:publish` clears and re-uploads
- A `dryrun:verify` `FAIL` names the check: fix the cause, push to `develop` and start a new pipeline. A dry run is only evidence for the commit it ran on
- A `SKIP` is not a pass: do the manual check it names
- Never work around a failing dry run by merging to `main`: the same jobs run there with the real keys, and a failed release is recovered as described in [release.md](release.md#retry-a-failed-release)
- To clear the upload by hand, delete the `gameweaver-dryrun` and `gameweaver-dryrun-latest` packages in **Deploy > Package registry**; the `:dryrun` image tag is removed by the container cleanup policy

## Recorded sizes

To update the table, copy the sizes `dryrun:verify` prints ("sizes for docs/dev/release-dry-run.md") and `release:assemble` logs, with the date of the dry run. Every release adds about the whole release directory to the generic package registry, plus two image platforms

Dry run pipeline 1611 on commit `29823f8`, 2026-12-25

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

Back to the [developer guide](README.md).
