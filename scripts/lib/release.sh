#!/usr/bin/env bash
# Shared helpers for the release scripts (next-version.sh, release-notes.sh). Source this file
# after common.sh; do not execute it.

[[ -z "${GW_RELEASE_LIB_LOADED:-}" ]] || return 0
GW_RELEASE_LIB_LOADED=1

# A release tag: strict vMAJOR.MINOR.PATCH, no pre-release or build suffix.
readonly RELEASE_TAG_PATTERN='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

# Prints the highest release tag reachable from HEAD of repository $1, or nothing.
latest_release_tag() {
    git -C "$1" tag --list 'v*' --merged HEAD --sort=-v:refname | grep -E "$RELEASE_TAG_PATTERN" | head -n 1 || true
}
