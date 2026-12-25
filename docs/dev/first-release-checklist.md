# First release checklist

Audience: the owner, who works through this list, and maintainers who keep it current.

`v0.1.0` is out: this page is kept as the record of that release and for the items marked "after". For later releases follow [release.md](release.md).

Every item must be done before the first merge of `develop` into `main`, which publishes the first release (`v0.1.0` unless the version series decision says otherwise). Record the date in the Done column when an item is verified. Items marked "after" are checked once the first release exists and are recorded the same way. The pipeline that produces the release is described in [release.md](release.md); the dry run in step 4 is [release-dry-run.md](release-dry-run.md)

How to read the checks: `PROJECT` is the project path, `ID` its numeric id, `glab api projects/<PROJECT URL-encoded>` the Projects API GET (any authenticated client works)

## 1. Repository

| # | Item | Check | Done |
| --- | --- | --- | --- |
| 1.1 | Release public key committed at `keys/release-signing.pub`, key ID `072DE7A6B20128EC` | `sed -n 1p keys/release-signing.pub` prints the ID; `gw-verify keys` of a release build prints it as `current` (`dryrun:verify` asserts it) | |
| 1.2 | Next signing key generated offline and committed as `keys/release-signing-next.pub` (key ID `3C662A97DF500F03`, different from the current key; mandatory before v1.0.0, see [release-keys.md](release-keys.md)) | the file exists and its ID differs from 1.1; the owner confirms the secret half is only in the offline backup | |
| 1.3 | `check-environment-scope.sh` green: only `release:sign-woven-bundle`, `release:sign`, `release:rpm-woven` and `release:rpm-server` declare `environment: production`, on `main` pushes only | `bash scripts/ci/check-environment-scope.sh` and the `lint:ci-config` job | |
| 1.4 | Image pins current, including the pipeline image digest after the owner's tool additions | `bash scripts/ci/pin-images.sh check` passes, then `bash scripts/ci/pin-images.sh update --dry-run` shows no change ([ci.md](ci.md#image-pinning)) | |
| 1.5 | Version series decided: the first release is the version `git-cliff` computes from the commits (initial tag `0.1.0`, below 1.0 a breaking change bumps the minor version); `release/min-version` holds the floor (`0.0.0`); the switch to `breaking_always_bump_major` and the mandatory next key belong to v1.0.0 | `cliff.toml` and `release/min-version`; the owner states the series here | |
| 1.6 | Docs complete for install and update (the user pages for installing and updating the server and Woven, and for verifying a download) | read [../user/README.md](../user/README.md) and walk each install page once | |

## 2. GitLab project and group settings

Only the owner can set these; the pipeline cannot

| # | Item | Check | Done |
| --- | --- | --- | --- |
| 2.1 | Fork pipelines disabled in the parent project | Projects API GET: `ci_allow_fork_pipelines_to_run_in_parent_project` is `false` | 2026-12-17 |
| 2.2 | Job logs and artifacts visible to members only | Projects API GET: `public_jobs` is `false` | 2026-12-17 |
| 2.3 | "Pipelines must succeed" enabled | Projects API GET: `only_allow_merge_if_pipeline_succeeds` is `true` | 2026-12-17 |
| 2.4 | "Allow Git push requests to the repository" for the job token enabled | Projects API GET: `ci_push_repository_for_job_token_allowed` is `true` | applied, date: |
| 2.5 | Protected tag rule `v*`, allowed to create: the role of the users who merge to `main` (a job token pushes as the merging user) | **Settings > Repository > Protected tags** lists `v*` with that role | |
| 2.6 | `main` and `develop` protected (no direct push; merge for Developers and Maintainers) so a job token cannot push to them | **Settings > Repository > Protected branches** | |
| 2.7 | Maximum artifact size raised above the release artifacts (the Woven bundle, server packages and release directory exceed the 100 MB default; develop and `main` pipelines fail at upload otherwise) | the first dry run packages upload; the limit is in the instance or project CI/CD settings | 2026-12-21 (set to 2000 MB) |
| 2.8 | The Linux runner runs `package:docker`: `privileged = true` and `volumes = ["/certs/client"]` in its `config.toml` | `package:docker` and `dryrun:verify` start their dind service in the dry run | 2026-12-21 (owner confirmed the config) |
| 2.9 | Duplicate generic files for the pointers: add the exception regex `^gameweaver(-dryrun)?-latest$` (covers `gameweaver-latest` and `gameweaver-dryrun-latest`) in **Group > Settings > Packages and registries > Duplicate packages** (otherwise `upload-generic.sh latest` deletes the old pointer file first, which needs the Maintainer role of the merging user) | the pointer step of `dryrun:publish` does not log "the registry refuses duplicate files" | 2026-12-21 |
| 2.10 | The owner of the schedule that runs `release:cleanup` has the Maintainer role (deleting packages) | the cleanup job in the first scheduled pipeline passes; `dryrun:publish` also deletes dry-run packages as the user who started it | |
| 2.11 | Optional: a read-only `GITLAB_TOKEN` variable (project access token, `read_api`, masked and protected) so the release notes link merge requests; without it the notes list commits only | `release:prepare` log | created 2026-12-21, expires 2027-12-21 (project access token "release-notes (read_api)", Reporter; variable protected, masked, hidden, all environments); rotate before expiry |

## 3. Signing keys and variables

