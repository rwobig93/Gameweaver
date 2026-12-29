#!/usr/bin/env bash
# Collects every file of a release into one flat directory and checks that the packages of both
# waves agree with the Woven bundle they carry. Run by release:assemble before make-manifest.sh
# and checksums.sh.
#
# Usage: scripts/ci/collect-release.sh [--packages <dir>] [--bundle <dir>] [--sbom <dir>]
#                                      [--metadata <dir>] [--out <dir>]
#   --packages  every package of both waves; default dist/packages
#   --bundle    the Woven bundle (woven-bundle.json, its .minisig2 when signed, the checkers);
#               default woven-bundle
#   --sbom      the CycloneDX files from sbom.sh; default dist/sbom
#   --metadata  where the runner left <artifact name>-metadata.json files (provenance of the
#               artifacts this job downloaded); default the repository root
#   --out       release directory, must not exist yet; default dist/release
#
# Copies: the server, Woven and update-helper packages (tarball, deb, rpm, zip and, for X.Y.Z
# releases and develop snapshots, NSIS), woven-bundle.json and its signature, the four
# gameweaver-verify-<version>-<target>[.exe] checkers, the stamped install.sh and install.ps1, the
# SBOMs, the rpm signing public key as RPM-GPG-KEY-gameweaver and the provenance metadata.
#
# Checks (any failure stops the job):
#   - every expected package is present
#   - the copied install.sh and install.ps1 have the SHA-256 the bundle manifest lists for them
#     (check_release_scripts)
#   - install.sh in every Woven and server tarball, and install.ps1 in every Woven and server zip,
#     is byte-identical to the bundled copy, and the gw-verify next to it equals the bundled
#     checker of that target
#   - on a release, every gw-server in dist/<target>/ carries both update check addresses:
#     GW_RELEASE_MANIFEST_URL, the newest manifest on GitHub, and GW_RELEASE_FALLBACK_MANIFEST_URL,
#     the pointer on GitLab. In a dry run it carries only the dry-run pointer, in a snapshot none
#     (check_baked_manifest_urls)
#   - both install scripts are stamped with the download address of the package and, on a release
#     only, with the registry as the fallback (check_stamped_registry)
#   - every file name of a release is one GitHub keeps (check_release_names)
#   - every server tarball and zip carries the same woven-bundle.json (and .minisig2) as the
#     bundle. The deb, rpm and NSIS packages and the image copy the same bundle directory
#     (package-nfpm.sh, package-nsis.sh, docker-build.sh); the image tools cannot open them here
# The log ends with the size of every package, for docs/dev/release.md.
#
# Env: VERSION file or GW_VERSION (scripts/ci/set-version.sh).
# Exit: 0 collected, or skipped on a main pipeline without VERSION; 1 a check failed.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

usage() { die "usage: scripts/ci/collect-release.sh [--packages <dir>] [--bundle <dir>] [--sbom <dir>] [--metadata <dir>] [--out <dir>]"; }

