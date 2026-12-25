#!/usr/bin/env bash
# Uploads a release or develop snapshot to the project's generic package registry with the job
# token, and moves the latest release pointer. Run by release:publish (main) and release:snapshot
# (develop). Layout: scripts/lib/publish.sh; docs/dev/release.md#publishing.
#
# Usage: scripts/ci/upload-generic.sh [--dry-run] release <dir> [<extra file>...]
#        scripts/ci/upload-generic.sh [--dry-run] latest <dir>
#   release  every file of the flat release directory <dir> (from release:assemble and
#            release:sign) plus the extra files (CHANGELOG.md) to <package>/<version>/, where the
#            package is gameweaver for releases and gameweaver-dev for snapshots
#   latest   <dir>/manifest.json and manifest.json.minisig2 to gameweaver-latest/stable/; run
#            after the release exists. Releases only
#   --dry-run  print every request instead of sending it (same as GW_DRY_RUN=1)
#
# Before a release upload check_release_dir (scripts/lib/publish.sh) must pass: SHA256SUMS lists and
# matches every file, the manifests are for this version, point at its files and agree, and a
# release (not a snapshot) carries signatures of all three that verify against GW_RELEASE_PUBKEY.
#
# Idempotent: release files are immutable. A file already in the package with the same SHA-256 is
# skipped; one with a different SHA-256 fails the job. The pointer is replaced only by the same or
# a newer version (an older pipeline that is retried never moves it back); older copies of a
# pointer file are deleted after the upload. When the group's package settings reject duplicate
# generic files, the old pointer file is deleted first (needs the Maintainer role, see
# docs/dev/release.md#publishing) and the pointer is missing for the seconds in between.
#
# Env:
#   VERSION file or GW_VERSION        the version (scripts/ci/set-version.sh)
#   CI_API_V4_URL, CI_PROJECT_ID, CI_JOB_TOKEN, GW_API_URL, GW_DRY_RUN   see scripts/lib/gitlab.sh
#   GW_REGISTRY_PACKAGE               gameweaver-dryrun diverts every upload, including the
#                                     pointer (gameweaver-dryrun-latest), for the release dry run
#   GW_GITHUB_REPOSITORY              <owner>/<name> the URLs of manifest-github.json must use
#   GW_REGISTRY_BASE                  registry base the manifest URLs must use (default from CI)
#   GW_RELEASE_PUBKEY                 key the release signatures must verify with; default
#                                     keys/release-signing.pub (a dry run passes its test key)
# Exit: 0 uploaded, already there, or skipped on a main pipeline without VERSION; 1 a failed
#   check or request.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

usage() { die "usage: scripts/ci/upload-generic.sh [--dry-run] release <dir> [<extra file>...] | latest <dir>"; }

# Lists the files of <package>/<version> into $WORK/files as "name sha256 id" lines (newest last)
# and sets PACKAGE_IDS.
load_package_files() { # package version
    local ids id
    gitlab_get_all "$(gitlab_project_url)/packages?package_type=generic&package_name=$1&package_version=$2" "$WORK/packages"
    ids="$(json_query "$WORK/packages" \
        'd.filter(p => p.name === a[0] && p.version === a[1] && p.status !== "pending_destruction").map(p => p.id)' "$1" "$2")"
    PACKAGE_IDS="$ids"
    : >"$WORK/files"
    for id in $ids; do
        [[ "$id" =~ ^[0-9]+$ ]] || die "unexpected package id $id"
        gitlab_get_all "$(gitlab_project_url)/packages/$id/package_files" "$WORK/package-files"
        json_query "$WORK/package-files" \
            'd.filter(f => f.status !== "pending_destruction").sort((x, y) => x.id - y.id).map(f => f.file_name + " " + (f.file_sha256 || "-") + " " + f.id)' \
            >>"$WORK/files"
    done
}

# Prints the "sha256 id" lines of a file name in $WORK/files, oldest first.
existing_copies() { awk -v n="$1" '$1 == n { print $2, $3 }' "$WORK/files"; }

# PUT one file; returns 0 when stored. Leaves the status in PUT_STATUS.
put_file() { # package version path
    local name="${3##*/}" code
    PUT_STATUS=""
    code="$(gitlab_request PUT "$(generic_upload_url "$1" "$2" "$name")?select=package_file" --upload "$3")" || return 1
    PUT_STATUS="$code"
    [[ "$code" == 201 || "$code" == 200 ]] || return 1
    if [[ "$GITLAB_DRY_RUN" == 0 ]]; then
        local size sha
        size="$(json_query "$GITLAB_BODY" 'd.size' 2>/dev/null || true)"
        sha="$(json_query "$GITLAB_BODY" 'd.file_sha256' 2>/dev/null || true)"
        [[ -z "$size" || "$size" == "$(size_of "$3")" ]] || die "the registry stored $name with $size bytes, not $(size_of "$3")"
        [[ -z "$sha" || "$sha" == "$(sha256_of "$3")" ]] || die "the registry stored $name with SHA-256 $sha"
    fi
    return 0
}

# Immutable upload of one release file.
upload_immutable() { # package version path
    local name="${3##*/}" sha copies
    sha="$(sha256_of "$3")"
    copies="$(existing_copies "$name")"
    if [[ -n "$copies" ]]; then
        if grep -q "^$sha " <<<"$copies"; then
            log_skip "$name already uploaded"
            return 0
        fi
        die "$1/$2/$name already exists with other content; release files are immutable"
    fi
    if put_file "$@"; then
        log_ok "uploaded $name ($(size_of "$3") bytes)"
        return 0
    fi
    # A write is sent once: a lost response may still have stored the file, so read it back.
    load_package_files "$1" "$2"
    if grep -q "^$sha " <<<"$(existing_copies "$name")"; then
        log_ok "uploaded $name (confirmed after HTTP ${PUT_STATUS:-no response})"
        return 0
    fi
    log_error "uploading $name failed (HTTP ${PUT_STATUS:-no response})"
    head -c 2000 "$GITLAB_BODY" >&2 || true
    exit 1
}

