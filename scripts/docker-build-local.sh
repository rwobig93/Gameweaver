#!/usr/bin/env bash
# Builds the server image for one architecture from a local musl gw-server binary and a local Woven
# bundle directory, for testing the image. The pipeline builds the release image (scripts/ci/docker-build.sh).
#
# Usage: docker-build-local.sh --binary <gw-server> --bundle <dir> [--arch amd64|arm64] [--tag <tag>]
#
# An unsigned or test-key bundle is accepted; the server then reports the bundle as invalid.
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

usage() {
    sed -n '2,8p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit "${1:-0}"
}

binary="" bundle="" arch="" tag="gameweaver-server:local"
while (($#)); do
    case "$1" in
        --binary) binary="${2:?--binary needs a path}"; shift 2 ;;
        --bundle) bundle="${2:?--bundle needs a directory}"; shift 2 ;;
        --arch) arch="${2:?--arch needs amd64 or arm64}"; shift 2 ;;
        --tag) tag="${2:?--tag needs a value}"; shift 2 ;;
        -h | --help) usage 0 ;;
        *) log_error "unknown argument: $1"; usage 2 ;;
    esac
done

[[ -n "$binary" && -n "$bundle" ]] || usage 2
require_cmd docker
[[ -f "$binary" ]] || die "binary not found: $binary"
[[ -f "$bundle/woven-bundle.json" ]] || die "$bundle has no woven-bundle.json"

if [[ -z "$arch" ]]; then
    case "$(uname -m)" in
        x86_64 | AMD64) arch=amd64 ;;
        aarch64 | arm64) arch=arm64 ;;
        *) die "cannot detect the architecture; pass --arch" ;;
    esac
fi
[[ "$arch" == amd64 || "$arch" == arm64 ]] || die "--arch must be amd64 or arm64"

context="$GW_ROOT/temp/docker-build/context"
rm -rf "$context"
mkdir -p "$context/dist/$arch"
cp -R "$bundle" "$context/woven-bundle"
cp "$binary" "$context/dist/$arch/gw-server"
find "$context/woven-bundle" -type d -exec chmod 0755 {} +
find "$context/woven-bundle" -type f -exec chmod 0644 {} +
chmod 0755 "$context/dist/$arch/gw-server"

log_info "building $tag for linux/$arch"
docker buildx build --load --platform "linux/$arch" \
    --build-arg "REVISION=$(git -C "$GW_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)" \
    -f "$GW_ROOT/packaging/docker/Dockerfile.server" -t "$tag" "$context"
rm -rf "$context"
log_ok "built $tag"
