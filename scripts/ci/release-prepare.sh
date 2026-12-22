#!/usr/bin/env bash
# Release preparation: computes the next version and, when there is one, writes the release
# notes and the changelog. Run by the release:prepare job on main.
#
# Usage: scripts/ci/release-prepare.sh [--no-fetch]
#
# Env: GW_REPO, GW_OUT_DIR and GITLAB_TOKEN as described in next-version.sh and release-notes.sh.
#
# Writes VERSION, RELEASE_NOTES.md and CHANGELOG.md to the repository root, or nothing when no
# commit since the latest release tag is releasable. Exit: 0 done; 1 a failure in a step.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=next-version.sh
source "$(dirname "${BASH_SOURCE[0]}")/next-version.sh"
# shellcheck source=release-notes.sh
source "$(dirname "${BASH_SOURCE[0]}")/release-notes.sh"

release_prepare() {
    local version
    version="$(next_version "$@")"
    if [[ -z "$version" ]]; then
        log_info "nothing to release"
        return 0
    fi
    log_info "next version $version"
    release_notes "$version"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    release_prepare "$@"
fi