| # | Item | Check | Done |
| --- | --- | --- | --- |
| 3.1 | CI variables `GW_MINISIGN_SECRET_KEY` and `GW_MINISIGN_PASSWORD` exist: protected, masked, hidden, environment scope `production`; "Expand variable reference" is off for the signing variables (`GW_MINISIGN_SECRET_KEY`, `GW_MINISIGN_PASSWORD`, `GW_RPM_SIGNING_KEY`, `GW_RPM_SIGNING_PASSPHRASE`), and the key value is exactly the second line of the secret key file without CR | **Settings > CI/CD > Variables** | created, date: |
| 3.2 | CI variables `GW_RPM_SIGNING_KEY` and `GW_RPM_SIGNING_PASSPHRASE` exist with the same settings (the key in `keys/rpm-signing.asc`, ID `6AE0C302FC40B443`) | **Settings > CI/CD > Variables** | created 2026-12-21, scope production |
| 3.3 | Offline backup of the minisign secret key, its password and the rpm key confirmed by the owner; the next key's backup too | the owner's own record (never in the repository) | |
| 3.4 | No test or throwaway key variable exists in the project: the dry run makes its key in the job | **Settings > CI/CD > Variables** lists no variable other than the four above and the optional `GITLAB_TOKEN` | |

## 4. Dry run

| # | Item | Check | Done |
| --- | --- | --- | --- |
| 4.1 | A dry run completed green within the last 24 hours, on the commit that will be merged (start it as in [release-dry-run.md#start-it](release-dry-run.md#start-it)) | every job of the dry-run pipeline green, including `dryrun:verify` | |
| 4.2 | The dry run published nothing outside `gameweaver-dryrun` | `dryrun:verify` lines "no gameweaver package, tag or release exists" and "print-only tag, release and links" are `PASS`; the project has no `v0.1.0` tag, release or `gameweaver/0.1.0` package | |
| 4.3 | `woven-bundle.json.minisig2` verified with the test key, every server package and both image platforms carry the same `woven-bundle.json`, no server packaging job started before the bundle was signed | `dryrun:verify` lines for signatures, bundle copies and order (a `SKIP` there means the owner read the pipeline graph and job times instead, noted here) | |
| 4.4 | The checker assertions passed for all four targets and the install scripts are stamped for `gameweaver-dryrun` | `dryrun:verify` lines "checker stamps" (eight) and "the uploaded checker" (four) | |
| 4.5 | The printed tag, release and links are as expected: tag `v<version>`, release `Gameweaver <version>`, one link per file in the groups described in [release.md#release-page](release.md#release-page) | read the print-only section of the `dryrun:publish` log | |
| 4.6 | Bundle and package sizes from the dry run recorded in [release-dry-run.md#recorded-sizes](release-dry-run.md#recorded-sizes), and the owner accepts the release storage they imply (every release adds roughly the whole release directory to the generic package registry, plus two image platforms) | the table is filled with the dry run's date; the owner states acceptance and the storage budget here | |
| 4.7 | The image scan and SBOM validation passed in the dry run | `container:scan` and `release:sbom-validate` green | |

## 5. After the first release

| # | Item | Check | Done |
| --- | --- | --- | --- |
| 5.1 | The release `v<version>` has its tag, notes and a link to every file; `gameweaver-latest/stable/manifest.json` resolves and verifies with `keys/release-signing.pub` | `minisign -Vm manifest.json -x manifest.json.minisig2 -p keys/release-signing.pub` on the downloaded pointer files | |
| 5.2 | A server installed from the release reports its Woven bundle `verified` and updates an enrolled Woven from the bundle with `updates.woven_source = server` | Settings > Updates in the server UI, then a Woven update of one enrolled host; record the date | |
| 5.3 | On an Ubuntu host and a Windows 11 host without minisign, `install.sh` and `install.ps1` from the release verify `SHA256SUMS.minisig2` with the published checker, and server mode installs Woven from that server | run both scripts from the release assets; record the date and the two host versions | |
| 5.4 | Real-package rollback: a forced health failure after updating with the release's `.deb`, `.rpm` and NSIS installer rolls back and keeps running game servers attached | Linux VMs and Windows 11, as described in [release-keys.md](release-keys.md#tests); record the results | |
| 5.5 | Bundle and package sizes of the real release match the dry run (update the table in [release-dry-run.md#recorded-sizes](release-dry-run.md#recorded-sizes) if not) | `release:assemble` log | |
| 5.6 | Container tags: the registry holds `:<version>` and `:latest-v0` for the release, one `:develop`, and no `:dryrun` after the cleanup policy ran | **Deploy > Container registry** | |
| 5.7 | Before the v1.0.0 release: `breaking_always_bump_major = true` set in `cliff.toml` (owner answer "A", 2026-12-21: before 1.0 a breaking change bumps the minor version, after 1.0 the major) | `cliff.toml` on the commit that is merged for v1.0.0 | |

## When something fails

- A `dryrun:verify` `FAIL` names the check; fix the cause, push to `develop` and start a new dry run (a dry run is evidence only for the commit it ran on)
- A `SKIP` is not a pass: do the manual check it names and note it in the Done column
- Never work around a failing dry run by merging to `main`: the same jobs run there with the real keys, and a failed release is recovered as described in [release.md#retry-a-failed-release](release.md#retry-a-failed-release)
