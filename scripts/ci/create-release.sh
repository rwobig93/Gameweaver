#!/usr/bin/env bash
# Creates or updates the GitLab release of tag v<version> with the release notes and one asset link
# per published file, through the Releases and Release links APIs with the job token. Run by
# release:publish after upload-generic.sh and create-tag.sh.
#
# Usage: scripts/ci/create-release.sh [--dry-run] <dir> [<extra file>...]
#   <dir>         the flat release directory that upload-generic.sh uploaded
#   extra files   the other uploaded files (CHANGELOG.md); only their names are used
#   --dry-run     print every request instead of sending it (same as GW_DRY_RUN=1)
#
# Description: RELEASE_NOTES.md, then a "Downloads" section that says the server packages carry the
# Woven bundle of the same version, names the server image with its digest (image-digest.txt) and
# explains the checks: the gameweaver-verify-<version>-<target> checker the install scripts use,
# with minisign 2.0 or newer as the optional independent check.
# Links point at <registry base>/<package>/<version>/<file>, grouped by name prefix: Linux
# (tarballs, deb, rpm), Windows (zips, setups), Checksums and signatures (SHA256SUMS, manifests,
# the Woven bundle manifest, the checkers, the rpm key), SBOM, Provenance, Changelog, and the
# Docker image (link type image, pointing at the project's container registry).
#
# Idempotent: an existing release gets its name and description updated; links are matched by
# name (then by URL) and only missing or changed ones are written, so a rerun adds nothing.
#
# Env:
#   VERSION file or GW_VERSION   the release version
#   GW_RELEASE_NOTES             notes file; default RELEASE_NOTES.md in the repository root
#   CI_PROJECT_URL               project page (https), for the image link
#   CI_API_V4_URL, CI_PROJECT_ID, CI_JOB_TOKEN, GW_API_URL, GW_DRY_RUN   see scripts/lib/gitlab.sh
#   GW_REGISTRY_PACKAGE, GW_REGISTRY_BASE   see scripts/lib/package.sh
# Exit: 0 created, updated or unchanged, or skipped on a main pipeline without VERSION; 1 a failed
#   check or request (for example when the tag does not exist yet).
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

usage() { die "usage: scripts/ci/create-release.sh [--dry-run] <dir> [<extra file>...]"; }

readonly IMAGE_REF_PATTERN='^[a-z0-9.:-]+(/[a-z0-9._-]+)+@sha256:[0-9a-f]{64}$'

# shellcheck disable=SC2016 # the backticks are Markdown code spans
write_description() { # notes out version image
    local notes="$1" out="$2" version="$3" image="$4"
    {
        cat "$notes"
        printf '\n\n## Downloads\n\n'
        printf 'Every server package (tarball, .deb, .rpm, zip, setup program and the server image) includes the Woven bundle of the same version, %s, so the server can install and update Woven on your hosts.\n\n' "$version"
        printf -- '- Linux: server, Woven and update helper tarballs, .deb and .rpm packages for x86_64 (tested) and aarch64\n'
        printf -- '- Windows: server and Woven zips and setup programs for x64 (tested) and arm64\n'
        printf -- '- Checksums and signatures: `SHA256SUMS` with its signature `SHA256SUMS.minisig2`, the update manifest `manifest.json`, the Woven bundle manifest `woven-bundle.json` with their signatures, and the rpm signing key `RPM-GPG-KEY-gameweaver`\n'
        printf -- '- `gameweaver-verify-%s-<target>`: the signature checker the install scripts use. Run `gameweaver-verify-%s-<target> verify SHA256SUMS SHA256SUMS.minisig2`, then `sha256sum --check --ignore-missing SHA256SUMS`. minisign 2.0 or newer is an optional independent check with `release-signing.pub` from the repository: `minisign -Vm SHA256SUMS -x SHA256SUMS.minisig2 -p release-signing.pub`\n' "$version" "$version"
        printf -- '- SBOMs: CycloneDX files for every shipped crate and the web app\n'
        if [[ -n "$image" ]]; then
            printf -- '- Server image (linux/amd64 tested, linux/arm64): `%s`, also tagged `%s` and `latest-v%s`\n' \
                "$image" "$version" "${version%%.*}"
        fi
    } >"$out"
}

