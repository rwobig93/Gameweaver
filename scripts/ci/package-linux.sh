#!/usr/bin/env bash
# Packages one component for both Linux targets from the build outputs in dist/<target>/: the
# tarball (package-tarball.sh) and the deb and rpm (package-nfpm.sh). Woven also gets the
# gameweaver-update-helper deb and rpm. Used by the packaging jobs in .gitlab/ci/package.yml.
#
# Usage: scripts/ci/package-linux.sh <woven|server> [--woven-bundle <dir>] [--formats <list>]
#   --woven-bundle  required for server (the signed bundle from package:woven-bundle)
#   --formats       comma list of tarball, deb, rpm; default tarball,deb,rpm
#
# Inputs: dist/<target>/{gw-server|gw-woven,gw-shim,gw-update-helper,gw-verify} for both musl
# targets (build:linux or build:linux-release). The checkers are copied to
# dist/verify/gameweaver-verify-<version>-<target> because install.sh is stamped with both.
#
# Env:
#   VERSION file or GW_VERSION   release version (scripts/ci/set-version.sh); "+" becomes "."
#   GW_REGISTRY_PACKAGE          default gameweaver for releases, gameweaver-dev for snapshots
#   CI_PROJECT_URL               package homepage
#   REQUIRE_SIGNED_BUNDLE        1 refuses a bundle without woven-bundle.json.minisig2
#   GW_RPM_SIGNING_KEY, GW_RPM_SIGNING_PASSPHRASE, REQUIRE_SIGNED_RPM   see package-nfpm.sh
#   SOURCE_DATE_EPOCH            default the HEAD commit time
# Output: dist/packages/gameweaver-<component>-<version>-<target|arch>.<tar.gz|deb|rpm>
# Exit: 0 packaged, or skipped on a main pipeline without VERSION; 1 a step failed.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

usage() { die "usage: scripts/ci/package-linux.sh <woven|server> [--woven-bundle <dir>] [--formats tarball,deb,rpm]"; }

main() {
    [[ $# -ge 1 ]] || usage
    local component="$1" bundle="" formats="tarball,deb,rpm"
    shift
    while [[ $# -gt 0 ]]; do
        [[ $# -ge 2 ]] || usage
        case "$1" in
            --woven-bundle) bundle="$2" ;;
            --formats) formats="$2" ;;
            *) usage ;;
        esac
        shift 2
    done
    case "$component" in woven | server) ;; *) usage ;; esac
    [[ "$formats" =~ ^(tarball|deb|rpm)(,(tarball|deb|rpm))*$ ]] || usage
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi

    local version target arch nfpm_formats=()
    version="$(package_version)"
    export GW_REGISTRY_PACKAGE
    GW_REGISTRY_PACKAGE="$(registry_package "$version")"
    export GW_HOMEPAGE="${GW_HOMEPAGE:-${CI_PROJECT_URL:-}}"
    export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
    [[ ",$formats," == *,deb,* ]] && nfpm_formats+=(deb)
    [[ ",$formats," == *,rpm,* ]] && nfpm_formats+=(rpm)

    local bundle_args=()
    if [[ "$component" == server ]]; then
        [[ -n "$bundle" ]] || die "the server packages need --woven-bundle"
        bundle_args=(--woven-bundle "$bundle")
    elif [[ -n "$bundle" ]]; then
        die "--woven-bundle is for the server packages only"
    fi

    mkdir -p dist/verify dist/packages
    for target in "${GW_LINUX_TARGETS[@]}"; do
        [[ -f "dist/$target/gw-verify" ]] || die "missing dist/$target/gw-verify (build:linux output)"
        install -m 0755 "dist/$target/gw-verify" "dist/verify/$(artifact_file gw-verify verifier "$target" "$version")"
    done

    log_info "packaging $component $version ($GW_REGISTRY_PACKAGE): $formats"
    for target in "${GW_LINUX_TARGETS[@]}"; do
        arch="$(short_arch "$target")"
        if [[ ",$formats," == *,tarball,* ]]; then
            bash scripts/ci/package-tarball.sh "$component" "$target" "$version" --verifier-dir dist/verify \
                --bin-dir "dist/$target" --out-dir dist/packages "${bundle_args[@]}"
        fi
        local fmt
        for fmt in "${nfpm_formats[@]}"; do
            if [[ "$component" == woven ]]; then
                bash scripts/ci/package-nfpm.sh update-helper "$arch" "$version" --bin-dir "dist/$target" \
                    --out-dir dist/packages --format "$fmt"
            fi
            bash scripts/ci/package-nfpm.sh "$component" "$arch" "$version" --bin-dir "dist/$target" \
                --out-dir dist/packages --format "$fmt" "${bundle_args[@]}"
        done
    done
}

main "$@"
