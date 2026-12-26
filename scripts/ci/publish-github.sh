#!/usr/bin/env bash
# Publishes a release on GitHub with the same files as on GitLab. Run by release:github after the
# GitLab release, and by release:github-backfill for a release fetch-release.sh brought back.
#
# Usage: scripts/ci/publish-github.sh [--dry-run] <dir> [<extra file>...]
#   <dir>         the flat, signed release directory that upload-generic.sh uploaded
#   extra files   the other release files (CHANGELOG.md)
#   --dry-run     print every request and push instead of sending it (same as GW_DRY_RUN=1)
#
# Update checks and install scripts read the newest published release, so nothing is public before
# it is complete:
#   1. check the directory and its signatures (check_release_dir)
#   2. push main and the annotated tag; GitHub would otherwise make a lightweight tag of its own
#   3. find the release of the tag, or create it as a draft, which only the account sees
#   4. upload the missing files, after deleting what an interrupted upload left in the draft
#   5. read all assets back and compare name, size and SHA-256 with the local files
#   6. publish the draft. It becomes the latest release only when no newer version is published
# Name: "Gameweaver v<version>". Description: the notes with commit links to the mirror and without
# mentions (write_github_notes), then "Install" and "Verify" with the server image on GHCR.
#
# Safe to rerun after any failure: it continues with what is missing. A published release keeps its
# files, name and notes. A published file that differs, or an asset that is no release file, fails the
# run and is left alone. Runs must not overlap (resource_group release).
#
# Env:
#   VERSION file or GW_VERSION   the release version
#   GW_RELEASE_NOTES             notes file; default RELEASE_NOTES.md in the repository root
#   CI_PROJECT_URL               project page on GitLab (https), whose commit links are rewritten
#   GW_REGISTRY_BASE             registry base of the URLs in manifest.json (default from CI)
#   GW_RELEASE_PUBKEY            key the signatures must verify with; default
#                                keys/release-signing.pub. For tests and the dry run only
#   GW_GITHUB_DELAY              seconds between the attempts of a failed request; default 10
#   WT_GITHUB_MIRROR_TOKEN, GW_GITHUB_REPOSITORY, GW_REPO, GW_DRY_RUN, GW_API_MAX_TIME
#                                see scripts/lib/github.sh
# Exit: 0 published, already published, a dry run, or skipped on a main pipeline without VERSION; 1 a
#   failed check or request.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"
# shellcheck source=../lib/github.sh
source "$GW_ROOT/scripts/lib/github.sh"

readonly DELAY="${GW_GITHUB_DELAY:-10}"
readonly ATTEMPTS=4

# The files of the release: name to path, size and SHA-256.
NAMES=()
declare -A FILE_PATH FILE_SIZE FILE_SHA
# The release on GitHub. PUBLISHED is 1 when it is not a draft.
VERSION_PKG="" TAG="" PRERELEASE=true RELEASE_ID="" PUBLISHED=0
# What inspect_assets found: files GitHub lacks; "<id> <name>" of assets to delete and upload again;
# files whose hash GitHub does not report yet.
MISSING=() STALE=() UNHASHED=()

usage() { die "usage: scripts/ci/publish-github.sh [--dry-run] <dir> [<extra file>...]"; }

#region local files
collect_files() { # dir extra...
    local dir="$1" names name file sha
    shift
    names="$(release_files "$dir")" || exit 1
    while IFS= read -r name; do
        NAMES+=("$name")
        FILE_PATH[$name]="$dir/$name"
    done <<<"$names"
    for file in "$@"; do
        name="${file##*/}"
        [[ -f "$file" ]] || die "missing extra file $file"
        [[ "$name" =~ $GW_RELEASE_FILE_PATTERN && -z "${FILE_PATH[$name]:-}" ]] || die "extra file $name is invalid or clashes with a release file"
        check_release_names "$VERSION_PKG" "$name"
        NAMES+=("$name")
        FILE_PATH[$name]="$file"
    done
    # check_release_dir compared the files with SHA256SUMS already.
    while read -r sha name; do FILE_SHA[$name]="$sha"; done <"$dir/SHA256SUMS"
    for name in "${NAMES[@]}"; do
        [[ -n "${FILE_SHA[$name]:-}" ]] || FILE_SHA[$name]="$(sha256_of "${FILE_PATH[$name]}")"
        FILE_SIZE[$name]="$(size_of "${FILE_PATH[$name]}")"
        [[ "${FILE_SIZE[$name]}" -gt 0 ]] || die "$name is empty, which GitHub refuses"
    done
}

