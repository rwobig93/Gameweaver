# Release keys

Audience: maintainers and the owner who holds the signing keys.

Every update is verified against two public keys embedded in each binary. This page is the key custody and incident procedure; the verification rules are in [security.md](security.md#update-signing) and the release flow in [release.md](release.md#packaging-signing-and-sbom). The adversarial tests that guard the channel are listed in [Tests](#tests).

## The keys

| Slot | Key ID | Public key | Role |
| --- | --- | --- | --- |
| Current | `072DE7A6B20128EC` | `keys/release-signing.pub` | Signs release manifests, Woven bundle manifests and `SHA256SUMS` |
| Next | `3C662A97DF500F03` | `keys/release-signing-next.pub` | Replaces the current key after a rotation or a compromise; never stored in CI |

- Format: minisign 2.x post-quantum SLH-DSA-SHA2-128s keys, password-protected; signatures are `.minisig2` files
- The server, Woven and the update helper embed both keys through `crates/gw-update/src/keys.rs`; a build without the next key does not compile. `gw-verify` embeds the same two keys
- The install scripts verify with `gw-verify`, which they trust only through the SHA-256 stamped into the script, so they need no minisign. minisign 2.0 or later is optional and only needed for an independent manual check:

```bash
minisign -Vm manifest.json -x manifest.json.minisig2 -p keys/release-signing.pub
```

minisign 0.12 and older cannot read SLH-DSA signatures

## Generate a key offline

Generate keys on an offline machine with minisign 2.0.1 or later, never in CI. SLH-DSA is the default (no `-E`) and minisign asks for a password:

```bash
minisign -G -p release-signing-next.pub -s release-signing-next.key
```

1. Commit only the `.pub` file
2. Put the secret key file and its password in the owner's offline backup, then delete the working copies
3. Check that the verifier reads the key: sign a scratch file with it, then run `gw-verify` built with the new key and `minisign -V` on the signature. Both must accept it, and `cargo nextest run -p gw-verify agree::` compares `gw-verify` with `minisign-verify` on the fixtures

## CI storage

| Variable | Content |
| --- | --- |
| `GW_MINISIGN_SECRET_KEY` | The second line of the secret key file. The signing job rebuilds the file with the first line `untrusted comment: minisign2 encrypted secret key` |
| `GW_MINISIGN_PASSWORD` | The key password |
| `GW_RPM_SIGNING_KEY`, `GW_RPM_SIGNING_PASSPHRASE` | The rpm key and its passphrase ([rpm signing](release-builds.md#rpm-signing)) |

- All four are protected, masked, hidden, scoped to the environment `production` and have "Expand variable reference" off (read with the GitLab API on 2026-12-29). The `GW_MINISIGN_SECRET_KEY` value is exactly the second line of the secret key file, without a carriage return
- Protected environments are a Premium feature, so the guard is the main-only rule on the signing jobs plus merge request review of every `.gitlab-ci.yml` and `.gitlab/ci/` change
- Only the current key is ever in CI. The next key exists only in the offline backup

## Offline backup

- The owner holds the secret key files and passwords of both keys offline, in two places
- Restore test once a year: restore the current key from the backup on an offline machine, sign a scratch file and verify it with `keys/release-signing.pub`. Record the date in the owner's own notes, not in the repository

## Rotation (planned)

1. Generate a new next key offline
2. Move the old next key into `keys/release-signing.pub` and the new key into `keys/release-signing-next.pub`
3. Replace the CI variables with the old next key, which is now the current key
4. Sign a `keys.json` statement with the old current key that retires it (the old next key as successor) and publish it with the release
5. Release. Installed binaries already trust the new current key because it was their next key

The next key is mandatory before v1.0.0: every shipped binary must already trust a replacement that was never in CI (see the release dry run in the release docs)

## Trust state

- The update helper keeps the highest version seen and the highest floor (`release/min-version`) per signer key ID, plus revoked key IDs and versions that failed, in its own work dir. The service accounts cannot write it, so deleting or rewriting the spool or the server's view cannot reset it
- A manifest is refused when it is not newer than the installed version, when its version is below the highest seen from any key that is not revoked, when its version is below the highest floor, or when it is more than one major version above the installed major
- A rollback is refused when the cached previous version is below the highest floor
- A Woven bundle manifest drives Woven updates only; a server self-update request that carries one is refused for its scope

## Compromise playbook

Use it when the current key or its password may have been exposed.

1. Stop the release pipeline: disable the scheduled and manual release jobs and lock `main`
2. Remove `GW_MINISIGN_SECRET_KEY` and `GW_MINISIGN_PASSWORD` from the CI variables
3. Publish an advisory with the affected release range and the steps below
4. Sign a revocation of the current key with the next key, offline. Installs that honor it drop the highest-seen and floor values recorded from manifests signed by the revoked key, so a version the attacker pushed high no longer blocks real releases. The current key cannot revoke the next key, so a thief cannot block this
5. Promote the next key to `keys/release-signing.pub`, ship a new next key in `keys/release-signing-next.pub` and put the promoted key into the CI variables
6. Keep the recovery release within one major version of the versions in the field, because larger jumps are refused
7. Raise `release/min-version` in the recovery release so manifests older than it stop installing
8. Tell admins to replace older `install.sh` and `install.ps1` copies and `gw-verify` checkers. They embed the revoked key and cannot see revocations
9. Audit every release signed since the suspected exposure: compare the published artifacts and manifests with a rebuild from the tagged commit

## Why the key is on a privileged shared runner

The linux runners stay privileged and cannot change (owner constraint), so the signing key is used on a shared privileged runner. The procedures on this page and these controls compensate:

- `release:sign-woven-bundle` and `release:sign` run only on `main` with `environment: production`. There are two signing points per release because the Woven bundle is signed before the server packages that contain it
- A release happens only through a reviewed `develop` to `main` merge
- The version floor and rollback protection limit what a signature from a stolen key can do on hosts that already saw a newer release
- The next-key slot makes the stolen key replaceable without trusting it
- Supply-chain checks run in every release pipeline: images are pinned by digest, and the dependency advisory audit (`audit:cargo-deny`, `audit:osv`) must pass before `release:publish` runs

Offline signing of the release manifest is the stronger option and is in the backlog

## Accepted residual risk

Manifests do not expire, so an attacker who can intercept the update fetch could withhold newer releases (a freeze attack). TLS to the release host with system roots and the latest-known release date shown in the UI mitigate it. The owner accepted this for a home self-hosted app

## Game catalog keys

The [game catalog](game-definitions.md#catalog-sync) has two minisign 2 (SLH-DSA) keys of its own. A release key signs no catalog and a catalog key signs no release

| Slot | Key ID | Public key | Secret half |
| --- | --- | --- | --- |
| Current | `C214C934C3FEDC6F` | `keys/catalog-signing.pub` | The owner's, and in the CI of the catalog project only |
| Next | `E780EB4187C6DF6E` | `keys/catalog-signing-next.pub` | The owner's; never in CI |

- The server embeds both public halves (`crates/gw-server/src/catalog/repo_sync/keys.rs`). Woven and the update helper do not use them
- The CI variables, the signing job and the rotation steps are in the catalog project's [pipeline page](https://gitlab.wobig.tech/applications/gameweaver-catalog/-/blob/main/docs/pipeline.md). A new next key also goes into `keys/catalog-signing-next.pub` here
- A server that accepted a catalog signed with the next key refuses the current one from then on. There is no revocation statement: after a compromise, rotate and publish with the next key at once. A server that has not seen such a publish still accepts the old key until it runs a release without it

## Tests

| Where | Covers |
| --- | --- |
| `crates/gw-update/tests/it/adversarial.rs` | Unknown and mismatched signatures, byte-level tampering, replay from persisted state, major jump, floor and rollback, revocation and recovery, unsafe artifact names, oversized and mismatched downloads, the two distinct embedded key IDs |
| `crates/gw-update/tests/it/verify.rs` | Per-rule verification of the signed fixtures |
| `crates/gw-update-helper/src/flow_tests.rs` | Helper side: tampered manifest or artifact in the spool, another component, links in the spool, bundle manifests in a server update, wrong install kind or target, rollback below the floor |
| `crates/gw-server/tests/it/update_security.rs` | Step-up and permissions for updates and `updates.*` settings, boot-only settings, no caller-chosen Woven artifact, token flood isolation, bundle files changed or linked after verification, static guards: `test-keys` only in dev-dependencies, the install scripts run the checker only after the stamped hash matched, no `eval`, `sh -c`, `curl ... \| sh`, `set -x`, `Invoke-Expression` or `ServicePointManager`, no token parameter, NSIS 3.11 minimum |
| `crates/gw-server/tests/it/woven_install.rs`, `woven_bundle.rs`, `woven_updates.rs`, `woven_auto_rollout.rs` | Token-gated downloads, bundle verification per source, pushes and the opt-in rollout |
| `crates/gw-verify/tests/it/` | The checker's exit codes, extra arguments, size limits and agreement with `minisign-verify` |
| `scripts/ci/test-install-scripts.sh`, `scripts/ci/test-windows-packaging.ps1` | The scripts against fake servers: wrong CA or host name never receives the token, tampered artifacts, manifests from unknown keys, scope and unexpected lines are refused, a checker that differs from the stamp never runs |
| `scripts/ci/tests/package-nsis.sh` | `makensis` below 3.11 fails the preflight |

### Test keys

`crates/gw-update/tests/fixtures/keys/` holds three throwaway test keys (current, next and a foreign key that is never embedded) whose secret halves are not committed. Without the original secret halves, add a fixture signed by an embedded test key this way: generate three new throwaway keys with `minisign -G -W`, re-sign every fixture and update the key IDs in the gw-update and gw-verify tests. The `test-keys` feature embeds only the test current and next keys and is never enabled in release builds

### Real-package rollback

A forced health failure after updating with the real `.deb`, `.rpm` and NSIS installer of a release candidate must roll back to the previous real package or installer, restore the database snapshot and leave running game servers attached. The cases need release artifacts and Linux VMs or Windows 11, and no automated test in the pipeline runs them with the real packages. After a change to the helper, its unit or the packages, repeat the case for deb (Ubuntu 24.04), rpm (best effort) and NSIS (Windows 11)

### Not covered by code tests

The success path of a Woven update from a signed release, end to end with a fake Woven and the real update handler, needs signatures over artifacts that exist at test time. No Rust signer for the minisign 2 format is available and no new fixture is signed with the test key (owner decision), so the release dry run covers it