upload_release() { # dir extra...
    local dir="$1" version package signed=1 name file names
    shift
    version="$(package_version)"
    package="$(registry_package "$version")"
    is_dev_snapshot "$version" && signed=0
    check_release_dir "$dir" "$version" "$signed"
    for file in "$@"; do
        [[ -f "$file" ]] || die "missing extra file $file"
        name="${file##*/}"
        [[ "$name" =~ $GW_RELEASE_FILE_PATTERN && ! -e "$dir/$name" ]] || die "extra file $name is invalid or clashes with a release file"
        check_release_names "$version" "$name"
    done
    log_info "uploading $version to the generic package $package"
    load_package_files "$package" "$version"
    names="$(release_files "$dir")" || exit 1
    while IFS= read -r name; do
        upload_immutable "$package" "$version" "$dir/$name"
    done <<<"$names"
    for file in "$@"; do upload_immutable "$package" "$version" "$file"; done
    log_ok "$package/$version complete"
}

# The version the pointer holds now, or nothing.
pointer_version() { # pointer
    local code
    code="$(gitlab_request GET "$(generic_upload_url "$1" "$GW_LATEST_VERSION" manifest.json)")" || exit 1
    [[ "$code" == 404 ]] && return 0
    gitlab_expect "$code" "GET the current $1 manifest" 200
    manifest_field "$GITLAB_BODY" version
}

# Deletes package files by id ("sha id" lines on stdin); 1 when one was refused.
delete_copies() { # pointer
    local _ id code failed=0
    while read -r _ id; do
        [[ "$id" =~ ^[0-9]+$ ]] || continue
        local pid
        for pid in $PACKAGE_IDS; do
            code="$(gitlab_request DELETE "$(gitlab_project_url)/packages/$pid/package_files/$id")" || { failed=1; continue; }
            [[ "$code" == 204 || "$code" == 404 ]] || failed=1
        done
    done
    return "$failed"
}

upload_latest() { # dir
    local dir="$1" version package pointer current name sha copies newest
    version="$(package_version)"
    is_dev_snapshot "$version" && die "develop snapshots have no latest pointer"
    if ! is_plain_release "$version"; then
        log_skip "$version is a pre-release: the latest pointer only moves to X.Y.Z releases"
        return 0
    fi
    package="$(registry_package "$version")"
    pointer="$(latest_package "$package")"
    for name in manifest.json manifest.json.minisig2; do
        [[ -f "$dir/$name" ]] || die "missing $dir/$name"
    done
    [[ "$(manifest_field "$dir/manifest.json" version)" == "$version" ]] || die "manifest.json is not for $version"

    current="$(pointer_version "$pointer")"
    if [[ -n "$current" && "$(semver_compare "$version" "$current")" == -1 ]]; then
        log_skip "$pointer already points at $current, newer than $version; not moved back"
        return 0
    fi
    log_info "moving $pointer/$GW_LATEST_VERSION from ${current:-nothing} to $version"
    load_package_files "$pointer" "$GW_LATEST_VERSION"
    for name in manifest.json manifest.json.minisig2; do
        sha="$(sha256_of "$dir/$name")"
        copies="$(existing_copies "$name")"
        newest="$(tail -n 1 <<<"$copies" | cut -d' ' -f1)"
        if [[ -n "$copies" && "$newest" == "$sha" ]]; then
            log_skip "$pointer/$name already holds $version"
        elif put_file "$pointer" "$GW_LATEST_VERSION" "$dir/$name"; then
            log_ok "$pointer/$name now holds $version"
        elif [[ "$PUT_STATUS" == 403 && -n "$copies" ]] && grep -qi duplicate "$GITLAB_BODY"; then
            log_warn "the registry refuses duplicate files; deleting the old $name first"
            delete_copies "$pointer" <<<"$copies" ||
                die "could not delete the old $pointer/$name: allow duplicates for $pointer in the group's package settings, or publish as a Maintainer (docs/dev/release.md#publishing)"
            put_file "$pointer" "$GW_LATEST_VERSION" "$dir/$name" || die "uploading $pointer/$name failed (HTTP ${PUT_STATUS:-no response})"
            log_ok "$pointer/$name now holds $version"
            continue
        else
            log_error "uploading $pointer/$name failed (HTTP ${PUT_STATUS:-no response})"
            head -c 2000 "$GITLAB_BODY" >&2 || true
            exit 1
        fi
        # Older copies stay downloadable by id only; the newest file of a name is what clients get.
        if [[ -n "$copies" && "$newest" != "$sha" ]]; then
            load_package_files "$pointer" "$GW_LATEST_VERSION"
            existing_copies "$name" | sed '$d' | delete_copies "$pointer" ||
                log_warn "old copies of $pointer/$name were not deleted (role); release:cleanup prunes them"
        fi
    done
}

main() {
    local dry=""
    if [[ "${1:-}" == --dry-run ]]; then
        dry=1
        shift
    fi
    [[ $# -ge 2 ]] || usage
    local mode="$1" dir="$2"
    shift 2
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    gitlab_init "${dry:-${GW_DRY_RUN:-0}}"
    WORK="$(mktemp -d)"
    trap 'gitlab_cleanup; rm -rf "${WORK:-}"' EXIT
    case "$mode" in
        release) upload_release "$dir" "$@" ;;
        latest)
            [[ $# -eq 0 ]] || usage
            upload_latest "$dir"
            ;;
        *) usage ;;
    esac
}

main "$@"