write_description() { # dir
    local notes="${GW_RELEASE_NOTES:-$GW_ROOT/RELEASE_NOTES.md}" image="" releases moving=1
    [[ -s "$notes" ]] || die "no release notes at $notes"
    if [[ -f "$1/image-digest.txt" ]]; then
        image="$(github_image)" || exit 1
    else
        log_warn "no image-digest.txt: the release names no server image"
    fi
    write_github_notes "$notes" "$WORK/notes.md" "${CI_PROJECT_URL:-}"
    releases="$(github_releases_url)" || exit 1
    # A backfilled older release does not get the moving tag.
    [[ "$(is_newest)" == true ]] || moving=0
    write_release_description "$WORK/notes.md" "$WORK/description.md" "$VERSION_PKG" "$image" \
        "${releases%/releases}/blob/$TAG" "$moving"
}
#endregion

#region release
# Sets RELEASE_ID and PUBLISHED from the list of releases; the lookup by tag leaves drafts out.
find_release() {
    local found state
    github_get_all "$GITHUB_API/releases" "$WORK/releases"
    RELEASE_ID=""
    PUBLISHED=0
    found="$(json_query "$WORK/releases" \
        'd.filter(r => r.tag_name === a[0]).sort((x, y) => x.draft - y.draft || x.id - y.id).map(r => r.id + " " + (r.draft ? "draft" : "published"))' "$TAG")"
    [[ -n "$found" ]] || return 0
    if [[ "$found" == *$'\n'* ]]; then
        log_warn "GitHub has more than one release for $TAG; using the first and leaving the other drafts for you to delete: $(tr '\n' ',' <<<"$found")"
    fi
    read -r RELEASE_ID state <<<"$found"
    [[ "$RELEASE_ID" =~ ^[1-9][0-9]*$ ]] || die "unexpected release id $RELEASE_ID"
    [[ "$state" == draft ]] || PUBLISHED=1
}

# Whether the release is public now, asked by its id: the list can lag behind a change.
is_published() {
    local code
    code="$(github_request GET "$GITHUB_API/releases/$RELEASE_ID")" || exit 1
    github_expect "$code" "reading the release $TAG" 200
    [[ "$(json_query "$GITHUB_BODY" 'd.draft')" == false ]]
}

create_draft() {
    local code
    json_build "$WORK/release.json" --str tag_name "$TAG" --str name "Gameweaver $TAG" \
        --file body "$WORK/description.md" --bool draft true --bool prerelease "$PRERELEASE"
    code="$(github_write POST "$GITHUB_API/releases" --json "$WORK/release.json")" || code="no response"
    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then
        RELEASE_ID=1
        log_info "release 1 below stands for the new draft"
        return 0
    fi
    if [[ "$code" == 201 ]]; then
        RELEASE_ID="$(json_query "$GITHUB_BODY" 'd.draft === true ? d.id : ""')"
        [[ "$RELEASE_ID" =~ ^[1-9][0-9]*$ ]] || die "GitHub did not create $TAG as a draft"
    elif [[ "$code" == "no response" || "$code" == 5* ]]; then
        # The draft can exist although the answer was lost; a second one must not be made.
        sleep "$DELAY"
        find_release
        [[ -n "$RELEASE_ID" ]] || die "creating the draft of $TAG failed ($code): retry the job"
    else
        github_expect "$code" "creating the draft of $TAG" 201
    fi
    log_ok "created the draft of $TAG"
}

