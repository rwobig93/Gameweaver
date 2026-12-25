#!/usr/bin/env bash
# Writes the release update manifests (update manifest schema 1, scope "release"): one
# "<component>-<kind>-<target>" entry per server, Woven and update-helper package with its URL,
# SHA-256 and size. They are ordinary release artifacts; release:sign signs them and they never
# expire.
#   <dir>/manifest.json         files in the generic registry; installs of 0.1.0 can use no other
#   <dir>/manifest-github.json  the same release on GitHub, the default of release builds; not
#                               written for develop snapshots, which are never on GitHub
# Only the start of the artifact URLs and notes_url differ between them (check_manifests_agree).
#
# Usage: scripts/ci/make-manifest.sh <dir>
#   <dir>  the release directory from collect-release.sh (packages and woven-bundle.json)
#
# URLs: <registry base>/<package>/<version>/<file>, the generic registry layout of the publish job
# (base from GW_REGISTRY_BASE or CI_API_V4_URL and CI_PROJECT_ID; package from
# GW_REGISTRY_PACKAGE, else gameweaver or gameweaver-dev for snapshots), and
# https://github.com/<GW_GITHUB_REPOSITORY>/releases/download/v<version>/<file>.
# min_version_allowed comes from release/min-version (a develop snapshot uses its own version);
# released_at is the commit time; notes_url is the release page on the same host.
# Every Woven and update-helper entry must carry the same file, SHA-256 and size as in
# woven-bundle.json, so hosts get the same bytes from the server bundle and from the release.
#
# Output: the manifests; the log prints the version and the SHA-256 of each.
# Exit: 0 written, or skipped on a main pipeline without VERSION; 1 a missing file, no registry
#   base, no GitHub repository or a difference from the bundle manifest.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

main() {
    [[ $# -eq 1 && -d "$1" ]] || die "usage: scripts/ci/make-manifest.sh <dir>"
    local dir="$1"
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi

    local version
    version="$(package_version)"
    [[ -f "$dir/woven-bundle.json" ]] || die "$dir has no woven-bundle.json"
    [[ "$(manifest_field "$dir/woven-bundle.json" version)" == "$version" ]] ||
        die "woven-bundle.json is for version $(manifest_field "$dir/woven-bundle.json" version), not $version"

    WORK="$(mktemp -d)"
    trap 'rm -rf "${WORK:-}"' EXIT
    local component kind target file sha size
    while read -r component kind target; do
        file="$(artifact_file "$component" "$kind" "$target" "$version")"
        [[ -f "$dir/$file" ]] || die "missing release file $file"
        sha="$(sha256_of "$dir/$file")"
        size="$(size_of "$dir/$file")"
        printf '%s %s %s %s\n' "$component-$kind-$target" "$file" "$sha" "$size" >>"$WORK/entries"
        if [[ "$component" != server ]]; then
            printf '%s %s %s %s\n' "$component-$kind-$target" "$file" "$sha" "$size" >>"$WORK/woven"
        fi
    done < <(server_artifact_keys "$version"; woven_artifact_keys "$version")

    # The bundle's update artifacts (not its scripts and checkers) must match exactly.
    manifest_entries "$dir/woven-bundle.json" | grep -Ev '^(install-sh|install-ps1|verifier-)' |
        LC_ALL=C sort >"$WORK/bundle"
    LC_ALL=C sort "$WORK/woven" >"$WORK/woven.sorted"
    if ! cmp -s "$WORK/bundle" "$WORK/woven.sorted"; then
        diff "$WORK/bundle" "$WORK/woven.sorted" >&2 || true
        die "the Woven entries differ from woven-bundle.json (left: bundle, right: release files)"
    fi

    local notes
    MIN="$(min_version_for "$version")" || exit 1
    log_info "release version $version, registry package $(registry_package "$version")"
    notes="$(notes_url_for "$version")" || exit 1
    write_release_manifest "$dir" manifest.json "$version" "$notes"
    if has_github_manifest "$version"; then
        notes="$(github_releases_url)" || exit 1
        write_release_manifest "$dir" manifest-github.json "$version" "$notes/tag/v$version"
        check_manifests_agree "$dir" "$version"
    fi
}

# Writes one manifest from $WORK/entries ("key file sha256 size" lines) and $MIN.
write_release_manifest() { # dir name version notes_url
    local prefix
    prefix="$(manifest_url_prefix "$2" "$3")" || exit 1
    awk -v prefix="$prefix" '{ print $1, prefix $2, $3, $4 }' "$WORK/entries" >"$WORK/entries.urls"
    write_manifest "$1/$2" release "$3" "$MIN" "$4" "$WORK/entries.urls"
    log_ok "$2 ($(wc -l <"$WORK/entries" | tr -d ' ') artifacts under $prefix) sha256 $(sha256_of "$1/$2")"
}

main "$@"
