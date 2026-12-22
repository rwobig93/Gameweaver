#!/usr/bin/env bash
# CycloneDX 1.6 SBOMs of a release, made with the tools of the pipeline image, and their schema
# check with cyclonedx-cli.
#
# Usage:
#   scripts/ci/sbom.sh generate [<out-dir>]   pipeline image (cargo-cyclonedx, pnpm); default dist/sbom
#   scripts/ci/sbom.sh validate [<dir>]       needs cyclonedx-cli (`cyclonedx`); default dist/sbom
#
# generate writes:
#   sbom-rust-<crate>.cdx.json  one per shipped binary crate (gw-server, gw-woven, gw-shim,
#                               gw-update-helper, gw-verify), from `cargo cyclonedx` over every
#                               target platform (--target all), with build dependencies.
#                               cargo-cyclonedx emits one SBOM per crate and has no merge
#   sbom-web.cdx.json           the web app from `pnpm sbom` on web/pnpm-lock.yaml; dev-only
#                               packages are listed with scope "excluded" (the bundle embeds
#                               runtime packages only). @cyclonedx/cyclonedx-npm reads npm's
#                               install tree and does not support pnpm projects
# The version is stamped first (scripts/ci/set-version.sh), so the SBOMs name the release version.
# validate fails when any *.cdx.json in the directory does not validate against the CycloneDX
# 1.6 JSON schema.
#
# Env: VERSION file or GW_VERSION, SOURCE_DATE_EPOCH (cargo-cyclonedx timestamps).
# Exit: 0 written or valid, or skipped on a main pipeline without VERSION; 1 a tool or check failed.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly CRATES=(gw-server gw-woven gw-shim gw-update-helper gw-verify)
readonly SPEC_VERSION=1.6

generate() {
    local out="${1:-dist/sbom}" crate
    # shellcheck source=../lib/package.sh
    source "$GW_ROOT/scripts/lib/package.sh"
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    require_cmd cargo-cyclonedx
    require_cmd pnpm
    set_version >/dev/null
    export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"
    mkdir -p "$out"
    out="$(cd "$out" && pwd)"

    log_info "cargo cyclonedx (CycloneDX $SPEC_VERSION, all targets)"
    cargo cyclonedx --format json --spec-version "$SPEC_VERSION" --target all --override-filename gw-sbom -q
    for crate in "${CRATES[@]}"; do
        [[ -f "crates/$crate/gw-sbom.json" ]] || die "cargo cyclonedx wrote no SBOM for $crate"
        mv "crates/$crate/gw-sbom.json" "$out/sbom-rust-$crate.cdx.json"
    done
    find crates -name gw-sbom.json -delete

    log_info "pnpm sbom (CycloneDX $SPEC_VERSION, lockfile only)"
    (cd web && pnpm sbom --sbom-format cyclonedx --sbom-type application \
        --sbom-spec-version "$SPEC_VERSION" --lockfile-only --out "$out/sbom-web.cdx.json")
    [[ -s "$out/sbom-web.cdx.json" ]] || die "pnpm sbom wrote no SBOM"

    for crate in "$out"/*.cdx.json; do
        grep -q '"bomFormat": *"CycloneDX"' "$crate" || die "$crate is not a CycloneDX document"
        log_ok "$(basename "$crate") ($(wc -c <"$crate" | tr -d ' ') bytes, $(grep -c '"bom-ref"' "$crate") bom-refs)"
    done
}

validate() {
    local dir="${1:-dist/sbom}" file count=0
    require_cmd cyclonedx
    for file in "$dir"/*.cdx.json; do
        [[ -f "$file" ]] || continue
        cyclonedx validate --input-file "$file" --input-format json --input-version "v${SPEC_VERSION/./_}" --fail-on-errors ||
            die "$file does not validate against the CycloneDX $SPEC_VERSION schema"
        count=$((count + 1))
    done
    [[ "$count" -gt 0 ]] || die "no *.cdx.json in $dir"
    log_ok "$count SBOM(s) valid against CycloneDX $SPEC_VERSION"
}

case "${1:-}" in
    generate) generate "${2:-}" ;;
    validate) validate "${2:-}" ;;
    *) die "usage: scripts/ci/sbom.sh generate|validate [<dir>]" ;;
esac