# Prints true when no newer version is published on GitHub, from the last list of releases.
is_newest() {
    if [[ "$PRERELEASE" == true ]]; then
        printf 'false'
        return 0
    fi
    local tags tag
    tags="$(json_query "$WORK/releases" 'd.filter(r => !r.draft && !r.prerelease).map(r => r.tag_name)')"
    while IFS= read -r tag; do
        is_plain_release "${tag#v}" || continue
        if [[ "$(semver_compare "$VERSION_PKG" "${tag#v}")" == -1 ]]; then
            printf 'false'
            return 0
        fi
    done <<<"$tags"
    printf 'true'
}

publish_draft() {
    local newest code try
    # The uploads can take long: another version may be public since the first list.
    github_get_all "$GITHUB_API/releases" "$WORK/releases"
    newest="$(is_newest)"
    [[ "$newest" == true ]] || log_info "$TAG will not become the latest release: it is a pre-release or a newer version is published"
    json_build "$WORK/release.json" --str tag_name "$TAG" --str name "Gameweaver $TAG" \
        --file body "$WORK/description.md" --bool draft false --bool prerelease "$PRERELEASE" --str make_latest "$newest"
    for ((try = 1; try <= ATTEMPTS; try++)); do
        code="$(github_write PATCH "$GITHUB_API/releases/$RELEASE_ID" --json "$WORK/release.json")" || code="no response"
        if [[ "$GITHUB_DRY_RUN" == 1 ]]; then return 0; fi
        [[ "$code" == "no response" || "$code" == 5* ]] || github_expect "$code" "publishing $TAG" 200
        if is_published; then
            log_ok "published $TAG"
            return 0
        fi
        log_warn "publishing $TAG failed ($code), attempt $try of $ATTEMPTS"
        sleep "$DELAY"
    done
    die "$TAG is still a draft on GitHub: retry the job"
}

# Update checks read the latest release, so the newest version must be it and an older one must not.
check_latest() {
    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then return 0; fi
    local newest latest code try
    newest="$(is_newest)"
    for ((try = 1; try <= ATTEMPTS; try++)); do
        code="$(github_request GET "$GITHUB_API/releases/latest")" || exit 1
        github_expect "$code" "reading the latest release" 200 404
        latest=""
        if [[ "$code" == 200 ]]; then latest="$(json_query "$GITHUB_BODY" 'd.tag_name')"; fi
        if [[ "$newest" == true && "$latest" == "$TAG" ]] || [[ "$newest" == false && "$latest" != "$TAG" ]]; then
            log_ok "the latest release on GitHub is ${latest:-not set}"
            return 0
        fi
        if [[ "$try" -lt "$ATTEMPTS" ]]; then sleep "$DELAY"; fi
    done
    [[ "$newest" == false ]] ||
        die "$TAG is published, but the latest release on GitHub is ${latest:-not set}: update checks do not see $TAG. Set it as the latest release on GitHub"
    die "$TAG is the latest release on GitHub although it is a pre-release or a newer version is published: set the newest version as the latest release on GitHub"
}
#endregion

#region assets
# Compares the assets GitHub has with the local files and sets MISSING, STALE and UNHASHED.
inspect_assets() {
    local id state size digest name
    local -A seen=()
    MISSING=()
    STALE=()
    UNHASHED=()
    github_get_all "$GITHUB_API/releases/$RELEASE_ID/assets" "$WORK/assets"
    json_query "$WORK/assets" 'd.map(x => [x.id, x.state || "-", x.size, x.digest || "-", x.name || "-"].join(" "))' >"$WORK/listed"
    while read -r id state size digest name; do
        [[ "$id" =~ ^[1-9][0-9]*$ ]] || die "unexpected asset id $id"
        [[ -n "${FILE_SHA[$name]:-}" ]] ||
            die "$TAG on GitHub has the asset $name, which is no file of this release (GitHub renames some names): find out where it is from and delete it there"
        seen[$name]=1
        if [[ "$state" != uploaded ]]; then
            STALE+=("$id $name")
        elif [[ "$size" == "${FILE_SIZE[$name]}" && "$digest" == "sha256:${FILE_SHA[$name]}" ]]; then
            continue
        elif [[ "$size" == "${FILE_SIZE[$name]}" && "$digest" == - ]]; then
            UNHASHED+=("$name")
        elif [[ "$PUBLISHED" == 1 ]]; then
            die "$name of the published release $TAG differs on GitHub ($size bytes, $digest) from this release (${FILE_SIZE[$name]} bytes, sha256:${FILE_SHA[$name]}); published files are never replaced"
        else
            STALE+=("$id $name")
        fi
    done <"$WORK/listed"
    for name in "${NAMES[@]}"; do
        [[ -n "${seen[$name]:-}" ]] || MISSING+=("$name")
    done
}

# Deletes an asset that inspect_assets listed as stale: never one that was public as a whole file.
delete_stale() { # "<id> <name>"
    local code
    log_warn "deleting ${1#* } from $TAG on GitHub: it is incomplete or differs"
    code="$(github_write DELETE "$GITHUB_API/releases/assets/${1%% *}")" || die "deleting ${1#* } failed: retry the job"
    github_expect "$code" "deleting ${1#* }" 204 404
}

upload_asset() { # name
    local name="$1" url code entry try
    url="$(github_asset_url "$RELEASE_ID" "$name")" || exit 1
    for ((try = 1; try <= ATTEMPTS; try++)); do
        code="$(github_write POST "$url" --upload "${FILE_PATH[$name]}")" || code="no response"
        if [[ "$GITHUB_DRY_RUN" == 1 ]]; then return 0; fi
        if [[ "$code" == 201 ]]; then
            [[ "$(json_query "$GITHUB_BODY" 'd.name')" == "$name" ]] || die "GitHub renamed $name to $(json_query "$GITHUB_BODY" 'd.name')"
            log_ok "uploaded $name (${FILE_SIZE[$name]} bytes)"
            return 0
        fi
        # already_exists (422): by an earlier attempt whose answer was lost or that broke off.
        case "$code" in
            "no response" | 5* | 408) ;;
            422) grep -q already_exists "$GITHUB_BODY" || github_expect "$code" "uploading $name" 201 ;;
            *) github_expect "$code" "uploading $name" 201 ;;
        esac
        log_warn "uploading $name failed ($code), attempt $try of $ATTEMPTS"
        sleep "$DELAY"
        inspect_assets
        for entry in "${STALE[@]}"; do
            if [[ "${entry#* }" == "$name" ]]; then delete_stale "$entry"; fi
        done
        if ! listed_in "$name" "${MISSING[@]}" "${STALE[@]#* }"; then
            log_ok "uploaded $name (confirmed after: $code)"
            return 0
        fi
    done
    die "uploading $name failed $ATTEMPTS times ($code): retry the job"
}