# Adds or updates one link; existing links come from $WORK/links.
ensure_link() { # type name url [direct path]
    local type="$1" name="$2" url="$3" path="${4:-}" match id code
    match="$(json_query "$WORK/links" \
        'd.filter(l => l.name === a[0]).concat(d.filter(l => l.name !== a[0] && l.url === a[1])).slice(0, 1).map(l => [l.id, l.name === a[0] && l.url === a[1] && l.link_type === a[2] ? "same" : "diff"].join(" "))' \
        "$name" "$url" "$type")"
    local args=(--str name "$name" --str url "$url" --str link_type "$type")
    [[ -n "$path" ]] && args+=(--str direct_asset_path "$path")
    if [[ -n "$match" ]]; then
        id="${match%% *}"
        [[ "$id" =~ ^[0-9]+$ ]] || die "unexpected link id $id"
        if [[ "${match#* }" == same ]]; then
            UNCHANGED=$((UNCHANGED + 1))
            return 0
        fi
        json_build "$WORK/link.json" "${args[@]}"
        code="$(gitlab_request PUT "$LINKS_URL/$id" --json "$WORK/link.json")" || exit 1
        gitlab_expect "$code" "updating the link $name" 200
        log_ok "updated link $name"
        return 0
    fi
    json_build "$WORK/link.json" "${args[@]}"
    code="$(gitlab_request POST "$LINKS_URL" --json "$WORK/link.json")" || exit 1
    gitlab_expect "$code" "adding the link $name" 201
    ADDED=$((ADDED + 1))
}

main() {
    local dry=""
    if [[ "${1:-}" == --dry-run ]]; then
        dry=1
        shift
    fi
    [[ $# -ge 1 ]] || usage
    local dir="$1"
    shift
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    gitlab_init "${dry:-${GW_DRY_RUN:-0}}"
    WORK="$(mktemp -d)"
    trap 'gitlab_cleanup; rm -rf "${WORK:-}"' EXIT

    local version package base tag notes image="" project="${CI_PROJECT_URL:-}"
    version="$(package_version)"
    is_dev_snapshot "$version" && die "develop snapshots get no GitLab release"
    package="$(registry_package "$version")"
    base="$(registry_base)"
    [[ -n "$base" ]] || die "no registry base: set GW_REGISTRY_BASE or run in CI"
    tag="v$version"
    notes="${GW_RELEASE_NOTES:-$GW_ROOT/RELEASE_NOTES.md}"
    [[ -s "$notes" ]] || die "no release notes at $notes"
    [[ -d "$dir" ]] || die "no release directory $dir"
    if [[ -f "$dir/image-digest.txt" ]]; then
        image="$(head -n 1 "$dir/image-digest.txt" | tr -d '[:space:]')"
        [[ "$image" =~ $IMAGE_REF_PATTERN ]] || die "image-digest.txt does not hold <image>@sha256:<digest>"
        [[ "$project" =~ ^https://[a-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~-]+)+$ ]] || die "CI_PROJECT_URL is not a plain https URL"
    else
        log_warn "no image-digest.txt: the release names no server image"
    fi

    write_description "$notes" "$WORK/description.md" "$version" "$image"
    local release_url code
    release_url="$(gitlab_project_url)/releases/$tag"
    code="$(gitlab_request GET "$release_url")" || exit 1
    gitlab_expect "$code" "GET the release $tag" 200 404
    if [[ "$code" == 200 ]]; then
        json_build "$WORK/release.json" --str name "Gameweaver $version" --file description "$WORK/description.md"
        code="$(gitlab_request PUT "$release_url" --json "$WORK/release.json")" || exit 1
        gitlab_expect "$code" "updating the release $tag" 200
        log_ok "updated the release $tag"
    else
        json_build "$WORK/release.json" --str tag_name "$tag" --str name "Gameweaver $version" \
            --file description "$WORK/description.md"
        code="$(gitlab_request POST "$(gitlab_project_url)/releases" --json "$WORK/release.json")" || exit 1
        gitlab_expect "$code" "creating the release $tag (does the tag exist?)" 201
        log_ok "created the release $tag"
    fi

    LINKS_URL="$release_url/assets/links"
    gitlab_get_all "$LINKS_URL" "$WORK/links"
    ADDED=0
    UNCHANGED=0
    local name file link names
    names="$(release_files "$dir")" || exit 1
    for file in "$@"; do names+=$'\n'"${file##*/}"; done
    while IFS= read -r name; do
        link="$(release_link "$name")"
        local path=""
        [[ "$name" =~ ^[A-Za-z0-9_.-]+$ ]] && path="/$name"
        ensure_link "${link%% *}" "${link#* }" "$base/$package/$version/$name" "$path"
    done <<<"$names"
    if [[ -n "$image" ]]; then
        ensure_link image "Docker image: $image" "$project/container_registry"
    fi
    log_ok "release $tag: $ADDED link(s) added, $UNCHANGED unchanged"
}

main "$@"
