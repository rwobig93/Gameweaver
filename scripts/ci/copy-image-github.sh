#!/usr/bin/env bash
# Copies the server image of a release from the GitLab registry to GitHub's. Run by release:github
# and release:github-backfill before publish-github.sh, so the release notes never name a missing
# image.
#
# Usage: scripts/ci/copy-image-github.sh [--dry-run] <dir>
#   <dir>      the flat, signed release directory; its image-digest.txt names the image to copy
#   --dry-run  print the planned copy; no login and no registry request (same as GW_DRY_RUN=1)
#
# The directory and its signatures are checked first, so the copied reference is the signed one.
# Tags on ghcr.io/<repository in lower case>, each with the index digest of GitLab, so platform
# images and attestations are the same:
#   X.Y.Z            written once; a tag with other content fails the run
#   latest-v<major>  only for X.Y.Z, and only when it holds no newer version
# Only registries are contacted, never a docker daemon: the job needs no dind service. The logins
# are in a DOCKER_CONFIG of their own that is removed on exit, and the passwords go to docker on
# stdin. A new GHCR package is private: when the image cannot be read without a login the run warns
# and succeeds (docs/dev/release.md#make-the-image-package-public).
#
# Env:
#   VERSION file or GW_VERSION   the release version
#   CI_REGISTRY_IMAGE or GW_IMAGE   the repository image-digest.txt must name: $CI_REGISTRY_IMAGE/server
#   CI_REGISTRY, CI_REGISTRY_USER, CI_REGISTRY_PASSWORD   GitLab registry login with the job token
#   WT_GITHUB_MIRROR_TOKEN       GHCR login; needs the scope write:packages
#   GW_GITHUB_REPOSITORY         <owner>/<name> on GitHub
#   GW_REGISTRY_BASE, GW_RELEASE_PUBKEY   see check_release_dir
# Exit: 0 copied, already there, a dry run, or skipped on a main pipeline without VERSION; 1 a failed
#   check, login or copy, or a tag that must not be written.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

readonly GHCR="ghcr.io"

VERSION_PKG="" SOURCE="" DIGEST="" TARGET="" FOUND=""

usage() { die "usage: scripts/ci/copy-image-github.sh [--dry-run] <dir>"; }

# Sets SOURCE and DIGEST from image-digest.txt: a digest reference in this project's image and no other.
read_source() { # dir
    local image="${GW_IMAGE:-${CI_REGISTRY_IMAGE:+$CI_REGISTRY_IMAGE/server}}"
    [[ "$image" =~ ^[a-z0-9.:-]+(/[a-z0-9._-]+)+$ ]] || die "set GW_IMAGE or CI_REGISTRY_IMAGE to the image repository"
    [[ -f "$1/image-digest.txt" ]] || die "$1 has no image-digest.txt: there is no image to copy"
    SOURCE="$(<"$1/image-digest.txt")"
    DIGEST="${SOURCE#"$image@"}"
    [[ "$SOURCE" == "$image@"* && "$DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]] ||
        die "image-digest.txt must hold $image@sha256:<digest>, not '${SOURCE:0:200}'"
}

# A login of its own, away from any daemon: docker login would hand the password to one that answers.
isolate_docker() {
    unset DOCKER_CONTEXT DOCKER_AUTH_CONFIG DOCKER_TLS_VERIFY DOCKER_CERT_PATH BUILDX_BUILDER BUILDX_CONFIG
    export DOCKER_HOST="unix:///nonexistent/docker.sock"
    export DOCKER_CONFIG="$WORK/docker"
    mkdir -m 0700 "$DOCKER_CONFIG" "$WORK/anonymous"
}

login() { # registry user password hint
    printf '%s' "$3" | docker login --username "$2" --password-stdin "$1" >"$WORK/login" 2>&1 || {
        cat "$WORK/login" >&2
        die "docker login to $1 failed: $4"
    }
}

# Sets FOUND to the digest of a reference, or to nothing when the registry answers that it has no
# such manifest. Any other failure stops the run: an unreadable tag must not be overwritten.
# The digest is the hash of the raw manifest, as buildx 0.30.1 has no template for it.
read_digest() { # reference
    FOUND=""
    if docker buildx imagetools inspect "$1" --raw >"$WORK/manifest" 2>"$WORK/error"; then
        FOUND="sha256:$(sha256_of "$WORK/manifest")"
    elif ! grep -q ': not found$' "$WORK/error"; then
        cat "$WORK/error" >&2
        die "could not read $1"
    fi
}

# Tags the source image and reads the tag back.
copy_tag() { # tag
    docker buildx imagetools create --tag "$TARGET:$1" "$SOURCE" ||
        die "copying to $TARGET:$1 failed: WT_GITHUB_MIRROR_TOKEN needs write:packages and write access to the package"
    read_digest "$TARGET:$1"
    [[ "$FOUND" == "$DIGEST" ]] || die "$TARGET:$1 has the digest ${FOUND:-none} after the copy, not $DIGEST"
    log_ok "$TARGET:$1 is $DIGEST"
}

copy_version() {
    read_digest "$TARGET:$VERSION_PKG"
    if [[ "$FOUND" == "$DIGEST" ]]; then
        log_skip "$TARGET:$VERSION_PKG is already $DIGEST"
        return 0
    fi
    [[ -z "$FOUND" ]] || die "$TARGET:$VERSION_PKG exists with other content ($FOUND, this release is $DIGEST); release tags are never overwritten"
    copy_tag "$VERSION_PKG"
}

# The version label that packaging/docker/Dockerfile.server gives the image.
image_version() { # reference
    docker buildx imagetools inspect "$1" \
        --format '{{index (index .Image "linux/amd64").Config.Labels "org.opencontainers.image.version"}}'
}

move_latest() {
    is_plain_release "$VERSION_PKG" || return 0
    local major="${VERSION_PKG%%.*}" tag current
    tag="latest-v$major"
    read_digest "$TARGET:$tag"
    if [[ "$FOUND" == "$DIGEST" ]]; then
        log_skip "$TARGET:$tag is already $DIGEST"
        return 0
    fi
    if [[ -n "$FOUND" ]]; then
        current="$(image_version "$TARGET@$FOUND")" || die "could not read the version of $TARGET:$tag"
        is_plain_release "$current" && [[ "${current%%.*}" == "$major" ]] ||
            die "$TARGET:$tag holds an image with the version '$current', not a $major.x.y release; check it on GitHub"
        case "$(semver_compare "$VERSION_PKG" "$current")" in
            -1)
                log_skip "$TARGET:$tag stays at the newer $current"
                return 0
                ;;
            0) die "$TARGET:$tag holds another image of $VERSION_PKG; check it on GitHub" ;;
        esac
    fi
    copy_tag "$tag"
}

