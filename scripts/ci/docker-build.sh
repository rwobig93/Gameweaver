#!/usr/bin/env bash
# Builds and pushes the multi-platform server image (linux/amd64 and linux/arm64) from the
# prebuilt musl binaries and the signed Woven bundle, with BuildKit provenance and SBOM
# attestations. Run by package:docker against the dind service.
#
# Usage: scripts/ci/docker-build.sh [--no-push] [--bundle <dir>] [--dist <dir>] [--out <file>]
#   --no-push  build both platforms with the same builder, context and attestations, but write an
#              OCI archive into the work directory instead of pushing: no registry login, no tags,
#              no digest file (merge request pipelines, test:docker-build)
#   --bundle  the Woven bundle directory; default woven-bundle
#   --dist    build outputs with <target>/gw-server for both musl targets; default dist
#   --out     where the pushed digest is recorded; default image-digest.txt
#
# Tags (owner decision):
#   develop snapshot (0.0.0-dev.<commit>)  :develop only, overwritten by every develop pipeline. It
#       is pushed only while the commit is still the head of develop, so an older pipeline that
#       finishes late cannot move the tag back
#   release X.Y.Z                          :X.Y.Z (immutable) and :latest-vX (moves to the newest
#       release of major X); no bare :latest and no :X.Y tag
#   pre-release X.Y.Z-<pre>                :X.Y.Z-<pre> only
#   release dry run (GW_REGISTRY_PACKAGE=gameweaver-dryrun)  :dryrun only, overwritten by every dry run
#       and removed by the registry cleanup policy; no version tag and no :latest-vX is touched
# A release is pushed by digest first. When :X.Y.Z already exists, its linux/amd64 and
# linux/arm64 image digests are compared with the new build: equal is a no-op (rerun of the same
# release), different fails the job and the tag is not moved.
#
# The build context is a staged copy: dist/amd64/gw-server, dist/arm64/gw-server (0755) and
# woven-bundle/ (directories 0755, files 0644), licenses/THIRD_PARTY_LICENSES.md, every mtime set to SOURCE_DATE_EPOCH, and the
# image timestamps are rewritten to it, so an unchanged release rebuilds to the same platform
# digests. Attestations (provenance mode=max, SBOM from a digest-pinned syft scanner) are
# attached; if that build or push fails, the build is retried once without them and the job log
# says so (registry support for attestation manifests is unverified).
#
# Env:
#   VERSION file or GW_VERSION   release version (scripts/ci/set-version.sh)
#   GW_IMAGE                     image repository; default $CI_REGISTRY_IMAGE/server
#   CI_REGISTRY, CI_REGISTRY_USER, CI_REGISTRY_PASSWORD   registry login with the job token,
#                                password on stdin; skipped when CI_REGISTRY_PASSWORD is unset
#   CI_COMMIT_SHA, CI_PROJECT_URL   OCI labels (revision, source) and the develop head check
#   REQUIRE_SIGNED_BUNDLE        1 refuses a bundle without woven-bundle.json.minisig2
#   GW_REGISTRY_PACKAGE          gameweaver-dryrun pushes only the :dryrun tag (release dry run)
#   GW_DOCKER_ATTESTATIONS       0 builds without attestations; default 1
#   GW_THIRD_PARTY_LICENSES      license inventory copied into the image as /licenses/THIRD_PARTY_LICENSES.md;
#                                default dist/THIRD_PARTY_LICENSES.md (scripts/ci/licenses.sh)
#   SOURCE_DATE_EPOCH            default the HEAD commit time
# Output: <out> holds "<image>@sha256:<index digest>"; the log lists the tags.
# Exit: 0 pushed, a no-op rerun, or skipped (main without VERSION, develop moved on); 1 a failed
#   check, build or push, or an existing release tag with other content.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

readonly DOCKERFILE="$GW_ROOT/packaging/docker/Dockerfile.server"
# GHCR links a package to the repository that the source label names.
readonly SOURCE_URL="https://github.com/rwobig93/Gameweaver"
# docker/buildkit-syft-scanner:stable-1, pinned by index digest (resolved 2026-12-21).
readonly SBOM_GENERATOR="docker/buildkit-syft-scanner:stable-1@sha256:a190379321cf51fba8c284a1834555b55e7bf58d577d574db23370461defc430"
readonly PLATFORMS="linux/amd64,linux/arm64"
# moby/buildkit:v0.35.2 (buildx-stable-1), pinned by index digest (resolved 2026-12-21). The default
# docker driver cannot push by digest, so the job builds in its own docker-container builder.
readonly BUILDKIT_IMAGE="moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c"

