#!/usr/bin/env bash
# Builds the NSIS setup executables of one component for both Windows architectures with
# makensis, from the binaries of build:windows. The installers install per machine below
# %ProgramFiles%\Gameweaver, register the Windows service and the update helper service, keep
# configuration and data on upgrade and uninstall; layout and switches: docs/dev/windows-packaging.md.
# Setups are not signed; integrity comes from SHA256SUMS and its .minisig2.
#
# Usage: scripts/ci/package-nsis.sh <server|woven> <version> [--woven-bundle <dir>]
#                                   [--dist-dir <dir>] [--out-dir <dir>] [--arch x86_64|aarch64]
#   version         X.Y.Z, or a develop snapshot X.Y.Z-dev.<id> (a "+" is read as "."); any other
#                   pre-release builds nothing and exits 0
#   --woven-bundle  required for server, refused for woven: the dir with woven-bundle.json, its
#                   .minisig2 and every file it lists, installed to <install dir>\woven-bundle\
#   --dist-dir      default dist; holds <target>/ per architecture with gw-server.exe or
#                   gw-woven.exe and gw-shim.exe, and gw-update-helper.exe (build-windows.ps1)
#   --out-dir       default dist/packages
#   --arch          build one architecture only (default both, built in parallel)
#
# Output: <out-dir>/gameweaver-<component>-<version>-<x86_64|aarch64>-setup.exe
#
# Env:
#   REQUIRE_SIGNED_BUNDLE   1 refuses a bundle dir without woven-bundle.json.minisig2
#   GW_THIRD_PARTY_LICENSES license inventory installed next to the binaries as THIRD_PARTY_LICENSES.md;
#                           default dist/THIRD_PARTY_LICENSES.md (scripts/ci/licenses.sh)
#   SOURCE_DATE_EPOCH       timestamp of every packaged file; default the HEAD commit time
#
# Exit: 0 built or skipped (pre-release); 1 bad usage, missing input, failed check, or a
#   makensis older than NSIS_MIN_VERSION (linux-preflight.sh makensis).
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

readonly NSIS_DIR="$GW_ROOT/packaging/windows/nsis"

usage() {
    die "usage: scripts/ci/package-nsis.sh <server|woven> <version> [--woven-bundle <dir>] [--dist-dir <dir>] [--out-dir <dir>] [--arch x86_64|aarch64]"
}

# The SID Windows derives for a service name: S-1-5-80- plus the SHA-1 of the upper-cased
# UTF-16LE name as five little-endian 32-bit numbers (what `sc showsid` prints and what
# service install computes). The name must be ASCII.
service_sid() {
    local hex words="" i
    hex="$(printf '%s' "${1^^}" | xxd -p | tr -d '\n' | sed 's/\(..\)/\100/g' | xxd -r -p | sha1sum | cut -d' ' -f1)"
    for i in 0 8 16 24 32; do
        words+="-$((16#${hex:i+6:2}${hex:i+4:2}${hex:i+2:2}${hex:i:2}))"
    done
    printf 'S-1-5-80%s' "$words"
}

# Same checks as package-nfpm.sh and package-tarball.sh for the signed Woven bundle.
check_bundle() {
    local dir="$1" name
    [[ -f "$dir/woven-bundle.json" ]] || die "$dir has no woven-bundle.json"
    if [[ "${REQUIRE_SIGNED_BUNDLE:-0}" == 1 && ! -f "$dir/woven-bundle.json.minisig2" ]]; then
        die "REQUIRE_SIGNED_BUNDLE=1 but $dir has no woven-bundle.json.minisig2"
    fi
    while IFS= read -r name; do
        [[ -f "$dir/$name" ]] || die "the bundle manifest lists $name, which is not in $dir"
    done < <(sed -n 's/^.*"url": "\([A-Za-z0-9._+-]*\)".*$/\1/p' "$dir/woven-bundle.json")
}

stage_files() { # arch target stage
    local arch="$1" target="$2" stage="$3" bin_dir name
    bin_dir="$DIST_DIR/$target"
    [[ -d "$bin_dir" ]] || die "no build output at $bin_dir"
    mkdir -p "$stage"
    for name in "${BINARIES[@]}"; do
        [[ -f "$bin_dir/$name" ]] || die "missing build output $bin_dir/$name"
        cp "$bin_dir/$name" "$stage/$name"
    done
    cp "$GW_ROOT/LICENSE" "$stage/LICENSE"
    cp "$(third_party_licenses)" "$stage/THIRD_PARTY_LICENSES.md"
    cp "$GW_ROOT/$EXAMPLE" "$stage/$COMPONENT.example.toml"
    if [[ "$COMPONENT" == server ]]; then
        cp -R "$BUNDLE_DIR" "$stage/woven-bundle"
        find "$stage/woven-bundle" -type d -exec chmod 0755 {} +
        find "$stage/woven-bundle" -type f -exec chmod 0644 {} +
    fi
    find "$stage" -exec touch -h -d "@$EPOCH" {} +
}

