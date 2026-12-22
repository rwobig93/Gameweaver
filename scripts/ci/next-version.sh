#!/usr/bin/env bash
# Computes the next release version from the conventional commits since the latest release tag
# and writes it to the VERSION file, which the build jobs read (set-version.sh).
#
# Usage: scripts/ci/next-version.sh [--no-fetch]
#   --no-fetch  skip `git fetch --tags` (the release job fetches by itself)
#
# Env:
#   GW_REPO     repository to inspect; default is this repository
#   GW_OUT_DIR  directory that receives VERSION; default is the repository root
#
# Rules are in cliff.toml: only strict vX.Y.Z tags count as releases, a feat bumps the minor,
# a fix bumps the patch, and a breaking change bumps the minor while the major version is 0.
# Without any release tag the first version is 0.1.0.
#
# Prints the version without the leading v and writes it to VERSION. With nothing releasable
# since the latest tag it prints nothing, removes a stale VERSION and still exits 0.
# Exit: 0 done (with or without a version); 1 a shallow clone, a failed fetch, a missing tool
# or a version that is not a strict semantic version.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/release.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/release.sh"

next_version() {
    local fetch=1 latest next
    case "${1:-}" in
        "") ;;
        --no-fetch) fetch=0 ;;
        *) die "unknown argument: $1" ;;
    esac

    REPO="${GW_REPO:-$GW_ROOT}"
    local out_dir="${GW_OUT_DIR:-$GW_ROOT}"
    require_cmd git
    git cliff --version >/dev/null 2>&1 || die "missing required command: git-cliff"

    [[ "$(git -C "$REPO" rev-parse --is-shallow-repository)" == false ]] ||
        die "shallow clone: the release job needs the full history (GIT_DEPTH: 0)"
    if [[ "$fetch" == 1 ]] && git -C "$REPO" remote get-url origin >/dev/null 2>&1; then
        git -C "$REPO" fetch --tags --quiet origin || die "git fetch --tags failed"
    fi

    latest="$(latest_release_tag "$REPO")"
    next="$(git -C "$REPO" cliff --config "$GW_ROOT/cliff.toml" --bumped-version 2>/dev/null)" ||
        die "git cliff --bumped-version failed"
    [[ "$next" =~ $RELEASE_TAG_PATTERN ]] || die "git cliff returned '$next', not a vX.Y.Z version"

    rm -f "$out_dir/VERSION"
    if [[ "$next" == "$latest" ]]; then
        log_info "no releasable changes since ${latest:-the start}" >&2
        return 0
    fi

    mkdir -p "$out_dir"
    printf '%s\n' "${next#v}" >"$out_dir/VERSION"
    printf '%s\n' "${next#v}"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    next_version "$@"
fi
