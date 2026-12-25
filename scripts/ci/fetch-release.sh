#!/usr/bin/env bash
# Brings a published release back from GitLab in the form release:prepare, release:assemble and
# release:sign left it, so that publish-github.sh can publish it again. Run by
# release:github-backfill.
#
# Usage: scripts/ci/fetch-release.sh [--notes-only] <version>
#   version       X.Y.Z of a release in the generic package gameweaver, whose tag v<version> is in
#                 GW_REPO
#   --notes-only  write RELEASE_NOTES.md and nothing else; no request to the registry, no token
#
# Writes to GW_OUT_DIR (default the repository root):
#   dist/release/      every file of the package except CHANGELOG.md, byte for byte: each one is
#                      compared with the SHA-256 the registry has, then check_release_dir verifies
#                      SHA256SUMS, the manifests and the signatures
#   CHANGELOG.md       the published file
#   RELEASE_NOTES.md   made again from the commits of the tag with the present cliff.toml, so it can
#                      differ from the notes on GitLab
#   VERSION            the version, last
# Changes nothing on GitLab.
#
# Env:
#   CI_API_V4_URL, CI_PROJECT_ID, CI_JOB_TOKEN, GW_API_URL, GW_API_MAX_TIME   see scripts/lib/gitlab.sh
#   GW_REPO        checkout with the full history and the tags; default the repository root
#   GITLAB_TOKEN and the CI variables of release-notes.sh   optional, for the merge request links
#   GW_REGISTRY_BASE, GW_RELEASE_PUBKEY, GW_GITHUB_REPOSITORY   see check_release_dir
# Exit: 0 written; 1 a failed check or request, or dist/release exists already.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

usage() { die "usage: scripts/ci/fetch-release.sh [--notes-only] <version>"; }

# The notes script describes the commits after the newest tag, up to HEAD. It runs in a repository
# that ends at the tag and has the older release tags only: as at the time of the release.
write_notes() { # version repo
    local version="$1" repo="$2" tag="refs/tags/v$1" history="$WORK/history" older ref refspecs
    [[ "$(git -C "$repo" rev-parse --is-shallow-repository)" == false ]] ||
        die "$repo is shallow or not a repository: fetch the full history (GIT_DEPTH: \"0\")"
    git -C "$repo" rev-parse --quiet --verify "$tag^{commit}" >/dev/null || die "no tag v$version in $repo"
    older="$(git -C "$repo" for-each-ref --merged "$tag^{commit}" --format='%(refname)' 'refs/tags/v*')"
    refspecs=("$tag:refs/fetched/release")
    while IFS= read -r ref; do
        if [[ -n "$ref" && "$ref" != "$tag" ]]; then refspecs+=("$ref:$ref"); fi
    done <<<"$older"
    git init --quiet --initial-branch=release "$history"
    git -C "$history" fetch --quiet --no-tags "$repo" "${refspecs[@]}" || die "could not read the history of v$version"
    git -C "$history" update-ref refs/heads/release "$(git -C "$history" rev-parse 'refs/fetched/release^{commit}')"
    git -C "$history" update-ref -d refs/fetched/release
    GW_REPO="$history" GW_OUT_DIR="$WORK/notes" bash "$GW_ROOT/scripts/ci/release-notes.sh" "$version"
    [[ -s "$WORK/notes/RELEASE_NOTES.md" ]] || die "no release notes for v$version"
}

download() { # version dir
    local version="$1" dir="$2" names name sha code
    load_package_files gameweaver "$version"
    names="$(cut -d' ' -f1 "$WORK/files" | LC_ALL=C sort -u)"
    [[ -n "$names" ]] || die "GitLab has no release $version (generic package gameweaver)"
    while IFS= read -r name; do
        [[ "$name" =~ $GW_RELEASE_FILE_PATTERN ]] || die "unexpected file name in the package: $name"
        sha="$(existing_copies "$name" | tail -n 1 | cut -d' ' -f1)"
        code="$(gitlab_request GET "$(generic_upload_url gameweaver "$version" "$name")" --max-time "${GW_API_MAX_TIME:-1800}")" || exit 1
        gitlab_expect "$code" "downloading $name" 200
        [[ "$(sha256_of "$GITLAB_BODY")" == "$sha" ]] || die "the download of $name does not have the SHA-256 of the registry ($sha)"
        mv "$GITLAB_BODY" "$dir/$name"
        log_ok "downloaded $name ($(size_of "$dir/$name") bytes)"
    done <<<"$names"
}

main() {
    local notes_only=0
    if [[ "${1:-}" == --notes-only ]]; then
        notes_only=1
        shift
    fi
    [[ $# -eq 1 ]] || usage
    local version="$1" out repo dir
    [[ "$version" =~ $GW_PACKAGE_VERSION_PATTERN && "$version" != *-* ]] || die "not a release version X.Y.Z: '$version'"
    [[ "$(registry_package "$version")" == gameweaver ]] || die "GW_REGISTRY_PACKAGE must not be set: only releases are fetched"
    require_cmd git
    repo="$(cd "${GW_REPO:-$GW_ROOT}" && pwd)"
    mkdir -p "${GW_OUT_DIR:-$GW_ROOT}"
    out="$(cd "${GW_OUT_DIR:-$GW_ROOT}" && pwd)"
    dir="$out/dist/release"
    [[ "$notes_only" == 1 || ! -e "$dir" ]] || die "$dir exists already"
    WORK="$(mktemp -d)"
    trap 'gitlab_cleanup; rm -rf "${WORK:-}"' EXIT
    [[ "$notes_only" == 1 ]] || gitlab_init 0

    write_notes "$version" "$repo"
    if [[ "$notes_only" == 1 ]]; then
        mv "$WORK/notes/RELEASE_NOTES.md" "$out/"
        log_ok "the notes of $version are in $out/RELEASE_NOTES.md"
        return 0
    fi
    mkdir "$WORK/files.d"
    download "$version" "$WORK/files.d"
    [[ -f "$WORK/files.d/CHANGELOG.md" ]] || die "the package has no CHANGELOG.md"
    mv "$WORK/files.d/CHANGELOG.md" "$WORK/CHANGELOG.md"
    check_release_dir "$WORK/files.d" "$version" 1

    mkdir -p "$out/dist"
    mv "$WORK/files.d" "$dir"
    mv "$WORK/CHANGELOG.md" "$WORK/notes/RELEASE_NOTES.md" "$out/"
    printf '%s\n' "$version" >"$out/VERSION"
    log_ok "release $version is in $out"
}

main "$@"
