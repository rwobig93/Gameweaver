# Release

Audience: maintainers and developers. How a release goes from a merge into `main` to GitLab, the GitHub mirror, the GitHub release and GHCR.

| Looking for | Page |
| --- | --- |
| How each artifact is built (image, archives, setups, licenses, SBOMs, rpm signing) | [release-builds.md](release-builds.md) |
| Rehearsing the release path on `develop` | [release-dry-run.md](release-dry-run.md) |
| Signing keys, rotation and compromise | [release-keys.md](release-keys.md) |
| Job by job pipeline layout | [ci.md](ci.md) |

## The flow

Before the merge, take the newest publish of the game catalog with `just update-catalog <commit>` and review its diff ([how](game-definitions.md#built-in-entries)).

A merge of `develop` into `main` starts one pipeline that does all of this:

| Step | Jobs | Result | Detail |
| --- | --- | --- | --- |
| 1. Version | `release:prepare` | `VERSION`, release notes, changelog; with nothing releasable, the later jobs produce nothing | [Versioning](#versioning-and-release-notes) |
| 2. Mirror | `mirror:github` | `main`, `develop` and `v*` tags on GitHub; no job waits for it | [ci.md](ci.md#github-mirror) |
| 3. Build, package, sign | build jobs, `package:*`, `release:sign-woven-bundle`, `release:assemble`, `release:sign` | `dist/release/` with two signed manifests and signed `SHA256SUMS` | [Packaging](#packaging-signing-and-sbom) |
| 4. Publish on GitLab | `release:publish` | generic package, tag, release page, latest pointer | [Publishing](#publishing) |
| 5. Publish on GitHub | `release:github` | server image on GHCR, then the GitHub release with the same files | [GHCR](#server-image-on-ghcr), [GitHub release](#github-release) |

Steps 4 and 5 are separate jobs, so a GitHub outage does not hold the GitLab release back.

## What stays on GitLab

- GitLab stays the source; GitHub holds a mirror, the releases and the release image
- `v0.1.0` predates the GitHub addresses: its installs check only the `gameweaver-latest` pointer and find packages only behind registry URLs, and it has no `manifest-github.json` ([Self-update compatibility](#self-update-compatibility)). It reaches GitHub only through a [backfill](#publish-an-older-release-on-github)
- Develop snapshots and dry-run uploads and images never leave GitLab
- The signing keys never leave the signing jobs; nothing is built or signed on GitHub

## Versioning and release notes

`release:prepare` (`.gitlab/ci/release.yml`, stage `.pre`, `main` pushes only) runs `scripts/ci/release-prepare.sh`, which calls `scripts/ci/next-version.sh` and then `scripts/ci/release-notes.sh`. Both use [git-cliff](https://git-cliff.org) with `cliff.toml`; the version is pinned in `ci/tool-versions.env` and checked by the preflight (`git-cliff`). Nothing is committed back to `main`: the version comes from tags and commits, and `Cargo.toml` keeps `0.0.0`

The job refuses a release whose built-in game catalog was not taken from a published one: the `sequence` in `crates/gw-server/catalog/index.json` must be above 0. A server compares it with its last copy, so without it the entries of the new release would not be used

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

- `cliff.toml` defines the sections and the entries of both files. Sections in order, each only with entries: Breaking changes, New features (`feat`), Fixes (`fix`, `revert`), Performance (`perf`). Notes without any say "Maintenance release with internal improvements"
- An entry reads `- **Scope:** Text ([short hash](<project>/-/commit/<sha>))`. The scope is shown as words (`steam-sync` reads "Steam sync"), `General` without one. The text is the subject with a capital first letter and no final full stop; a breaking change adds `. ` and its `BREAKING CHANGE` text
- Each section is sorted by the shown scope, ignoring case, oldest first within one. Identical entries are listed once. Every releasable commit is listed, `fix(ci)` and similar included
- The project address comes from `CI_PROJECT_URL` and must be a plain https URL; without one, for example in a local run, entries show the short hash without a link. No API is called and no token is needed
- A `Release-Note:` footer replaces the subject, so the notes read well for users; see [CONTRIBUTING.md](../../CONTRIBUTING.md#release-notes)
- An `Upgrade-Note:` footer adds a line to the "Upgrade notes" section at the top of `RELEASE_NOTES.md`
- Commit text is untrusted. `<` is escaped (`&lt;`) so a commit cannot put HTML into the release page, a zero-width space keeps `](` from making a link of its own, and footer lines are joined so an entry stays one line. GitLab also sanitizes release descriptions, which is not relied on

### Test locally

```bash
bash scripts/ci/tests/release-versioning.sh   # fixture repositories, no network (CI job release:test-scripts)
GW_OUT_DIR=temp/release bash scripts/ci/release-prepare.sh --no-fetch   # real history, writes to temp/release
```

`GW_REPO` selects another repository and `GW_OUT_DIR` the output directory; by default the files go to the repository root, where git ignores them

## Packaging, signing and SBOM

`.gitlab/ci/package.yml` turns the build outputs into a release on `develop` and `main` pushes. Job order and the variable policy: [ci.md](ci.md#packaging-and-signing). Every packaging and signing job succeeds without output on a `main` push without `VERSION`

0. `package:licenses` (`scripts/ci/licenses.sh`) writes `THIRD_PARTY_LICENSES.md` once per pipeline (artifact for one day); every package job below needs it and ships it ([Third-party licenses](release-builds.md#third-party-licenses))
1. Wave 1, the Woven inputs: Woven tarballs, Woven and update-helper debs and rpms (`scripts/ci/package-linux.sh woven`), Woven zips and Woven setups
2. `package:woven-bundle` (`scripts/ci/make-woven-bundle.sh`) copies them into `woven-bundle/` with the stamped `install.sh` (from the x86_64 Woven tarball) and `install.ps1` (from the x64 Woven zip), the four checkers as `gameweaver-verify-<version>-<target>[.exe]`, and writes `woven-bundle.json`. It fails when an artifact is missing, when the other-arch archives carry a different install script, or when a stamped checker hash differs from the bundled checker or the copy next to the script. The log prints every file, the manifest SHA-256 and the bundle size
3. `release:sign-woven-bundle` signs `woven-bundle.json` and verifies it against `keys/release-signing.pub`
4. Wave 2, the server packages, each with the bundle and its signature: server tarballs, debs, rpms, zips, setups and the image
5. `release:assemble` (`scripts/ci/collect-release.sh`, `make-manifest.sh`, `checksums.sh`) gathers `dist/release/`, copies the bundled `install.sh` and `install.ps1` into it (their SHA-256 must be the one `woven-bundle.json` lists, `check_release_scripts`), checks that every tarball and zip carries the bundled `install.sh`/`install.ps1`, checker and `woven-bundle.json` byte for byte and that binaries and scripts carry the right [addresses](#two-manifests-and-the-addresses-they-use), writes `manifest.json` and `manifest-github.json` (their Woven entries must equal the bundle's) and `SHA256SUMS`, and prints every file size
6. `release:sign` signs `SHA256SUMS` and both manifests; the log shows the SHA-256, size and version of what was signed and the `SHA256SUMS` content

### Release files

| File | Content |
| --- | --- |
| `gameweaver-<server\|woven>-<v>-<target>.tar.gz`, `.zip` | archives with `install.sh` or `install.ps1` and the checker |
| `gameweaver-<server\|woven\|update-helper>-<v>-<arch>.deb`, `.rpm` | packages; rpms carry an OpenPGP signature |
| `gameweaver-<server\|woven>-<v>-<arch>-setup.exe` | NSIS setups (X.Y.Z releases and develop snapshots only) |
| `gameweaver-verify-<v>-<target>[.exe]` | the four checkers the install scripts are stamped with |
| `install.sh`, `install.ps1` | the stamped install scripts of the Woven bundle, byte for byte |
| `woven-bundle.json`, `.minisig2` | the bundle manifest the server packages carry |
| `manifest.json`, `.minisig2` | the update manifest (scope `release`) with generic registry URLs |
| `manifest-github.json`, `.minisig2` | the same manifest with GitHub URLs; not in `0.1.0` and develop snapshots |
| `sbom-rust-<crate>.cdx.json`, `sbom-web.cdx.json` | CycloneDX 1.6 SBOMs |
| `RPM-GPG-KEY-gameweaver` | the rpm signing public key (`keys/rpm-signing.asc`) |
| `image-digest.txt` | `<image>@sha256:<index digest>` of the server image |
| `<artifact>-metadata.json` | runner provenance statements (SLSA, `RUNNER_GENERATE_ARTIFACTS_METADATA`) |
| `SHA256SUMS`, `SHA256SUMS.minisig2` | hashes of every file above and their signature |

File names of a release use `A-Z a-z 0-9 . _ -` only and do not end in a period: GitHub renames other assets, and the signed hashes and URLs would then name a missing file. `release:assemble` and the publishing scripts refuse such a name (`check_release_names`); a snapshot may also use `+`

`min_version_allowed` of every manifest comes from `release/min-version` (a version floor, never above the release; a develop snapshot uses its own version). `released_at` is the commit time, so a rerun writes the same bytes. The server image of `0.2.0`, compressed (layers plus config, `docker manifest inspect ghcr.io/rwobig93/gameweaver:0.2.0`, 2026-12-28): `linux/amd64` 132,743,290 bytes, `linux/arm64` 132,091,999 bytes. Package and bundle sizes of a dry run: [release-dry-run.md](release-dry-run.md#recorded-sizes)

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

### Check a release on real hosts

No automated test installs a published release on real hosts. After a change to packaging, signing, install scripts or updates:

- `gameweaver-latest/stable/manifest.json` resolves and verifies: `minisign -Vm manifest.json -x manifest.json.minisig2 -p keys/release-signing.pub` on the downloaded pointer files
- A server installed from the release reports its Woven bundle `verified` (**Settings > Updates**), and with `updates.woven_source = server` it updates an enrolled Woven from that bundle
- On an Ubuntu host and a Windows 11 host without minisign, `install.sh` and `install.ps1` from the release verify `SHA256SUMS.minisig2` with the published checker, and server mode installs Woven from that server
- A forced health failure after an update rolls back: [real-package rollback](release-keys.md#real-package-rollback)
- The container registry holds `:<version>` and `:latest-v<major>` for the release and one `:develop`

## Publishing

`release:publish` (`.gitlab/ci/release.yml`, stage `publish`, `main` pushes only) publishes a release once every packaging and signing job, the audits, the container scan and every lint, test and security job of the pipeline passed: it needs all of them (the lint, test and security jobs through the shared `.publish-gate` list, which `dryrun:publish` uses too), runs on `$PIPELINE_IMAGE_DIGEST` with `resource_group: release` and `interruptible: false`, and holds no signing variable. Every call uses the job token (`CI_JOB_TOKEN`), which acts as the user who merged to `main`. On a `main` push without `VERSION` it succeeds without doing anything. Job layout: [ci.md](ci.md#publishing)

1. `scripts/ci/upload-generic.sh release dist/release CHANGELOG.md` checks the release directory (`SHA256SUMS` lists and matches every file, [both manifests](#two-manifests-and-the-addresses-they-use) are for this version, use their own addresses and agree, and the signatures of all three verify with `keys/release-signing.pub`), then uploads every file to the generic package `gameweaver/<version>`
2. `scripts/ci/create-tag.sh` creates the annotated tag `v<version>` on the pipeline commit and pushes it over https as `gitlab-ci-token`; the token comes from a one-shot git credential helper that reads the variable, so it is never in a URL, an argument or the log
3. `scripts/ci/create-release.sh dist/release CHANGELOG.md` creates the GitLab release with `RELEASE_NOTES.md`, the "Install" and "Verify" sections and one asset link per file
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

The release is named `Gameweaver v<version>`, on GitLab and on GitHub. Its description is `RELEASE_NOTES.md` followed by two sections, written by `write_release_description` in `scripts/lib/publish.sh`:

- "Install": the pull of the server image as `<image>:<version>`, that `latest-v<major>` points at this release (`X.Y.Z` releases only), what the packages hold (each server package includes the Woven bundle of the same version) and a link to the [user guide](../user/README.md) at the tag
- "Verify": the signature and hashes with the `gameweaver-verify-<version>-<target>` checker the install scripts use (minisign 2.0 or newer as the optional independent check), the image digest against `image-digest.txt` and the SBOMs

`<image>` is the repository of the reference in `image-digest.txt`; the description names no digest. Asset links point at the generic registry and are grouped by name prefix:

| Prefix | Files | Link type |
| --- | --- | --- |
| `Linux:` | tarballs, `.deb`, `.rpm`, `install.sh` | package |
| `Windows:` | zips, setup programs, `install.ps1` | package |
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

The files are the same as on GitLab. The description is the same text with these changes: commit links point at the mirror, the server image is `ghcr.io/rwobig93/gameweaver:<version>`, the user guide link points at GitHub, and an invisible character after `@` and before the number in `#12` keeps commit text from notifying people on GitHub or linking unrelated issues (`write_github_notes`). A backfilled older release does not say that `latest-v<major>` points at it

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

Once, after the first copy. A new package of a user account is private and not linked to the repository: the repository page shows no package, and the package link answers 404 to everyone but the owner until the package is made public and linked. Until it is public, nobody can pull the image the release notes name

1. On GitHub, open your profile, then **Packages > gameweaver**
2. Select **Package settings**
3. Under **Danger Zone**, select **Change visibility**, then **Public**, and confirm with the package name. **This cannot be undone**
4. On the package page, select **Connect repository** and choose `rwobig93/Gameweaver`
5. Check from a machine without a GHCR login: `docker buildx imagetools inspect ghcr.io/rwobig93/gameweaver:<version>`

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

### Rotate the GitHub token

`WT_GITHUB_MIRROR_TOKEN` serves the mirror, the GitHub release and the GHCR copy. Its scopes and reach: [ci.md](ci.md#github-token). Rotate it before it expires, or at once after a suspected leak:

1. After a leak, delete the old token first: GitHub > Settings > Developer settings > Personal access tokens > Tokens (classic)
2. Create a new classic token there with the same three scopes and an expiry date
3. In GitLab, Settings > CI/CD > Variables, replace the value of `WT_GITHUB_MIRROR_TOKEN`. Keep it protected, masked and hidden with "Expand variable reference" off, and scoped to environment `github`
4. Run the pipeline schedule and check that `mirror:github` passes. It checks the token even when there is nothing to push
5. Delete the old token on GitHub

### GitLab settings

Set once by a Maintainer or Owner; the pipeline cannot set them. The values named "read" come from the GitLab API on 2026-12-29

1. Job token push: **Settings > CI/CD > Job token permissions > Allow Git push requests to the repository** (`ci_push_repository_for_job_token_allowed`, read `true`). `main` and `develop` stay protected so job tokens cannot push to them (read: push by no one, merge by Developers and Maintainers, no force push)
2. Protected tag `v*`: **Settings > Repository > Protected tags**, allowed to create: the role of the users who merge to `main` (Developers + Maintainers). A job token pushes as the merging user, so a role missing here makes the tag push fail (read: `v*`, Developers + Maintainers)
3. Duplicate generic files: the pointer replaces files of the same name. With duplicates refused in the group (**Group > Settings > Packages and registries > Duplicate packages**, generic), add the exception `gameweaver-latest` (also `gameweaver-dryrun-latest` for the dry run); the exception `^gameweaver(-dryrun)?-latest$` has been in place in the group `applications` since 2026-12-21 and `scripts/setup-gitlab-project.sh` keeps it; otherwise the job deletes the old pointer file first, which needs the Maintainer role
4. Deleting packages needs the Maintainer role: the owner of the pipeline schedule that runs `release:cleanup` must have it (read: the owner of the one active schedule has the Owner role)
5. CI/CD variables (**Settings > CI/CD > Variables**): the signing variables ([CI storage](release-keys.md#ci-storage)) and `WT_GITHUB_MIRROR_TOKEN` ([Rotate the GitHub token](#rotate-the-github-token)). No `GITLAB_TOKEN` or test key variable is needed: the release notes call no API and the dry run makes its key in the job
6. Runner and project: `package:docker` needs a privileged runner that shares `/certs/client`, and the maximum artifact size must exceed the release artifacts ([Packaging and signing](ci.md#packaging-and-signing)). Fork pipelines, job log visibility and runner tags: [Runner and project hardening](ci.md#runner-and-project-hardening)
7. Pipeline variables: only Maintainers may set them (**Settings > CI/CD > Variables > Minimum role to use pipeline variables**, `ci_pipeline_variables_minimum_override_role`, read `maintainer`). A manual [release dry run](ci.md#release-dry-run) and a [backfill](#publish-an-older-release-on-github) therefore need a Maintainer. `scripts/setup-gitlab-project.sh` verifies it

### Retry a failed release

Retry `release:publish` from the pipeline page. Every step is idempotent:

- files already in `gameweaver/<version>` with the same SHA-256 are skipped; a file with other content fails the job, because release files are immutable
- a tag `v<version>` on the same commit is kept; on another commit the job fails and the tag is never moved
- an existing release gets its name and description updated, and only missing or changed links are written
- the pointer is skipped when it already holds this or a newer version

`release:github` has its own retry ([GitHub release](#github-release))

When a later job of the pipeline must change a release file, publish a new version instead. Re-running the whole pipeline of a tagged commit publishes nothing, because `release:prepare` finds no releasable change and writes no `VERSION`

### Develop snapshots and cleanup

`release:snapshot` (`develop` pushes) uploads the develop release directory to `gameweaver-dev/0.0.0-dev.<commit>` for test installs, unsigned unless `DEV_SIGNING=1`. It creates no tag, release or pointer. `release:cleanup` (scheduled pipelines) runs `scripts/ci/cleanup-snapshots.sh`, which deletes `gameweaver-dev` and `gameweaver-dryrun` versions older than 7 days and every superseded copy of a pointer file; `gameweaver` releases are never touched. Container tags are cleaned by the registry policy ([Container registry cleanup](release-builds.md#container-registry-cleanup))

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

## Self-update compatibility

A server rolls back by starting the previous version on a database restored from the pre-update snapshot, so the previous version must be able to restore it:

- The first release that can update itself must already contain the database restore code (`updates::db_restore`, run by `updates::self_update::prepare_boot` before migrations). Never ship self-update before restore
- Every release must read the update records of newer releases (`gw-update` `records.rs`: `update-request.json`, the helper's published status, `health.json`, `restore.json`). Add fields only with `#[serde(default)]`, never rename or remove one, and bump `RECORD_SCHEMA` only together with a reader for the old schema
- The update check URL and its fallback are compiled in from `GW_UPDATE_MANIFEST_URL` and `GW_UPDATE_FALLBACK_MANIFEST_URL` at build time ([addresses](#two-manifests-and-the-addresses-they-use)). The first is only the default of `updates.manifest_url`: an update changes the default, never a value an admin has set, and a set value is asked without the fallback. A build without them checks only after an admin sets one
- `0.1.0` has the `gameweaver-latest` address compiled in and finds the previous package only behind registry URLs. Later releases have it compiled in as the fallback. Keep the pointer published, and keep registry URLs in `manifest.json`
- Every release manifest lists the `update-helper-deb` and `update-helper-rpm` artifacts next to the server packages, and each release keeps its packages, `SHA256SUMS` and `SHA256SUMS.minisig2` next to each other: the server stages the installed release's package from there so the helper can roll back a package install. On GitHub they must be assets of the same `v<version>` release, so never remove assets from an older release

## Release keys

Releases are signed with minisign 2 SLH-DSA-SHA2-128s keys, and every binary embeds the current and the next public key from `keys/`. The key slots, offline generation, CI storage, rotation, the compromise playbook and the test keys are in [release-keys.md](release-keys.md); how the keys are checked is in [security.md](security.md#update-signing)

Back to the [developer guide](README.md).
