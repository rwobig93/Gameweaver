#!/bin/sh
# Trivy scans for the server image and its Dockerfiles. Runs on the pinned Trivy image
# (TRIVY_IMAGE, Alpine, POSIX sh only: no bash, curl or jq).
#
# Usage: scripts/ci/container-scan.sh <config|image|rescan>
#   config   misconfiguration scan of packaging/docker; fails on High or Critical
#   image    scans the image package:docker just pushed, by the digest in image-digest.txt, for each
#            platform; fails on fixed High or Critical vulnerabilities; writes
#            container-scan-<arch>.json and container-scan-<arch>.cdx.json (CycloneDX)
#   rescan   scans :develop and every :latest-v<major> tag of the registry repository (scheduled
#            audit); every tag is scanned before the job fails. A repository without any such tag
#            fails; only a registry that answers 404 to the tag listing (no such repository,
#            as in a project that never pushed an image) skips
#
# Env:
#   GW_IMAGE                  image repository; default $CI_REGISTRY_IMAGE/server
#   GW_SCAN_PLATFORMS         platforms to scan; default "linux/amd64 linux/arm64"
#   GW_SCAN_RETRY_PAUSE       rescan: seconds between the three tries of a registry request;
#                             default 10
#   CI_REGISTRY, CI_REGISTRY_USER, CI_REGISTRY_PASSWORD   registry credentials of the job
#                             (read by Trivy as TRIVY_USERNAME and TRIVY_PASSWORD, never printed)
#   CI_JOB_TOKEN, CI_SERVER_URL   rescan: registry pull token and tag listing
#   CI_COMMIT_BRANCH          image: the main branch needs a VERSION file, else there is no image
# Trivy reads .trivyignore from the working directory; every entry needs an expiry
# (`CVE-... exp:YYYY-MM-DD`) and a reason (docs/dev/ci.md).
# The vulnerability database comes from the public mirrors Trivy defaults to
# (mirror.gcr.io/aquasec/trivy-db, then ghcr.io/aquasecurity/trivy-db).
# Exit: 0 clean or nothing to scan; 1 findings, a missing or malformed input, a failed registry
# request, or a tool error.
set -eu

SEVERITY="HIGH,CRITICAL"
PLATFORMS="${GW_SCAN_PLATFORMS:-linux/amd64 linux/arm64}"
RETRY_PAUSE="${GW_SCAN_RETRY_PAUSE:-10}"

log() { printf '[%s] %s\n' "$1" "$2"; }
die() {
    log fail "$1" >&2
    exit 1
}

IMAGE="${GW_IMAGE:-${CI_REGISTRY_IMAGE:+$CI_REGISTRY_IMAGE/server}}"

check_inputs() {
    case "$IMAGE" in
        "" | *[!a-z0-9./:_-]*) die "set GW_IMAGE or CI_REGISTRY_IMAGE to the image repository" ;;
    esac
    for platform in $PLATFORMS; do
        case "$platform" in
            linux/amd64 | linux/arm64) ;;
            *) die "unsupported platform: $platform" ;;
        esac
    done
    if [ -n "${CI_REGISTRY_PASSWORD:-}" ]; then
        TRIVY_USERNAME="${CI_REGISTRY_USER:-gitlab-ci-token}"
        TRIVY_PASSWORD="$CI_REGISTRY_PASSWORD"
        export TRIVY_USERNAME TRIVY_PASSWORD
    fi
}

scan_config() {
    trivy config --exit-code 1 --severity "$SEVERITY" packaging/docker
}

# One platform of one image reference; sets SCAN_FAILED when the gate trips. The report runs
# first (and downloads the database); the gate run is a table so the log lists the findings.
scan_platform() { # reference platform output-prefix
    reference="$1"
    platform="$2"
    out="$3"
    common="--scanners vuln --ignore-unfixed --severity $SEVERITY --image-src remote --platform $platform"
    log info "scanning $reference ($platform)"
    # shellcheck disable=SC2086
    trivy image $common --exit-code 0 --format json --output "$out.json" "$reference"
    # shellcheck disable=SC2086
    trivy image $common --skip-db-update --exit-code 0 --format cyclonedx --output "$out.cdx.json" "$reference"
    # shellcheck disable=SC2086
    if ! trivy image $common --skip-db-update --exit-code 1 --format table "$reference"; then
        SCAN_FAILED=1
    fi
}

