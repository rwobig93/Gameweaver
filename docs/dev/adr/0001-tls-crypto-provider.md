# ADR 0001: TLS crypto provider

Audience: developers and maintainers

- Status: accepted
- Date: 2026-12-17
- Scope: every crate and binary in the workspace

## Context

Gameweaver uses rustls for the mutual TLS channel between the server and Woven, for HTTPS served by the server, and for outbound TLS (OIDC, SMTP, update checks). rustls needs a crypto provider, and the two built-in choices are aws-lc-rs and ring. Both compile C and assembly, so the choice affects every release target:

- `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`, built with cargo-zigbuild in the pipeline image
- `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc`, built natively on the x64 Windows runner

Only Windows 11 x64, Ubuntu and the Alpine server container are tested and validated. The other targets, such as `aarch64` and Windows on ARM, are best effort: they are built in CI as smoke builds, with no validation and no release-blocking tests.

Release signing already uses post-quantum SLH-DSA (minisign 2), so the TLS channel should not be the weaker link against harvest-now-decrypt-later attacks. There is no paid code signing, so the decision must not depend on signed third-party installers on the runners.

## Decision

aws-lc-rs is the only crypto provider in the workspace.

- The root `Cargo.toml` pins `rustls`, `tokio-rustls` and `rcgen` with `default-features = false` and their `aws_lc_rs` feature. rcgen defaults to ring, so dropping the defaults matters
- rustls is built with `custom-provider`, which turns off the implicit default provider. A binary that forgets to install one fails at the first TLS config instead of picking one silently
- Every binary calls `rustls::crypto::aws_lc_rs::default_provider().install_default()` at the start of `main`, then passes that provider explicitly to `ServerConfig::builder_with_provider`, `ClientConfig::builder_with_provider` and `WebPkiClientVerifier::builder_with_provider`. rustls 0.23.49 deprecates the builders that read the process default; the installed default still serves libraries that build their own configs
- `deny.toml` bans the `ring` crate, so a dependency that pulls in the second provider fails `cargo deny`
- The Woven channel is TLS 1.3 only. The default aws-lc-rs key exchange list offers the hybrid post-quantum group `X25519MLKEM768` first, followed by `SECP384R1`, `X25519` and `SECP256R1`

The reference implementation is [`crates/gw-testkit/src/bin/tls_smoke.rs`](../../../crates/gw-testkit/src/bin/tls_smoke.rs).

## Options considered

| Criterion | aws-lc-rs (chosen) | ring |
| --- | --- | --- |
| Post-quantum key exchange | `X25519MLKEM768` on by default and preferred | None; the ring provider has no ML-KEM |
| FIPS | `rustls/fips` switches to the AWS-LC FIPS module (`aws-lc-fips-sys`) on all four targets | Not available |
| Maintenance | aws-lc-rs 1.20.0 and aws-lc-sys 0.48.0 released 2026-12-12, releases roughly monthly | 0.17.14 released 2025-03-11; security maintenance by the rustls team since RUSTSEC-2025-0007 |
| rustls default | Default provider feature of rustls 0.23.49 | Opt-in feature |
| Linux musl build | C compiler only (zig cc); pre-generated bindings, no CMake, Go or bindgen | C compiler only |
| Windows x64 build | MSVC `cl` plus NASM, or the NASM objects shipped in the crate | MSVC plus the objects shipped in the crate |
| Windows arm64 build | clang-cl required | clang required |
| Build cost | Larger C code base; the cold debug build of `tls_smoke` took about 4 minutes on a developer machine | Smaller |
| Licence | ISC, Apache-2.0, MIT, BSD-3-Clause combinations; all on the `deny.toml` allow list | Apache-2.0 AND ISC |

Build complexity no longer separates the two: both need only a C compiler for musl, and both need clang for Windows arm64. The research note that aws-lc-sys needs CMake under cargo-zigbuild applied to older releases; the current non-FIPS build uses the `cc` builder and never needs CMake on Linux or Windows. aws-lc-rs wins on post-quantum key exchange, a FIPS path and active maintenance, at the cost of longer cold builds.

## Toolchain prerequisites

| Runner | Target | Needs | Provided by |
| --- | --- | --- | --- |
| linux | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | zig, cargo-zigbuild, the musl Rust target | pipeline image 1.2.0 (zig 0.17.1, cargo-zigbuild 0.25.0); `scripts/ci/tls-smoke.sh` adds the target to the pinned toolchain |
| windows | `x86_64-pc-windows-msvc` | MSVC x64 tools, NASM | Visual Studio Build Tools (owner step); `nasm` from `windows-preflight.ps1 -Require aws-lc-rs` |
| windows | `aarch64-pc-windows-msvc` | MSVC ARM64 tools, clang-cl | Visual Studio Build Tools (owner step); `llvm` from `windows-preflight.ps1 -Require aws-lc-rs` |

The `aws-lc-rs` preflight feature installs `llvm` and `nasm`. CMake is only needed for a FIPS build and is no longer part of the feature; it stays in `scripts/ci/windows-tools.psd1` and can be requested by name.

Developer machines need the same tools for the same targets. A Windows x64 build without NASM still works because rustls enables the `prebuilt-nasm` feature of aws-lc-rs, which links the object files shipped in aws-lc-sys.

## Build hardening

- `AWS_LC_SYS_USE_SYSTEM=0` on the smoke jobs: aws-lc-sys otherwise auto-detects an AWS-LC install through `OPENSSL_DIR` or pkg-config and links it instead of its bundled sources
- `AWS_LC_SYS_PREBUILT_NASM=0` on the Windows smoke job: a missing NASM fails the build instead of falling back to the shipped object files, so the x64 assembly is built from source. Windows lint and test jobs do not set it and may use the shipped objects
- `deny.toml` bypasses the `bans.build` script check for the perlasm generators and maintainer scripts inside `aws-lc-sys` and `aws-lc-rs`. The non-FIPS build compiles pre-generated assembly and runs none of them. Re-check the globs when bumping either crate
- `Cargo.lock` pins every crate by checksum; bumps of `aws-lc-rs`, `aws-lc-sys` or `rustls` get the same review as a new build-script dependency