build_arch() { # arch target
    local arch="$1" target="$2" stage out
    stage="$WORK/stage-$arch"
    stage_files "$arch" "$target" "$stage"
    out="$OUT_DIR/gameweaver-$COMPONENT-$VERSION-$arch-setup.exe"
    local defines=(
        "-DVERSION=$VERSION" "-DVERSION_NUM=$VERSION_NUM" "-DARCH=$arch" "-DSTAGE=$stage"
        "-DSERVICE_SID=$(service_sid "Gameweaver${COMPONENT^}")" "-DOUTFILE=$out"
    )
    [[ "$COMPONENT" != server ]] || defines+=("-DBUNDLE_DIR=$stage/woven-bundle")
    makensis -V2 -WX -INPUTCHARSET UTF8 "${defines[@]}" "$NSIS_DIR/$COMPONENT.nsi" >"$WORK/makensis-$arch.log" 2>&1 ||
        { cat "$WORK/makensis-$arch.log" >&2; die "makensis failed for $arch"; }
    [[ -f "$out" ]] || die "makensis wrote no $out"
    log_ok "$out ($(wc -c <"$out" | tr -d ' ') bytes, sha256 $(sha256sum "$out" | cut -d' ' -f1))"
}

main() {
    cd "$GW_ROOT" || exit 1
    [[ $# -ge 2 ]] || usage
    COMPONENT="$1"
    local raw_version="$2" only_arch=""
    shift 2

    BUNDLE_DIR="" DIST_DIR="dist" OUT_DIR="dist/packages"
    while [[ $# -gt 0 ]]; do
        [[ $# -ge 2 ]] || usage
        case "$1" in
            --woven-bundle) BUNDLE_DIR="$2" ;;
            --dist-dir) DIST_DIR="$2" ;;
            --out-dir) OUT_DIR="$2" ;;
            --arch) only_arch="$2" ;;
            *) usage ;;
        esac
        shift 2
    done
    case "$COMPONENT" in server | woven) ;; *) usage ;; esac
    case "$only_arch" in "" | x86_64 | aarch64) ;; *) usage ;; esac

    VERSION="${raw_version//+/.}"
    if [[ "$VERSION" =~ ^([0-9]+\.[0-9]+\.[0-9]+)(-dev\.[0-9A-Za-z]+)?$ ]]; then
        VERSION_NUM="${BASH_REMATCH[1]}"
    elif [[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+-[0-9A-Za-z.-]+$ ]]; then
        log_skip "pre-release $VERSION builds no installer"
        return 0
    else
        die "invalid version: $raw_version"
    fi

    if [[ "$COMPONENT" == server ]]; then
        [[ -n "$BUNDLE_DIR" ]] || die "the server setup needs --woven-bundle"
        check_bundle "$BUNDLE_DIR"
        BINARIES=(gw-server.exe gw-update-helper.exe)
        EXAMPLE="crates/gw-server/config/server.example.toml"
    else
        [[ -z "$BUNDLE_DIR" ]] || die "--woven-bundle is for the server setup only"
        BINARIES=(gw-woven.exe gw-shim.exe gw-update-helper.exe)
        EXAMPLE="crates/gw-woven/config/woven.example.toml"
    fi
    [[ -f "$GW_ROOT/$EXAMPLE" ]] || die "missing $EXAMPLE"
    third_party_licenses >/dev/null

    bash "$GW_ROOT/scripts/ci/linux-preflight.sh" makensis

    # makensis resolves a relative OutFile from the directory of the .nsi, so hand it an absolute path.
    mkdir -p "$OUT_DIR"
    OUT_DIR="$(cd "$OUT_DIR" && pwd)"

    EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || true)}"
    [[ "$EPOCH" =~ ^[0-9]+$ ]] || die "set SOURCE_DATE_EPOCH (no git history to take it from)"
    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT

    case "$only_arch" in
        x86_64) build_arch x86_64 x86_64-pc-windows-msvc ;;
        aarch64) build_arch aarch64 aarch64-pc-windows-msvc ;;
        *)
            # Solid LZMA compression keeps makensis on few cores, so the two architectures build
            # side by side; each has its own stage directory, log and output file.
            local x64_pid arm64_pid failed=0
            build_arch x86_64 x86_64-pc-windows-msvc &
            x64_pid=$!
            build_arch aarch64 aarch64-pc-windows-msvc &
            arm64_pid=$!
            wait "$x64_pid" || failed=1
            wait "$arm64_pid" || failed=1
            ((failed == 0)) || die "the $COMPONENT setup build failed for at least one architecture"
            ;;
    esac
}

# Sourced by the tests for service_sid; run as a script otherwise.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then main "$@"; fi
