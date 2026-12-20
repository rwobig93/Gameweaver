# Release

## Server image

`packaging/docker/Dockerfile.server` builds the server image from prebuilt static musl binaries (`dist/<amd64|arm64>/gw-server`) and the signed Woven bundle (`woven-bundle/`); nothing is compiled in the image. The pipeline job `package:docker` builds both platforms, the amd64 image is the validated one. Design points:

- Base `gcr.io/distroless/static-debian12:nonroot` pinned by index digest in the `FROM` line; refresh it with `docker buildx imagetools inspect gcr.io/distroless/static-debian12:nonroot` and re-check the Trivy gate when bumping
- Runs as uid 65532 with no shell. The bundle layer is root-owned, directories 0755 and files 0644 (the staging script sets the modes first, a numeric `--chmod` would also change the directories), and sits before the binary layer so both platforms share it. `/data` is created owned by 65532
- `GW_INSTALL_KIND=docker` selects the bundle location `/usr/share/gameweaver/woven-bundle/` and makes self-update answer 409 (see [architecture.md](architecture.md#self-update)). Environment sets `GW__HTTP__BIND=0.0.0.0:8080` and `GW__PATHS__DATA_DIR=/data`; the entrypoint reads `/config/server.toml` when present rather than requiring it
- The health check runs `gw-server healthcheck` against plain HTTP on 127.0.0.1:8080, so built-in TLS breaks it
- The Docker socket is never mounted anywhere: the server starts no containers and the socket is root on the host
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

## Linux tarballs

`scripts/ci/package-tarball.sh <server|woven> <target> <version> --verifier-dir <dir> [--woven-bundle <dir>]` builds `gameweaver-<component>-<version>-<target>.tar.gz` from the release binaries (`target/<target>/release`, or `--bin-dir`) and stamps `install.sh` with the version, registry location, package name, both release keys and the hash and size of the Linux `gw-verify` of both targets (`gameweaver-verify-<version>-<target>` files in the verifier dir). The server tarball needs the signed Woven bundle (`REQUIRE_SIGNED_BUNDLE=1` also demands its signature). Layout and verification: [linux-packaging.md](linux-packaging.md).

## Self-update compatibility

A server rolls back by starting the previous version on a database restored from the pre-update snapshot, so the previous version must be able to restore it:

- The first release that can update itself must already contain the database restore code (`updates::db_restore`, run by `updates::self_update::prepare_boot` before migrations). Never ship self-update before restore
- Every release must read the update records of newer releases (`gw-update` `records.rs`: `update-request.json`, the helper's published status, `health.json`, `restore.json`). Add fields only with `#[serde(default)]`, never rename or remove one, and bump `RECORD_SCHEMA` only together with a reader for the old schema
- The update check URL is compiled in from `GW_UPDATE_MANIFEST_URL` at build time (the `gameweaver-latest` generic package, version `stable`, of the release project). A build without it checks only after an admin sets `updates.manifest_url`
- Every release manifest lists the `update-helper-deb` and `update-helper-rpm` artifacts next to the server packages, and each release directory keeps `SHA256SUMS` and `SHA256SUMS.minisig2`: the server stages the installed release's package from there so the helper can roll back a package install

## Release keys

Releases are signed with minisign 2 SLH-DSA-SHA2-128s keys (post-quantum). Every binary embeds two public keys from `keys/`, so a compromised current key can be replaced without trusting it. How the keys are checked is in [security.md](security.md#update-signing)

| Slot | Key ID | Public key | Secret half |
| --- | --- | --- | --- |
| Current | `072DE7A6B20128EC` | `keys/release-signing.pub` | Password-protected; CI variables of the signing job only, plus the owner's offline backup |
| Next | `3C662A97DF500F03` | `keys/release-signing-next.pub` | Password-protected; offline backup only, never in CI |

`crates/gw-update/src/keys.rs` and `crates/gw-verify/src/lib.rs` embed both files with `include_str!`; a missing next key is a compile error. The next key is mandatory before v1.0.0: every shipped binary must already trust a replacement that was never in CI

### Verify a release file by hand

Manual checks need minisign 2.0 or later; 0.12 and older cannot read SLH-DSA signatures

```bash
minisign -Vm manifest.json -x manifest.json.minisig2 -p keys/release-signing.pub
```

### Generate a key offline

Generate keys on an offline machine with minisign 2.0.1, never in CI. The default mode is SLH-DSA (no `-E`) and minisign asks for a password

```bash
minisign -G -p release-signing-next.pub -s release-signing-next.key
```

- Commit only the `.pub` file
- Store the secret key and its password in the offline backup next to the current key, then delete the working copies
- minisign 2.0.1 reads the password from stdin when stdin is not a terminal, and exits 2 on a wrong password

### Rotate the keys (planned)

1. Generate a new next key offline
2. Move the current next key into `keys/release-signing.pub` and the new key into `keys/release-signing-next.pub`
3. Replace the signing job's CI variables with the old next key, which becomes current
4. Sign a `keys.json` statement with the old current key that names it in `revoke_key_id` and the old next key in `successor_key_id`, and publish it with the release
5. Release; installed binaries already trust the new current key because it was their next key

### Respond to a compromised current key

1. Sign a `keys.json` statement with the next key (offline) that revokes the current key, with the next key as successor. The current key cannot revoke the next key, so a thief cannot block this
2. Rotate as above in the same release, with a fresh next key
3. Helpers that verify the statement revoke the key and drop the highest-seen versions and floors it recorded, so versions a thief pushed up do not lock out later releases

The install scripts and `gw-verify` cannot see revocations: older scripts and checkers accept files signed by a revoked key until admins replace them

### Test keys

`crates/gw-update/tests/fixtures/keys/` holds three throwaway test keys (current, next and a foreign key that is never embedded) whose secret halves are not committed. Without the original secret halves, add a fixture signed by an embedded test key this way: generate three new throwaway keys with `minisign -G -W`, re-sign every fixture and update the key IDs in the gw-update and gw-verify tests. The `test-keys` feature embeds only the test current and next keys and is never enabled in release builds
