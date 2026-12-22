#!/usr/bin/env bash
# Assembles the Woven bundle of a release: every Woven and update-helper artifact of the first
# packaging wave, the stamped install scripts and the four signature checkers, plus
# woven-bundle.json (update manifest schema, scope "woven-bundle", one artifact per line, url the
# bare file name). Server packages and the server image carry this directory (signed by
# release:sign-woven-bundle on main).
#
# Usage: scripts/ci/make-woven-bundle.sh [--packages <dir>] [--dist <dir>] [--out <dir>]
#   --packages  Woven and update-helper packages of this release; default dist/packages
#   --dist      build outputs holding the checkers: <target>/gw-verify for Linux,
#               gw-verify-<target>.exe for Windows; default dist
#   --out       bundle directory, must not exist yet; default woven-bundle
#
# Contents (version is the package version, see scripts/lib/package.sh):
#   woven-<tarball|deb|rpm>-<linux target>, update-helper-<deb|rpm>-<linux target>,
#   woven-zip-<windows target>, woven-nsis-<windows target> (X.Y.Z releases and develop snapshots
#   only, as package-nsis.sh builds them), install-sh (from the x86_64 Woven tarball),
#   install-ps1 (from the x64 Woven zip), verifier-<target> for all four targets
#   (gameweaver-verify-<version>-<target>[.exe]).
#
# Checks, each failing the job: a missing artifact; an install script whose copy in the other
# architecture's archive differs; a checker whose SHA-256 or size differs from the value stamped
# into its OS's script, or from the copy next to the script in each archive.
#
# Env: VERSION file or GW_VERSION (scripts/ci/set-version.sh), SOURCE_DATE_EPOCH (released_at),
#   CI_PROJECT_URL (notes_url of releases), release/min-version (min_version_allowed).
# Output: the bundle directory; the log shows every file, the manifest SHA-256 and the total size.
# Exit: 0 written, or skipped on a main pipeline without VERSION; 1 a check failed.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

usage() { die "usage: scripts/ci/make-woven-bundle.sh [--packages <dir>] [--dist <dir>] [--out <dir>]"; }

