#!/usr/bin/env bash
# Builds the static Linux release binaries for one musl target with cargo-zigbuild and copies
# them to dist/<target>/.
#
# Usage: scripts/ci/build-linux.sh <target> [--smoke | --profile <dist|snapshot>]
#   target     x86_64-unknown-linux-musl | aarch64-unknown-linux-musl
#   --smoke    the unoptimized smoke profile with plain `cargo zigbuild` instead of
#              `cargo auditable zigbuild` (merge request build check)
#   --profile  cargo profile of the release binaries: dist (default, thin LTO, 16 codegen units, releases) or
#              snapshot (workspace crates at opt-level 1, no LTO, develop snapshots)
#
# Builds gw-server, gw-woven, gw-shim, gw-update-helper and gw-verify with that profile and
# `--locked`. gw-server embeds web/dist, so run scripts/ci/build-web.sh first (the pipeline
# passes web/dist as an artifact); the build refuses to continue without a valid
# web/dist/build-id.txt.
#
# Env:
#   GW_VERSION           version to stamp (see set-version.sh); default 0.0.0-dev+<commit>
#   SOURCE_DATE_EPOCH    default: commit time of HEAD
#   RUSTFLAGS            replaced by the path remapping flags; builds must not depend on the
#                        checkout, cargo home or rustup home location
#
# After the build it checks that the binaries are static, that aws-lc was compiled without CPU
# jitter entropy, and prints each file's size and SHA-256. On a runner of the same architecture it
# also runs `gw-verify keys` and checks that `gw-server version` prints the stamped version.
# Exit: 0 built and checked; 1 bad usage, missing tool or a failed check.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=set-version.sh
source "$(dirname "${BASH_SOURCE[0]}")/set-version.sh"

cd "$GW_ROOT" || exit 1

readonly USAGE="usage: scripts/ci/build-linux.sh <x86_64-unknown-linux-musl|aarch64-unknown-linux-musl> [--smoke | --profile <dist|snapshot>]"
readonly TARGET="${1:-}"
case "$TARGET" in
    x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) ;;
    *) die "$USAGE" ;;
esac
shift
MODE=""
PROFILE="dist"
case "${1:-}" in
    "") ;;
    --smoke) MODE="--smoke" PROFILE="smoke" ;;
    --profile)
        case "${2:-}" in
            dist | snapshot) PROFILE="$2" ;;
            *) die "unknown profile: ${2:-} ($USAGE)" ;;
        esac
        shift
        ;;
    *) die "unknown option: $1 ($USAGE)" ;;
esac
[[ $# -le 1 ]] || die "$USAGE"
readonly MODE PROFILE

readonly PACKAGES=(gw-server gw-woven gw-shim gw-update-helper gw-verify)
readonly OUT="dist/$TARGET"
readonly PROFILE_DIR="target/$TARGET/$PROFILE"

for cmd in rustup cargo cargo-zigbuild zig git sha256sum; do
    require_cmd "$cmd"
done
if [[ "$MODE" != "--smoke" ]]; then
    require_cmd cargo-auditable
fi

BUILD_ID_FILE="web/dist/build-id.txt"
[[ -f "$BUILD_ID_FILE" ]] || die "$BUILD_ID_FILE is missing: build the web app first (scripts/ci/build-web.sh)"
[[ "$(tr -d '[:space:]' <"$BUILD_ID_FILE")" =~ ^[A-Za-z0-9._-]{1,64}$ ]] || die "$BUILD_ID_FILE holds an invalid build id"

set_version

export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
# Remap the checkout, cargo home and rustup home so paths in panics and debug data do not
# depend on where the runner placed them.
remap=(--remap-path-prefix="$GW_ROOT=/build")
[[ -n "${CARGO_HOME:-}" && "$CARGO_HOME" != "$GW_ROOT"/* ]] && remap+=(--remap-path-prefix="$CARGO_HOME=/cargo")
[[ -n "${RUSTUP_HOME:-}" ]] && remap+=(--remap-path-prefix="$RUSTUP_HOME=/rustup")
export RUSTFLAGS="${remap[*]}"
export CARGO_INCREMENTAL=0
# aws-lc always compiles its bundled sources and without CPU jitter entropy (also set in
# .cargo/config.toml, repeated so a build started outside the repository root behaves the same).
export AWS_LC_SYS_USE_SYSTEM=0
export AWS_LC_SYS_NO_JITTER_ENTROPY=1

log_info "rustup target add $TARGET"
rustup target add "$TARGET"

pkg_args=()
for pkg in "${PACKAGES[@]}"; do
    pkg_args+=(-p "$pkg")
done

if [[ "$MODE" == "--smoke" ]]; then
    log_info "cargo zigbuild ($PROFILE profile, $TARGET)"
    cargo zigbuild --profile "$PROFILE" --locked --target "$TARGET" "${pkg_args[@]}"
else
    log_info "cargo auditable zigbuild ($PROFILE profile, $TARGET)"
    cargo auditable zigbuild --profile "$PROFILE" --locked --target "$TARGET" "${pkg_args[@]}"
fi

log_peak_memory
rm -rf "$OUT"
mkdir -p "$OUT"
for pkg in "${PACKAGES[@]}"; do
    [[ -f "$PROFILE_DIR/$pkg" ]] || die "build produced no $PROFILE_DIR/$pkg"
    cp "$PROFILE_DIR/$pkg" "$OUT/$pkg"
done

# aws-lc's CPU jitter entropy sources would be objects under a jitterentropy directory.
jitter="$(find "$PROFILE_DIR/build" -path '*aws-lc-sys*' -iname '*jitterentropy*' -print -quit 2>/dev/null || true)"
[[ -z "$jitter" ]] || die "aws-lc was built with CPU jitter entropy: $jitter"

for pkg in "${PACKAGES[@]}"; do
    if command -v file >/dev/null 2>&1; then
        description="$(file -b "$OUT/$pkg")"
        [[ "$description" == *"statically linked"* || "$description" == *"static-pie linked"* ]] || die "$pkg is not statically linked: $description"
    fi
    log_info "$(printf '%-18s %10s bytes  sha256 %s' "$pkg" "$(stat -c %s "$OUT/$pkg")" "$(sha256sum "$OUT/$pkg" | cut -d' ' -f1)")"
done

if [[ "$TARGET" == "$(uname -m)-unknown-linux-musl" ]]; then
    got="$("$OUT/gw-server" version)"
    [[ "$got" == "gw-server $GAMEWEAVER_VERSION" ]] || die "gw-server version printed '$got', expected 'gw-server $GAMEWEAVER_VERSION'"
    log_ok "$got"
    keys_output="$("$OUT/gw-verify" keys)"
    printf '%s\n' "$keys_output"
    [[ "$(grep -cE '^(current|next) [0-9A-F]{16}$' <<<"$keys_output")" == 2 ]] || die "gw-verify keys did not print both release key IDs"
else
    log_skip "not running $TARGET binaries on a $(uname -m) runner"
fi

log_ok "built $TARGET into $OUT ($(du -sh "$OUT" | cut -f1))"