## Evidence

| Target | Build | Run | Where |
| --- | --- | --- | --- |
| `x86_64-pc-windows-msvc` | passed | exit 0 | developer machine, 2026-12-17: rustc 1.100.1, Visual Studio 2022 Build Tools, no NASM or clang-cl on `PATH` (shipped NASM objects) |
| `x86_64-unknown-linux-musl` | passed | exit 0 | `build:linux-smoke`, pipeline 1382, [job 6773](https://gitlab.wobig.tech/applications/gameweaver/-/jobs/6773) |
| `aarch64-unknown-linux-musl` | passed | not run (x64 runner) | `build:linux-smoke`, pipeline 1382, [job 6774](https://gitlab.wobig.tech/applications/gameweaver/-/jobs/6774) |
| `x86_64-pc-windows-msvc` | passed | exit 0 | `build:windows-tls-smoke` (NASM from source), pipeline 1382, [job 6775](https://gitlab.wobig.tech/applications/gameweaver/-/jobs/6775) |
| `aarch64-pc-windows-msvc` | passed | not run (x64 runner) | `build:windows-tls-smoke`, pipeline 1382, [job 6775](https://gitlab.wobig.tech/applications/gameweaver/-/jobs/6775) |

Developer machine output:

```text
tls_smoke: provider aws-lc-rs installed (fips mode: false)
tls_smoke: mutual TLS ok (Some(TLSv1_3), Some(X25519MLKEM768))
tls_smoke: client without certificate rejected (peer sent no certificates)
tls_smoke: in-memory SQLite 3.54.1 ok
tls_smoke: ok
```

Record the job links in this table after the first pipeline that runs both smoke jobs.

## Fallback

If aws-lc-rs cannot be built for a target after toolchain fixes (clang-cl, NASM), switch to ring in one change:

1. In the root `Cargo.toml`, replace `aws_lc_rs` with `ring` in the `rustls`, `tokio-rustls` and `rcgen` features
2. In `deny.toml`, ban `aws-lc-rs` and `aws-lc-sys` instead of `ring` and drop their build-script bypasses
3. Replace `aws_lc_rs::default_provider()` with `ring::default_provider()` in every binary and remove the `X25519MLKEM768` assertion from `tls_smoke`
4. Re-run both smoke jobs and update this ADR

The fallback loses post-quantum key exchange and the FIPS path.

## FIPS

Not enabled. Turning on the `fips` feature of `rustls` builds `aws-lc-fips-sys` (0.14.6 on 2026-12-17) instead of `aws-lc-sys`, which additionally needs CMake and Go on every runner, plus Ninja, NASM and bindgen (libclang) on Windows. The pipeline image ships neither CMake nor Go. Revisit if a deployment requires FIPS 140-3.

## Consequences

- Every Rust job now compiles AWS-LC and SQLite for `gw-testkit`, which lengthens cold builds; the cargo target caches absorb this on warm runs
- Tests that build a rustls config must install or pass the aws-lc-rs provider themselves, because the implicit default is off
- When `gw-server` or `gw-woven` depend on rustls, `build:windows-arm64-smoke` needs `aws-lc-rs` in `PREFLIGHT_TOOLS` for clang-cl
- Certificate signatures stay ECDSA P-256 (the rcgen default); post-quantum certificate signatures are outside this decision

## Versions

Checked on crates.io on 2026-12-17; versions are the ones resolved in `Cargo.lock`.

| Crate | Version | Note |
| --- | --- | --- |
| `rustls` | 0.23.49 | features `std`, `aws_lc_rs`, `custom-provider`; `prefer-post-quantum` is obsolete in this release |
| `tokio-rustls` | 0.26.6 | feature `aws_lc_rs` |
| `aws-lc-rs` | 1.20.0 | pulled in by rustls with `aws-lc-sys` and `prebuilt-nasm` |
| `aws-lc-sys` | 0.48.0 | non-FIPS `cc` builder |
| `rustls-webpki` | 0.103.17 | feature `aws-lc-rs` through rustls |
| `rcgen` | 0.14.12 | features `aws_lc_rs`, `pem` |
| `sqlx` | 0.9.1 | features `runtime-tokio`, `sqlite-bundled`; the `sqlite` umbrella feature is avoided because it enables extension loading |
| `libsqlite3-sys` | 0.40.0 | bundled SQLite 3.54.1 |
| `ring` | 0.17.14 | rejected, banned in `deny.toml` |

Not pinned yet: `rustls-platform-verifier` 0.7.1 and `webpki-roots` 1.0.12 are the current releases for outbound certificate verification; the change that adds outbound TLS picks one.

## Sources

- aws-lc-rs platform support: https://aws.github.io/aws-lc-rs/platform_support.html
- aws-lc-rs build requirements: https://aws.github.io/aws-lc-rs/requirements/windows.html and https://aws.github.io/aws-lc-rs/requirements/linux.html
- ring build requirements: https://github.com/briansmith/ring/blob/main/BUILDING.md
- ring maintenance: https://rustsec.org/advisories/RUSTSEC-2025-0007
- rustls 0.23.49 features and key exchange defaults: the crate source (`src/lib.rs`, `src/crypto/aws_lc_rs/mod.rs`) and https://docs.rs/rustls/0.23.49
- Crate versions and feature lists: https://crates.io/api/v1/crates/