# What a user without a login gets, which the release notes promise.
check_public() {
    if DOCKER_CONFIG="$WORK/anonymous" docker buildx imagetools inspect "$TARGET:$VERSION_PKG" --raw >/dev/null 2>"$WORK/error"; then
        log_ok "$TARGET:$VERSION_PKG can be pulled without a login"
        return 0
    fi
    log_warn "$(tail -n 1 "$WORK/error")"
    log_warn "$TARGET:$VERSION_PKG CANNOT BE PULLED WITHOUT A LOGIN, but the release notes tell users to pull it: make the package public (docs/dev/release.md#make-the-image-package-public)"
}

main() {
    local dry="${GW_DRY_RUN:-0}"
    if [[ "${1:-}" == --dry-run ]]; then
        dry=1
        shift
    fi
    [[ $# -eq 1 && "$1" != -* ]] || usage
    local dir="$1"
    [[ $- != *x* ]] || die "shell tracing (set -x) is on: it would print the token"
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi

    VERSION_PKG="$(package_version)"
    is_dev_snapshot "$VERSION_PKG" && die "develop snapshots stay on GitLab"
    if [[ "$dry" != 1 ]]; then
        [[ "$(registry_package "$VERSION_PKG")" == gameweaver ]] || die "only releases of the package gameweaver are copied to GitHub (GW_REGISTRY_PACKAGE)"
        [[ -z "${CI_ENVIRONMENT_NAME:-}" || -z "${GW_RELEASE_PUBKEY:-}" ]] ||
            die "GW_RELEASE_PUBKEY is set in a job of environment ${CI_ENVIRONMENT_NAME:-}; it is for the tests and the dry run only"
    fi
    check_release_dir "$dir" "$VERSION_PKG" 1
    read_source "$dir"
    TARGET="$(github_image)"

    if [[ "$dry" == 1 ]]; then
        printf '[dry-run] docker buildx imagetools create --tag %s:%s %s\n' "$TARGET" "$VERSION_PKG" "$SOURCE"
        if is_plain_release "$VERSION_PKG"; then
            printf '[dry-run] docker buildx imagetools create --tag %s:latest-v%s %s (unless it holds a newer version)\n' \
                "$TARGET" "${VERSION_PKG%%.*}" "$SOURCE"
        fi
        return 0
    fi

    require_cmd docker
    [[ -n "${WT_GITHUB_MIRROR_TOKEN:-}" ]] ||
        die "WT_GITHUB_MIRROR_TOKEN is not set: only jobs of environment github on protected branches get it (docs/dev/ci.md#github-mirror)"
    [[ -n "${CI_REGISTRY:-}" && -n "${CI_REGISTRY_USER:-}" && -n "${CI_REGISTRY_PASSWORD:-}" ]] ||
        die "CI_REGISTRY, CI_REGISTRY_USER and CI_REGISTRY_PASSWORD are needed to read the image from GitLab"
    export -n WT_GITHUB_MIRROR_TOKEN CI_REGISTRY_PASSWORD

    WORK="$(mktemp -d)"
    trap 'rm -rf "${WORK:-}"' EXIT
    isolate_docker
    local owner="${GW_GITHUB_REPOSITORY%%/*}"
    login "$CI_REGISTRY" "$CI_REGISTRY_USER" "$CI_REGISTRY_PASSWORD" "the job token cannot read the registry"
    login "$GHCR" "${owner,,}" "$WT_GITHUB_MIRROR_TOKEN" "check WT_GITHUB_MIRROR_TOKEN (docs/dev/ci.md#github-token)"

    read_digest "$SOURCE"
    [[ "$FOUND" == "$DIGEST" ]] ||
        die "GitLab's registry no longer has $SOURCE: the image of $VERSION_PKG cannot be copied to GitHub"

    copy_version
    move_latest
    check_public
}

main "$@"