usage() { die "usage: scripts/ci/docker-build.sh [--no-push] [--bundle <dir>] [--dist <dir>] [--out <file>]"; }

LOGGED_IN=0
BUILDER=""
DOCKER_CONTEXT_NAME=""
cleanup() {
    if [[ -n "$BUILDER" ]]; then docker buildx rm --force "$BUILDER" >/dev/null 2>&1 || true; fi
    if [[ -n "$DOCKER_CONTEXT_NAME" ]]; then docker context rm --force "$DOCKER_CONTEXT_NAME" >/dev/null 2>&1 || true; fi
    if [[ "$LOGGED_IN" == 1 ]]; then docker logout "$CI_REGISTRY" >/dev/null 2>&1 || true; fi
    if [[ -n "${WORK:-}" ]]; then rm -rf "$WORK"; fi
}
trap cleanup EXIT

stage_context() { # bundle dist
    local context="$WORK/context" arch target
    mkdir -p "$context/dist"
    for target in "${GW_LINUX_TARGETS[@]}"; do
        arch="$(deb_arch "$(short_arch "$target")")"
        [[ -f "$2/$target/gw-server" ]] || die "missing $2/$target/gw-server"
        install -D -m 0755 "$2/$target/gw-server" "$context/dist/$arch/gw-server"
    done
    cp -R "$1" "$context/woven-bundle"
    install -D -m 0644 "$(third_party_licenses)" "$context/licenses/THIRD_PARTY_LICENSES.md"
    find "$context/woven-bundle" -type d -exec chmod 0755 {} +
    find "$context/woven-bundle" -type f -exec chmod 0644 {} +
    find "$context" -exec touch -h -d "@$EPOCH" {} +
    CONTEXT="$context"
}

