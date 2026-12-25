#!/usr/bin/env bash
# Stands in for the docker CLI in the tests of copy-image-github.sh (github.sh): docker login and
# buildx imagetools inspect and create, on registries held in files. A manifest is any file whose
# SHA-256 names it; its second line is the image version.
#
# State below STUB_DOCKER:
#   manifests/<repository>/<hex>   the manifests of a repository
#   tags/<repository>/<tag>        the hex digest a tag points at
#   password                       the password every login must send on stdin
#   public                         when present, ghcr.io is readable without a login
#   broken                         when present, reading ghcr.io fails with another error than "not found"
#   corrupt                        when present, a copy arrives with other bytes
#   configs, hosts, args           DOCKER_CONFIG, DOCKER_HOST and arguments of every call
set -euo pipefail

state="${STUB_DOCKER:?}"
printf '%s\n' "$*" >>"$state/args"
printf '%s\n' "${DOCKER_CONFIG:-unset}" >>"$state/configs"
printf '%s\n' "${DOCKER_HOST:-unset}" >>"$state/hosts"

fail() {
    printf 'ERROR: %s\n' "$*" >&2
    exit 1
}

# Sets repository and tag or digest of <repository>:<tag> or <repository>@sha256:<hex>.
parse() {
    tag="" hex=""
    if [[ "$1" == *@sha256:* ]]; then
        repository="${1%@*}" hex="${1##*:}"
    else
        repository="${1%:*}" tag="${1##*:}"
    fi
}

authorize() {
    [[ "$repository" != ghcr.io/* || ! -e "$state/public" || "$1" != read ]] || return 0
    grep -qxF -- "${repository%%/*}" "$DOCKER_CONFIG/logins" 2>/dev/null ||
        fail "pull access denied, repository does not exist or may require authorization"
}

resolve() { # reference
    parse "$1"
    authorize read
    [[ "$repository" != ghcr.io/* || ! -e "$state/broken" ]] || fail "unexpected status from HEAD request: 500"
    if [[ -n "$tag" && -f "$state/tags/$repository/$tag" ]]; then hex="$(<"$state/tags/$repository/$tag")"; fi
    manifest="$state/manifests/$repository/$hex"
    [[ -n "$hex" && -f "$manifest" ]] || fail "$1: not found"
}

case "$1 ${2:-} ${3:-}" in
    "login --username "*)
        [[ "$4" == --password-stdin ]] || fail "the password must come on stdin"
        [[ "$(cat)" == "$(<"$state/password")" ]] || fail "unauthorized"
        printf '%s\n' "$5" >>"$DOCKER_CONFIG/logins"
        ;;
    "buildx imagetools inspect")
        resolve "$4"
        case "$5" in
            --raw) cat "$manifest" ;;
            --format) sed -n 2p "$manifest" ;;
            *) fail "unexpected inspect $5" ;;
        esac
        ;;
    "buildx imagetools create")
        [[ "$4" == --tag ]] || fail "unexpected create $4"
        target="$5"
        resolve "$6"
        source="$manifest" digest="$hex"
        parse "$target"
        authorize write
        mkdir -p "$state/manifests/$repository" "$state/tags/$repository"
        if [[ -e "$state/corrupt" ]]; then
            digest="$({ cat "$source"; printf 'x'; } | sha256sum | cut -d' ' -f1)"
            { cat "$source"; printf 'x'; } >"$state/manifests/$repository/$digest"
        else
            cp "$source" "$state/manifests/$repository/$digest"
        fi
        printf '%s' "$digest" >"$state/tags/$repository/$tag"
        ;;
    *) fail "unexpected docker $*" ;;
esac