main() {
    local packages="dist/packages" bundle="woven-bundle" sbom="dist/sbom" metadata="." out="dist/release"
    while [[ $# -gt 0 ]]; do
        [[ $# -ge 2 ]] || usage
        case "$1" in
            --packages) packages="$2" ;;
            --bundle) bundle="$2" ;;
            --sbom) sbom="$2" ;;
            --metadata) metadata="$2" ;;
            --out) out="$2" ;;
            *) usage ;;
        esac
        shift 2
    done
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    require_cmd tar
    require_cmd unzip

    VERSION_PKG="$(package_version)"
    check_baked_manifest_urls dist "$VERSION_PKG"
    BUNDLE="$bundle"
    [[ -f "$BUNDLE/woven-bundle.json" ]] || die "$BUNDLE has no woven-bundle.json"
    [[ -f "$BUNDLE/install.sh" && -f "$BUNDLE/install.ps1" ]] || die "$BUNDLE lacks the install scripts"
    check_stamped_registry "$BUNDLE" "$VERSION_PKG"
    [[ ! -e "$out" ]] || die "$out already exists"
    mkdir -p "$out"
    OUT="$out"

    local component kind target file names
    while read -r component kind target; do
        file="$(artifact_file "$component" "$kind" "$target" "$VERSION_PKG")"
        [[ -f "$packages/$file" ]] || die "missing release package $file"
        cp "$packages/$file" "$OUT/$file"
    done < <(server_artifact_keys "$VERSION_PKG"; woven_artifact_keys "$VERSION_PKG")

    cp "$BUNDLE/woven-bundle.json" "$OUT/"
    if [[ -f "$BUNDLE/woven-bundle.json.minisig2" ]]; then
        cp "$BUNDLE/woven-bundle.json.minisig2" "$OUT/"
    else
        log_warn "the Woven bundle is unsigned (expected on develop without DEV_SIGNING=1)"
    fi
    for target in "${GW_LINUX_TARGETS[@]}" "${GW_WINDOWS_TARGETS[@]}"; do
        file="$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
        [[ -f "$BUNDLE/$file" ]] || die "the bundle has no checker $file"
        cp "$BUNDLE/$file" "$OUT/"
    done
    cp "$BUNDLE/install.sh" "$BUNDLE/install.ps1" "$OUT/"
    check_release_scripts "$OUT" "$BUNDLE/woven-bundle.json"
    install -m 0644 keys/rpm-signing.asc "$OUT/RPM-GPG-KEY-gameweaver"
    if [[ -f image-digest.txt ]]; then
        cp image-digest.txt "$OUT/"
        log_info "server image $(cat image-digest.txt)"
    else
        log_warn "no image-digest.txt from package:docker"
    fi

    local found=0
    for file in "$sbom"/*.cdx.json; do
        [[ -f "$file" ]] || continue
        cp "$file" "$OUT/"
        found=$((found + 1))
    done
    [[ "$found" -gt 0 ]] || die "no SBOM in $sbom"
    found=0
    for file in "$metadata"/*-metadata.json; do
        [[ -f "$file" ]] || continue
        cp "$file" "$OUT/"
        found=$((found + 1))
    done
    if [[ "$found" -eq 0 ]]; then
        log_warn "no runner provenance metadata (*-metadata.json) found; check RUNNER_GENERATE_ARTIFACTS_METADATA and the runner version"
    else
        log_ok "collected $found provenance metadata file(s)"
    fi

    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT
    check_archives
    names="$(release_files "$OUT")" || exit 1
    check_release_names "$VERSION_PKG" "$names"
    report_sizes
    log_ok "release $VERSION_PKG collected in $OUT ($(find "$OUT" -type f | wc -l | tr -d ' ') files)"
}

same_file() { # description file-a file-b
    cmp -s "$2" "$3" || die "$1"
}

# install scripts, checker copies and the carried bundle manifest of every tarball and zip.
check_archives() {
    local component target archive top bundle_sig="$BUNDLE/woven-bundle.json.minisig2"
    for component in woven server; do
        for target in "${GW_LINUX_TARGETS[@]}"; do
            archive="$OUT/$(artifact_file "$component" tarball "$target" "$VERSION_PKG")"
            top="gameweaver-$component-$VERSION_PKG-$target"
            tar -xzOf "$archive" "$top/install.sh" >"$WORK/install.sh" || die "$archive has no install.sh"
            same_file "install.sh in $archive differs from the bundled copy" "$WORK/install.sh" "$BUNDLE/install.sh"
            tar -xzOf "$archive" "$top/gw-verify" >"$WORK/gw-verify" || die "$archive has no gw-verify"
            same_file "gw-verify in $archive differs from the bundled checker" "$WORK/gw-verify" \
                "$BUNDLE/$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
            if [[ "$component" == server ]]; then
                tar -xzOf "$archive" "$top/share/woven-bundle/woven-bundle.json" >"$WORK/bundle.json" ||
                    die "$archive has no woven-bundle.json"
                same_file "the woven-bundle.json in $archive differs" "$WORK/bundle.json" "$BUNDLE/woven-bundle.json"
                if [[ -f "$bundle_sig" ]]; then
                    tar -xzOf "$archive" "$top/share/woven-bundle/woven-bundle.json.minisig2" >"$WORK/bundle.sig" ||
                        die "$archive carries no bundle signature"
                    same_file "the bundle signature in $archive differs" "$WORK/bundle.sig" "$bundle_sig"
                fi
            fi
        done
        for target in "${GW_WINDOWS_TARGETS[@]}"; do
            archive="$OUT/$(artifact_file "$component" zip "$target" "$VERSION_PKG")"
            unzip -p "$archive" install.ps1 >"$WORK/install.ps1" || die "$archive has no install.ps1"
            same_file "install.ps1 in $archive differs from the bundled copy" "$WORK/install.ps1" "$BUNDLE/install.ps1"
            unzip -p "$archive" gw-verify.exe >"$WORK/gw-verify.exe" || die "$archive has no gw-verify.exe"
            same_file "gw-verify.exe in $archive differs from the bundled checker" "$WORK/gw-verify.exe" \
                "$BUNDLE/$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
            if [[ "$component" == server ]]; then
                unzip -p "$archive" woven-bundle/woven-bundle.json >"$WORK/bundle.json" || die "$archive has no woven-bundle.json"
                same_file "the woven-bundle.json in $archive differs" "$WORK/bundle.json" "$BUNDLE/woven-bundle.json"
                if [[ -f "$bundle_sig" ]]; then
                    unzip -p "$archive" woven-bundle/woven-bundle.json.minisig2 >"$WORK/bundle.sig" ||
                        die "$archive carries no bundle signature"
                    same_file "the bundle signature in $archive differs" "$WORK/bundle.sig" "$bundle_sig"
                fi
            fi
        done
    done
    log_ok "install scripts, checkers and the carried bundle manifest agree across every tarball and zip"
}

report_sizes() {
    local file
    log_info "release file sizes (bytes):"
    (cd "$OUT" && for file in *; do printf '  %12s  %s\n' "$(size_of "$file")" "$file"; done)
    log_info "Woven bundle: $(total_size "$BUNDLE") bytes"
}

main "$@"
