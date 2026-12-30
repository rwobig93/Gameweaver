# Dependencies

Audience: developers and reviewers adding or updating dependencies.

Policy, supply-chain settings and the reasoning behind every exception in `deny.toml` and `web/pnpm-workspace.yaml`. The advisory jobs and ignore workflow are in [ci.md](ci.md#security-jobs) and [security.md](security.md#scheduled-advisory-audit); the risk view is in the [threat model](security/threat-model.md) (C4).

## Policy

- License: Gameweaver is MIT. Every shipped dependency must be permissive (`deny.toml` allow list: MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, Unicode-3.0, Zlib, CDLA-Permissive-2.0, 0BSD). GPL, AGPL and LGPL are never allowed. A weak-copyleft license such as MPL-2.0 needs a review and an explicit allow entry
- Source: crates.io only (`unknown-registry` and `unknown-git` deny). No git or path dependencies outside the workspace
- Crypto: aws-lc-rs is the only TLS crypto provider; `ring` is banned ([ADR 0001](adr/0001-tls-crypto-provider.md))
- Pins: Rust dependencies are declared once in the root `Cargo.toml` `[workspace.dependencies]` and builds use `--locked`. Web dependencies in `web/package.json` are exact versions and installs use `--frozen-lockfile`
- Features: workspace pins use `default-features = false`; each crate enables only what it uses
- Advisories: `audit:cargo-deny` and `audit:osv` gate every release (`release:publish` needs both). An ignore needs a reason and an expiry ([ci.md](ci.md#adding-an-ignore-with-an-expiry))

## Review checklist for a new dependency

1. Is it needed? Prefer the standard library or an existing dependency
2. Maintenance: recent releases, an active repository, no open unfixed advisory
3. License is on the allow list; `cargo deny check licenses` passes
4. Verify the exact version and API from the registry (not from memory) and pin it in `[workspace.dependencies]` or `web/package.json`
5. Features: `default-features = false`, then add only the needed ones; check `cargo tree -e features -i <crate>` for what it pulls in
6. Build scripts and proc macros: read `build.rs`; `cargo deny check bans` flags executables and interpreted scripts in the package. A new bypass needs a reason (see below)
7. Duplicate versions: `cargo deny check bans` warns on a second version of a crate; prefer a version that unifies, otherwise record the reason below
8. Web: the release must be older than `minimumReleaseAge` (3 days) when it is first installed; do not add `minimumReleaseAgeExclude` entries to get around it
9. `cargo deny check` and `bash scripts/ci/audit.sh` pass; update this page when an exception changes

## Rust: `deny.toml`

The keys were checked on 2026-12-21 against cargo-deny 0.22.3 (the CI version, run from the pipeline image): the full `advisories bans licenses sources` check reports no configuration errors or deprecation warnings. The local 0.20.2 accepts the same file. Targets in `[graph]` cover the four release targets, so Windows-only crates are checked too.

### Build-script bans and bypasses

`[bans.build]` denies executables and interpreted scripts shipped inside any crate that has a build script. Three bypasses exist; each was re-run on 2026-12-21 by removing it and reading the findings.

| Crate | Allowed files | Decision | Reason |
|---|---|---|---|
| `aws-lc-sys` | `aws-lc/crypto/**/*.pl`, `builder/prebuilt-nasm.sh` | keep | The perlasm generator scripts (`.pl`) and a NASM helper ship next to the pre-generated assembly. The build script (non-FIPS `cc` builder) runs none of them. The glob is already the narrowest that matches |
| `aws-lc-rs` | `scripts/run-*.sh`, `util/process-criterion-csv.rs` | narrowed | Was `scripts/*.sh` and `util/*.rs`; the four integration and valgrind runners and one benchmark helper are the only files found. A new maintainer script now fails the audit and gets a review |
| `zerocopy` | `cargo.sh`, `ci/*.sh` | keep | Maintainer and CI scripts shipped with the crate (pulled in by axum websockets, tungstenite and rand); its build script only runs `rustc --version` |

Re-check the globs when bumping these crates. cargo-deny can also pin a bypass to the hash of the build script (`build-script`); it is not used because every bump changes the hash and the globs already fail on new files.

### Licenses

`MPL-2.0` was removed from the allow list on 2026-12-21: no Rust dependency uses it, and cargo-deny warned about the unused entry. `winx` (pulled in by `cap-std` on Windows) is allowed as `Apache-2.0 WITH LLVM-exception`, a permissive exception.

### Duplicate versions

`multiple-versions = "warn"` stays: the duplicates come from upstream crates that move at different speeds and cannot be unified from this repository. On 2026-12-21 there were 20 (base64, block-buffer, constant_time_eq, cpufeatures, crypto-common, digest, getrandom, hashbrown, io-lifetimes, miniz_oxide, nom, rand, rand_core, sha1, syn, synstructure, tower-http, untrusted, windows-link and windows-sys); none is a security concern.

`windows-sys` (0.61.2 and 0.101.0) is accepted. The workspace pins 0.101.0 for the crates that call it directly (gw-common, gw-shim, gw-woven). 0.61.2 is the version tokio, mio, socket2, zip, rustix, rustls-platform-verifier and windows-service 0.8.1 use, and `cap-primitives` uses 0.61.2 alongside 0.101.0 through `fs-set-times`, `io-extras` and `winx`; lowering the workspace pin to 0.61 would remove no duplicate. Revisit when windows-service and tokio move to a newer windows-sys.

`tower-http` 0.6 and 0.7 is also a duplicate: 0.7.1 is the workspace pin and 0.6.11 comes from reqwest.

### Unused dependencies

The `unused_workspace_dependencies = "allow"` override was removed from `Cargo.toml`: cargo reports every `[workspace.dependencies]` entry that no crate uses, so a pin without a user now surfaces as a cargo warning.

### License inventory

`THIRD_PARTY_LICENSES.md` is generated for every release and shipped in every package ([release-builds.md](release-builds.md#third-party-licenses)). `packaging/licenses/about.toml` lists the same licenses as the `deny.toml` allow list and the generator fails when the two differ, so a new allowed license is added in both files in one change. `packaging/licenses/policy.json` holds the licenses only the web packages use (Unlicense, OFL-1.1); a dual-licensed web package passes when one alternative is accepted. A new license with no accepted alternative fails `package:licenses` instead of being left out of the file. Run `bash scripts/ci/licenses.sh --out temp/THIRD_PARTY_LICENSES.md` to check a dependency change locally (it installs `web/node_modules`).

### Windows program icon

`winresource` (MIT, pinned 0.1.34, checked on 2026-12-29) is a build dependency of gw-server and gw-woven that puts `assets/brand/gameweaver-transparent.ico` and version information into the Windows binaries. Its default `toml` feature is off, so it adds only `version_check`, which is already in the tree. It has no build script and needs no bypass. It runs `rc.exe` from the Windows SDK, and the build scripts call it only when the target is Windows.

### xz archives

`lzma-rust2` (Apache-2.0, 0.27.0 of 2026-12-20, checked on 2026-12-29) unpacks tar.xz files of game vendors in gw-common.

- Default features are off, only `std` and `xz` are on. The `optimization` feature holds all of its `unsafe` code; without it the crate forbids unsafe code. It has no build script, and its only dependency, `sha2`, is already in the tree
- No advisories in OSV. About 22 million downloads in 90 days
- `RatioReader` in `archive.rs` keeps the first error of a decoder and returns it again on every later read, because 0.27.0 can report a damaged block once and then an ordinary end
- Not chosen: `liblzma` and `xz2` bind the C library, `lzma-rs` had its last release in 2023, `xz4rust` has few users

## Web: `web/pnpm-workspace.yaml`

| Setting | Value | Effect |
|---|---|---|
| `minimumReleaseAge` | 4320 (3 days) | pnpm refuses to resolve a version published in the last 3 days |
| `minimumReleaseAgeExclude` | removed | `vite@8.4.4` and `msw@3.0.11` were excluded when they were fresh; both were published on 2026-12-15 and have passed the age gate, so the entries are gone. The lockfile passes `pnpm install --frozen-lockfile --lockfile-only` without them |
| `strictDepBuilds`, `allowBuilds: {}` | on, empty | no dependency runs a lifecycle script; one that wants to fails the install |
| `blockExoticSubdeps` | on | transitive git or tarball URLs are refused |
| `trustPolicy: no-downgrade` | on | a version published with weaker provenance than an earlier one is refused |

Scripts install with `pnpm install --frozen-lockfile`, and `web/package.json` uses exact versions only. A temporary `minimumReleaseAgeExclude` entry is allowed only for a security fix that cannot wait 3 days; list the package and exact version, and remove the entry in the next change.

## Review record (2026-12-21)

| Check | Result |
|---|---|
| `cargo deny check advisories bans licenses sources` (0.22.3) | clean; 21 warnings (20 duplicate crates, 1 unused license entry, now removed) |
| `osv-scanner` 2.8.0 over `Cargo.lock` (427 packages) and `web/pnpm-lock.yaml` (581 packages) | no issues; one ignore (RUSTSEC-2026-0543, chrono, expires 2027-03-31, see `osv-scanner.toml`) |
| `pnpm audit` | no known vulnerabilities |
| Production web licenses (`pnpm licenses list --prod`) | MIT, 0BSD, Unlicense, OFL-1.1 (fonts) and MPL-2.0 OR Apache-2.0 (dompurify, dual licensed); no GPL or AGPL |
| Rust licenses | every crate in the four-target graph is on the allow list, so no GPL or AGPL ships in the binaries |
| License inventory (`scripts/ci/licenses.sh`, cargo-about 0.9.3 in the pipeline image) | 355 crates and 87 production web packages listed with their texts; no license outside the allow list |
| Secret scan of the full git history (153 commits, all refs, gitleaks with the default rules, values redacted) | one match: a false positive on two generated-file path assignments in `scripts/ci/gen.sh`; no secret |
