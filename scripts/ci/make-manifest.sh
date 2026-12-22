#!/usr/bin/env bash
# Writes the release update manifest <dir>/manifest.json (update manifest schema 1, scope
# "release"): one "<component>-<kind>-<target>" entry per server, Woven and update-helper package
# with its generic registry URL, SHA-256 and size. The manifest is an ordinary release artifact;
# release:sign signs it and it never expires.
#
# Usage: scripts/ci/make-manifest.sh <dir>
#   <dir>  the release directory from collect-release.sh (packages and woven-bundle.json)
#
# URLs: <registry base>/<package>/<version>/<file>, the generic registry layout of the publish job
# (base from GW_REGISTRY_BASE or CI_API_V4_URL and CI_PROJECT_ID; package from
# GW_REGISTRY_PACKAGE, else gameweaver or gameweaver-dev for snapshots).
# min_version_allowed comes from release/min-version (a develop snapshot uses its own version);
# released_at is the commit time; notes_url is the GitLab release page of a release.
# Every Woven and update-helper entry must carry the same file, SHA-256 and size as in
# woven-bundle.json, so hosts get the same bytes from the server bundle and from the release.
#
# Output: <dir>/manifest.json; the log prints the version and the manifest SHA-256.
# Exit: 0 written, or skipped on a main pipeline without VERSION; 1 a missing file, no registry
#   base or a difference from the bundle manifest.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

main() {
    [[ $# -eq 1 && -d "$1" ]] || die "usage: scripts/ci/make-manifest.sh <dir>"
    local dir="$1"
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi

    local version base package prefix
    version="$(package_version)"
    base="$(registry_base)"
    [[ -n "$base" ]] || die "no registry base: set GW_REGISTRY_BASE or run in CI (CI_API_V4_URL, CI_PROJECT_ID)"
    package="$(registry_package "$version")"
    prefix="$base/$package/$version"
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
        printf '%s %s %s %s\n' "$component-$kind-$target" "$prefix/$file" "$sha" "$size" >>"$WORK/entries"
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

    local min notes
    min="$(min_version_for "$version")" || exit 1
    notes="$(notes_url_for "$version")" || exit 1
    write_manifest "$dir/manifest.json" release "$version" "$min" "$notes" "$WORK/entries"
    log_info "release version $version, registry package $package"
    log_ok "manifest.json ($(wc -l <"$WORK/entries" | tr -d ' ') artifacts) sha256 $(sha256_of "$dir/manifest.json")"
}

main "$@"