# A throwaway docker-container builder for this run (push by digest, attestations).
# GW_BUILDX_DRIVER_OPTS adds driver options, for example network=host for a local test registry.
create_builder() {
    local opts=(--driver-opt "image=$BUILDKIT_IMAGE") opt
    for opt in ${GW_BUILDX_DRIVER_OPTS:-}; do opts+=(--driver-opt "$opt"); done
    BUILDER="gw-image-$$"
    # buildx refuses TLS settings that only come from the environment (DOCKER_TLS_VERIFY, DOCKER_CERT_PATH);
    # a docker context carries them explicitly.
    local endpoint=()
    if [[ "${DOCKER_HOST:-}" == tcp://* && -n "${DOCKER_TLS_VERIFY:-}" ]]; then
        local certs="${DOCKER_CERT_PATH:?DOCKER_CERT_PATH is required with DOCKER_TLS_VERIFY}"
        DOCKER_CONTEXT_NAME="gw-dind-$$"
        docker context create "$DOCKER_CONTEXT_NAME" \
            --docker "host=$DOCKER_HOST,ca=$certs/ca.pem,cert=$certs/cert.pem,key=$certs/key.pem" >/dev/null ||
            die "could not create the docker context for $DOCKER_HOST"
        endpoint=("$DOCKER_CONTEXT_NAME")
    fi
    docker buildx create --name "$BUILDER" --driver docker-container "${opts[@]}" --bootstrap "${endpoint[@]}" >/dev/null ||
        die "could not create the buildx builder"
}

# The dind service starts with the job; give it up to a minute.
wait_for_docker() {
    local _
    for _ in $(seq 1 60); do
        if docker info >/dev/null 2>&1; then
            log_info "docker $(docker version --format '{{.Server.Version}}'), $(docker buildx version)"
            return 0
        fi
        sleep 1
    done
    die "the docker daemon did not answer within 60 seconds (DOCKER_HOST=${DOCKER_HOST:-unset})"
}

login() {
    if [[ -z "${CI_REGISTRY_PASSWORD:-}" ]]; then
        log_skip "CI_REGISTRY_PASSWORD is not set; using the existing docker login"
        return 0
    fi
    printf '%s' "$CI_REGISTRY_PASSWORD" | docker login --username "$CI_REGISTRY_USER" --password-stdin "$CI_REGISTRY" >/dev/null ||
        die "docker login to $CI_REGISTRY failed"
    LOGGED_IN=1
}

# "os/arch digest" per platform image of an index, attestation manifests left out.
platform_digests() { # reference
    docker buildx imagetools inspect "$1" \
        --format '{{range .Manifest.Manifests}}{{if ne .Platform.OS "unknown"}}{{.Platform.OS}}/{{.Platform.Architecture}} {{.Digest}}{{"\n"}}{{end}}{{end}}' |
        sed '/^$/d' | LC_ALL=C sort
}

# Hashes the raw manifest: buildx 0.30.1 ignores a '{{.Manifest.Digest}}' template for an index.
index_digest() { # reference
    local sum
    sum="$(docker buildx imagetools inspect "$1" --raw | sha256sum | cut -d' ' -f1)" ||
        die "could not read the manifest of $1"
    [[ "$sum" =~ ^[0-9a-f]{64}$ ]] || die "no index digest for $1"
    printf 'sha256:%s\n' "$sum"
}

# Builds both platforms and pushes them with the given --output; sets BUILT_DIGEST.
build_push() { # output
    local attest=() metadata="$WORK/metadata.json"
    if [[ "${GW_DOCKER_ATTESTATIONS:-1}" == 1 ]]; then
        attest=(--attest "type=provenance,mode=max" --attest "type=sbom,generator=$SBOM_GENERATOR")
    else
        attest=(--provenance=false --sbom=false)
    fi
    local args=(
        --platform "$PLATFORMS" -f "$DOCKERFILE"
        --build-arg "VERSION=$VERSION_PKG" --build-arg "REVISION=${CI_COMMIT_SHA:-unknown}"
        --build-arg "SOURCE_URL=$SOURCE_URL" --build-arg "SOURCE_DATE_EPOCH=$EPOCH"
        --metadata-file "$metadata" --output "$1"
    )
    args+=(--builder "$BUILDER")
    if ! docker buildx build "${args[@]}" "${attest[@]}" "$CONTEXT"; then
        [[ "${attest[0]}" == --attest ]] || die "docker buildx build failed"
        log_warn "build or push with provenance and SBOM attestations failed; retrying once without attestations"
        docker buildx build "${args[@]}" --provenance=false --sbom=false "$CONTEXT" || die "docker buildx build failed"
        log_warn "the image was pushed WITHOUT attestations"
    fi
    if [[ "$NO_PUSH" == 1 ]]; then return 0; fi
    BUILT_DIGEST="$(sed -n 's/.*"containerimage.digest": *"\(sha256:[0-9a-f]\{64\}\)".*/\1/p' "$metadata" | head -n 1)"
    [[ -n "$BUILT_DIGEST" ]] || die "the build metadata has no image digest"
}

# Builds without pushing; the archive proves the Dockerfile, the context and every platform build.
build_only() {
    build_push "type=oci,dest=$WORK/image.tar,rewrite-timestamp=true"
    [[ -s "$WORK/image.tar" ]] || die "the build wrote no image archive"
    log_ok "built $IMAGE for $PLATFORMS without pushing ($(wc -c <"$WORK/image.tar" | tr -d " ") bytes)"
}

push_develop() {
    if [[ -n "${CI_COMMIT_SHA:-}" ]]; then
        local head
        if head="$(git -C "$GW_ROOT" ls-remote origin refs/heads/develop 2>/dev/null | cut -f1)" && [[ -n "$head" ]]; then
            if [[ "$head" != "$CI_COMMIT_SHA" ]]; then
                log_skip "develop is at ${head:0:12}, this pipeline built ${CI_COMMIT_SHA:0:12}: the newer pipeline tags :develop"
                return 0
            fi
        else
            log_warn "could not read the head of develop; pushing :develop anyway"
        fi
    fi
    build_push "type=image,name=$IMAGE:develop,push=true,rewrite-timestamp=true"
    printf '%s@%s\n' "$IMAGE" "$BUILT_DIGEST" >"$OUT"
    log_ok "pushed $IMAGE:develop ($BUILT_DIGEST)"
}

push_dryrun() {
    is_plain_release "$VERSION_PKG" || die "a release dry run needs an X.Y.Z version, not $VERSION_PKG"
    build_push "type=image,name=$IMAGE:dryrun,push=true,rewrite-timestamp=true"
    printf '%s@%s\n' "$IMAGE" "$BUILT_DIGEST" >"$OUT"
    log_ok "pushed $IMAGE:dryrun ($BUILT_DIGEST)"
}

push_release() {
    local tags=("$IMAGE:$VERSION_PKG")
    if is_plain_release "$VERSION_PKG"; then tags+=("$IMAGE:latest-v${VERSION_PKG%%.*}"); fi
    build_push "type=image,name=$IMAGE,push-by-digest=true,name-canonical=true,push=true,rewrite-timestamp=true"
    local built existing digest
    built="$(platform_digests "$IMAGE@$BUILT_DIGEST")"
    [[ "$(wc -l <<<"$built")" -eq 2 ]] || die "the pushed index does not hold exactly two platform images: $built"
    if existing="$(platform_digests "$IMAGE:$VERSION_PKG" 2>/dev/null)" && [[ -n "$existing" ]]; then
        if [[ "$existing" != "$built" ]]; then
            log_error "existing $IMAGE:$VERSION_PKG: $(tr '\n' ' ' <<<"$existing")"
            log_error "this build:          $(tr '\n' ' ' <<<"$built")"
            die "$IMAGE:$VERSION_PKG already exists with other content; release tags are immutable"
        fi
        # assigned first: a die inside a printf argument would not fail the job
        digest="$(index_digest "$IMAGE:$VERSION_PKG")"
        printf '%s@%s\n' "$IMAGE" "$digest" >"$OUT"
        log_ok "$IMAGE:$VERSION_PKG already holds these platform images; nothing changed"
        return 0
    fi
    local create=()
    local tag
    for tag in "${tags[@]}"; do create+=(--tag "$tag"); done
    docker buildx imagetools create "${create[@]}" "$IMAGE@$BUILT_DIGEST" || die "tagging $IMAGE@$BUILT_DIGEST failed"
    digest="$(index_digest "$IMAGE:$VERSION_PKG")"
    printf '%s@%s\n' "$IMAGE" "$digest" >"$OUT"
    log_ok "pushed ${tags[*]} ($(cat "$OUT"))"
}

main() {
    local bundle="woven-bundle" dist="dist"
    OUT="image-digest.txt"
    NO_PUSH=0
    while [[ $# -gt 0 ]]; do
        if [[ "$1" == --no-push ]]; then NO_PUSH=1; shift; continue; fi
        [[ $# -ge 2 ]] || usage
        case "$1" in
            --bundle) bundle="$2" ;;
            --dist) dist="$2" ;;
            --out) OUT="$2" ;;
            *) usage ;;
        esac
        shift 2
    done
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    require_cmd docker

    VERSION_PKG="$(package_version)"
    IMAGE="${GW_IMAGE:-${CI_REGISTRY_IMAGE:+$CI_REGISTRY_IMAGE/server}}"
    [[ "$IMAGE" =~ ^[a-z0-9.:-]+(/[a-z0-9._-]+)+$ ]] || die "set GW_IMAGE or CI_REGISTRY_IMAGE to the image repository"
    [[ -f "$bundle/woven-bundle.json" ]] || die "$bundle has no woven-bundle.json"
    if [[ "${REQUIRE_SIGNED_BUNDLE:-0}" == 1 && ! -f "$bundle/woven-bundle.json.minisig2" ]]; then
        die "REQUIRE_SIGNED_BUNDLE=1 but $bundle has no woven-bundle.json.minisig2"
    fi
    EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
    [[ "$EPOCH" =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH is not a number"

    wait_for_docker
    WORK="$(mktemp -d)"
    stage_context "$bundle" "$dist"
    if [[ "$NO_PUSH" == 0 ]]; then login; fi
    create_builder
    log_info "image $IMAGE, version $VERSION_PKG, platforms $PLATFORMS"
    if [[ "$NO_PUSH" == 1 ]]; then
        build_only
    elif [[ "${GW_REGISTRY_PACKAGE:-}" == gameweaver-dryrun ]]; then
        push_dryrun
    elif is_dev_snapshot "$VERSION_PKG"; then
        push_develop
    else
        push_release
    fi
}

main "$@"