listed_in() { # item list...
    local item
    for item in "${@:2}"; do [[ "$1" == "$item" ]] && return 0; done
    return 1
}

upload_missing() {
    local entry name todo=()
    inspect_assets
    for entry in "${STALE[@]}"; do
        delete_stale "$entry"
        MISSING+=("${entry#* }")
    done
    if [[ "$PUBLISHED" == 1 && ${#MISSING[@]} -gt 0 ]]; then
        log_warn "the published release $TAG lacks ${#MISSING[@]} file(s); adding them"
    fi
    # upload_asset compares again after a failure, which sets MISSING anew.
    todo=("${MISSING[@]}")
    log_info "$TAG: $((${#NAMES[@]} - ${#todo[@]})) of ${#NAMES[@]} files are on GitHub"
    for name in "${todo[@]}"; do upload_asset "$name"; done
}

# Fails unless GitHub has exactly the files of the release, each with its size and SHA-256.
verify_assets() {
    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then return 0; fi
    local try
    for ((try = 1; try <= ATTEMPTS; try++)); do
        inspect_assets
        if [[ $((${#MISSING[@]} + ${#STALE[@]} + ${#UNHASHED[@]})) == 0 ]]; then
            log_ok "all ${#NAMES[@]} files are on GitHub with their size and SHA-256"
            return 0
        fi
        if [[ "$try" -lt "$ATTEMPTS" ]]; then sleep "$DELAY"; fi
    done
    die "$TAG on GitHub is not complete: missing [${MISSING[*]-}], different [${STALE[*]-}], without a SHA-256 [${UNHASHED[*]-}]; retry the job"
}
#endregion

main() {
    local dry="${GW_DRY_RUN:-0}"
    if [[ "${1:-}" == --dry-run ]]; then
        dry=1
        shift
    fi
    [[ $# -ge 1 && "$1" != -* ]] || usage
    local dir="$1"
    shift
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    [[ "$DELAY" =~ ^[0-9]{1,3}$ ]] || die "GW_GITHUB_DELAY must be a number of seconds"

    VERSION_PKG="$(package_version)"
    is_dev_snapshot "$VERSION_PKG" && die "develop snapshots are never published on GitHub"
    if [[ "$dry" != 1 ]]; then
        [[ "$(registry_package "$VERSION_PKG")" == gameweaver ]] || die "only releases of the package gameweaver are published on GitHub (GW_REGISTRY_PACKAGE)"
        [[ -z "${CI_ENVIRONMENT_NAME:-}" || -z "${GW_RELEASE_PUBKEY:-}" ]] ||
            die "GW_RELEASE_PUBKEY is set in a job of environment ${CI_ENVIRONMENT_NAME:-}; it is for the tests and the dry run only"
    fi
    TAG="v$VERSION_PKG"
    if is_plain_release "$VERSION_PKG"; then PRERELEASE=false; fi
    WORK="$(mktemp -d)"
    trap 'github_cleanup; rm -rf "${WORK:-}"' EXIT
    github_init "$dry"

    check_release_dir "$dir" "$VERSION_PKG" 1
    collect_files "$dir" "$@"
    github_check_access
    github_push_refs refs/heads/main "refs/tags/$TAG"
    find_release
    write_description "$dir"
    if [[ -z "$RELEASE_ID" ]]; then create_draft; fi
    upload_missing
    verify_assets
    if [[ "$PUBLISHED" == 1 ]]; then
        log_skip "$TAG is already published; its name and notes stay as they are"
    else
        publish_draft
    fi
    check_latest
    log_ok "$(github_releases_url)/tag/$TAG"
}

main "$@"