main() {
    local packages="dist/packages" dist="dist" out="woven-bundle"
    while [[ $# -gt 0 ]]; do
        [[ $# -ge 2 ]] || usage
        case "$1" in
            --packages) packages="$2" ;;
            --dist) dist="$2" ;;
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
    if [[ -f "$dist/windows-version.txt" ]]; then
        local windows
        windows="$(head -n 1 "$dist/windows-version.txt" | tr -d '[:space:]')"
        [[ "${windows//+/.}" == "$VERSION_PKG" ]] ||
            die "the Windows build stamped $windows, the Linux side packages $VERSION_PKG"
    fi
    [[ -d "$packages" ]] || die "no packages directory $packages"
    [[ ! -e "$out" ]] || die "$out already exists"
    mkdir -p "$out"
    OUT="$out"
    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT
    ENTRIES="$WORK/entries"
    : >"$ENTRIES"

    local component kind target file
    while read -r component kind target; do
        file="$(artifact_file "$component" "$kind" "$target" "$VERSION_PKG")"
        add_file "$component-$kind-$target" "$packages/$file" "$file"
    done < <(woven_artifact_keys "$VERSION_PKG")

    add_install_sh "$packages"
    add_install_ps1 "$packages"
    for target in "${GW_LINUX_TARGETS[@]}" "${GW_WINDOWS_TARGETS[@]}"; do
        add_file "verifier-$target" "$(built_verifier "$dist" "$target")" \
            "$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
    done
    check_stamps "$packages"

    local min notes
    min="$(min_version_for "$VERSION_PKG")" || exit 1
    notes="$(notes_url_for "$VERSION_PKG")" || exit 1
    write_manifest "$OUT/woven-bundle.json" woven-bundle "$VERSION_PKG" "$min" "$notes" "$ENTRIES"

    log_info "bundle $VERSION_PKG:"
    (cd "$OUT" && for f in *; do printf '  %-72s %12s  %s\n' "$f" "$(size_of "$f")" "$(sha256_of "$f")"; done)
    log_ok "woven-bundle.json sha256 $(sha256_of "$OUT/woven-bundle.json")"
    log_ok "bundle total $(total_size "$OUT") bytes in $(find "$OUT" -type f | wc -l | tr -d " ") files"
}

# Copies one file into the bundle and records its entry.
add_file() { # key source name
    [[ -f "$2" ]] || die "missing bundle input for $1: $2"
    [[ ! -e "$OUT/$3" ]] || die "two bundle entries use the file name $3"
    cp "$2" "$OUT/$3"
    chmod 0644 "$OUT/$3"
    printf '%s %s %s %s\n' "$1" "$3" "$(sha256_of "$OUT/$3")" "$(size_of "$OUT/$3")" >>"$ENTRIES"
}

tarball_member() { # tarball target member
    local name="gameweaver-woven-$VERSION_PKG-$2"
    tar -xzOf "$1" "$name/$3" 2>/dev/null || die "$1 has no $name/$3"
}

# install.sh from the x86_64 Woven tarball, which must equal the aarch64 tarball's copy.
add_install_sh() { # packages
    local x86 arm
    x86="$1/$(artifact_file woven tarball x86_64-unknown-linux-musl "$VERSION_PKG")"
    arm="$1/$(artifact_file woven tarball aarch64-unknown-linux-musl "$VERSION_PKG")"
    tarball_member "$x86" x86_64-unknown-linux-musl install.sh >"$WORK/install.sh"
    tarball_member "$arm" aarch64-unknown-linux-musl install.sh >"$WORK/install.sh.other"
    cmp -s "$WORK/install.sh" "$WORK/install.sh.other" || die "install.sh differs between the x86_64 and aarch64 Woven tarballs"
    add_file install-sh "$WORK/install.sh" install.sh
}

# install.ps1 from the x64 Woven zip, which must equal the arm64 zip's copy.
add_install_ps1() { # packages
    local x64 arm
    x64="$1/$(artifact_file woven zip x86_64-pc-windows-msvc "$VERSION_PKG")"
    arm="$1/$(artifact_file woven zip aarch64-pc-windows-msvc "$VERSION_PKG")"
    unzip -p "$x64" install.ps1 >"$WORK/install.ps1" 2>/dev/null && [[ -s "$WORK/install.ps1" ]] || die "$x64 has no install.ps1"
    unzip -p "$arm" install.ps1 >"$WORK/install.ps1.other" 2>/dev/null || die "$arm has no install.ps1"
    cmp -s "$WORK/install.ps1" "$WORK/install.ps1.other" || die "install.ps1 differs between the x64 and arm64 Woven zips"
    add_file install-ps1 "$WORK/install.ps1" install.ps1
}

# Prints the value of a stamped install.sh line: NAME='value' # stamp:<marker>
stamp_sh() { sed -n "s/^[A-Z0-9_]*='\\([^']*\\)' # stamp:$2\$/\\1/p" "$1"; }
# Prints the value of a stamped install.ps1 line: ... = "value" # stamp:<marker>
stamp_ps1() { tr -d '\r' <"$1" | sed -n "s/^.* = \"\\([^\"]*\\)\" # stamp:$2\$/\\1/p"; }

# Every stamped checker hash and size equals the bundled checker and the copy next to the script
# in each Woven archive of that target.
check_stamps() { # packages
    local target arch checker sha size stamped archive copy
    for target in "${GW_LINUX_TARGETS[@]}"; do
        arch="$(short_arch "$target")"
        checker="$OUT/$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
        sha="$(sha256_of "$checker")" size="$(size_of "$checker")"
        stamped="$(stamp_sh "$OUT/install.sh" "verifier-$arch-sha"):$(stamp_sh "$OUT/install.sh" "verifier-$arch-size")"
        [[ "$stamped" == "$sha:$size" ]] || die "install.sh stamps $stamped for $target, the checker is $sha:$size"
        archive="$1/$(artifact_file woven tarball "$target" "$VERSION_PKG")"
        copy="$(tarball_member "$archive" "$target" gw-verify | sha256sum | cut -d' ' -f1)"
        [[ "$copy" == "$sha" ]] || die "the gw-verify in $archive differs from the bundled checker"
    done
    for target in "${GW_WINDOWS_TARGETS[@]}"; do
        checker="$OUT/$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
        sha="$(sha256_of "$checker")" size="$(size_of "$checker")"
        stamped="$(stamp_ps1 "$OUT/install.ps1" "verifier-$target")"
        [[ "$stamped" == "$sha:$size" ]] || die "install.ps1 stamps '$stamped' for $target, the checker is $sha:$size"
        archive="$1/$(artifact_file woven zip "$target" "$VERSION_PKG")"
        copy="$(unzip -p "$archive" gw-verify.exe | sha256sum | cut -d' ' -f1)"
        [[ "$copy" == "$sha" ]] || die "the gw-verify.exe in $archive differs from the bundled checker"
    done
    log_ok "stamped checker hashes match the bundled checkers and the archive copies"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then main "$@"; fi