scan_image() {
    if [ ! -f image-digest.txt ]; then
        if [ "${CI_COMMIT_BRANCH:-}" = main ] && [ ! -f VERSION ]; then
            log skip "main pipeline without a VERSION file: no image was built"
            return 0
        fi
        if [ "${CI_COMMIT_BRANCH:-}" = develop ]; then
            log skip "no image-digest.txt: develop moved on and the newer pipeline scans :develop"
            return 0
        fi
        die "image-digest.txt is missing (package:docker produced no digest)"
    fi
    reference="$(head -n 1 image-digest.txt)"
    case "$reference" in
        "$IMAGE"@sha256:*) ;;
        *) die "image-digest.txt does not name $IMAGE@sha256:<digest>" ;;
    esac
    digest="${reference#"$IMAGE"@sha256:}"
    case "$digest" in
        *[!0-9a-f]* | "") die "image-digest.txt holds a malformed digest" ;;
    esac
    [ "${#digest}" -eq 64 ] || die "image-digest.txt holds a malformed digest"
    for platform in $PLATFORMS; do
        scan_platform "$reference" "$platform" "container-scan-${platform#linux/}"
    done
}

# GET with one request header, tried three times. Sets RESPONSE to the body and returns 0; returns
# 2 at once on HTTP 404 and 1 when every try failed (RESPONSE then holds the wget message).
fetch() { # header url
    attempt=1
    while :; do
        if RESPONSE="$(wget -qO- -T 30 --header "$1" "$2" 2>&1)"; then
            return 0
        fi
        case "$RESPONSE" in
            *"server returned error: HTTP/"*" 404 "*) return 2 ;;
        esac
        [ "$attempt" -lt 3 ] || return 1
        log warn "request failed (try $attempt of 3): $RESPONSE" >&2
        attempt=$((attempt + 1))
        sleep "$RETRY_PAUSE"
    done
}

# Sets TAGS to the tags of the repository, one per line, through the registry API with the job
# token (pull scope). Returns 2 when the registry has no such repository.
list_tags() {
    path="${IMAGE#"$CI_REGISTRY"/}"
    [ "$path" != "$IMAGE" ] || die "$IMAGE is not on $CI_REGISTRY"
    auth="$(printf 'gitlab-ci-token:%s' "$CI_JOB_TOKEN" | base64 | tr -d '\n')"
    fetch "Authorization: Basic $auth" \
        "$CI_SERVER_URL/jwt/auth?service=container_registry&scope=repository:$path:pull" ||
        die "could not get a registry token: $RESPONSE"
    token="$(printf '%s' "$RESPONSE" | sed -n 's/.*"token":"\([^"]*\)".*/\1/p')"
    [ -n "$token" ] || die "the registry token response has no token"
    status=0
    fetch "Authorization: Bearer $token" "https://$CI_REGISTRY/v2/$path/tags/list" || status=$?
    [ "$status" -ne 2 ] || return 2
    [ "$status" -eq 0 ] || die "could not list the tags of $IMAGE: $RESPONSE"
    TAGS="$(printf '%s\n' "$RESPONSE" |
        sed -n 's/.*"tags":\[\([^]]*\)\].*/\1/p' | tr ',' '\n' | tr -d '"')"
}

scan_rescan() {
    : "${CI_REGISTRY:?CI_REGISTRY is not set}" "${CI_JOB_TOKEN:?CI_JOB_TOKEN is not set}" "${CI_SERVER_URL:?CI_SERVER_URL is not set}"
    status=0
    list_tags || status=$?
    if [ "$status" -eq 2 ]; then
        log skip "the registry has no repository $IMAGE: no image was pushed yet"
        return 0
    fi
    tags="$(printf '%s\n' "$TAGS" | grep -E '^(develop|latest-v[0-9]+)$' || true)"
    [ -n "$tags" ] || die "$IMAGE has no develop or latest-v<major> tag: nothing was scanned"
    for tag in $tags; do
        for platform in $PLATFORMS; do
            scan_platform "$IMAGE:$tag" "$platform" "container-rescan-$tag-${platform#linux/}"
        done
    done
}

[ $# -eq 1 ] || die "usage: container-scan.sh <config|image|rescan>"
SCAN_FAILED=0
case "$1" in
    config) scan_config ;;
    image | rescan)
        check_inputs
        if [ "$1" = image ]; then scan_image; else scan_rescan; fi
        [ "$SCAN_FAILED" -eq 0 ] || die "High or Critical vulnerabilities with a fix were found"
        ;;
    *) die "usage: container-scan.sh <config|image|rescan>" ;;
esac
log ok "$1 scan finished"
