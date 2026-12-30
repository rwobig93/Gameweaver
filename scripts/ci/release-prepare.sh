#!/usr/bin/env bash
# Release preparation: computes the next version and, when there is one, writes the release
# notes and the changelog. Run by the release:prepare job on main.
#
# Usage: scripts/ci/release-prepare.sh [--no-fetch]
#
# Env: GW_REPO, GW_OUT_DIR and GITLAB_TOKEN as described in next-version.sh and release-notes.sh.
#
# Writes VERSION, RELEASE_NOTES.md and CHANGELOG.md to the repository root, or nothing when no
# commit since the latest release tag is releasable. Exit: 0 done; 1 a failure in a step or a
# built-in game catalog that is not a copy of a published one.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=next-version.sh
source "$(dirname "${BASH_SOURCE[0]}")/next-version.sh"
# shellcheck source=release-notes.sh
source "$(dirname "${BASH_SOURCE[0]}")/release-notes.sh"

# Prints the publish the built-in game catalog of <repository> was taken from; 0 or nothing when
# it is no copy of a published one.
builtin_catalog_sequence() {
    sed -n 's/^const SEQUENCE: u64 = \([0-9_]*\);$/\1/p' \
        "$1/crates/gw-server/src/catalog/builtin.rs"
}

# A server uses the newer of its built-in catalog and its last copy, so without a sequence the
# entries a release brings would never be used.
check_builtin_catalog() {
    local sequence
    sequence="$(builtin_catalog_sequence "$1")" || die "cannot read the built-in game catalog"
    [[ "${sequence//_/}" =~ ^[1-9][0-9]*$ ]] ||
        die "the built-in game catalog has no sequence: copy a published catalog and set SEQUENCE in crates/gw-server/src/catalog/builtin.rs"
    log_info "built-in game catalog $sequence"
}

release_prepare() {
    local version
    version="$(next_version "$@")"
    if [[ -z "$version" ]]; then
        log_info "nothing to release"
        return 0
    fi
    log_info "next version $version"
    check_builtin_catalog "${GW_REPO:-$GW_ROOT}"
    release_notes "$version"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    release_prepare "$@"
fi
