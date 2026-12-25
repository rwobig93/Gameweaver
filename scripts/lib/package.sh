#!/usr/bin/env bash
# Shared helpers for the release packaging scripts (package-linux.sh, make-woven-bundle.sh,
# make-manifest.sh, checksums.sh, docker-build.sh, sbom.sh). Source this file after common.sh;
# do not execute it.
#
# Versions: the release version is the semver the build stamped (VERSION from release:prepare
# on main, otherwise 0.0.0-dev+<commit>). File names and manifests use the package version, the
# same string with "+" read as ".", because package names, zips and the update manifests allow
# no build metadata. A develop snapshot is therefore 0.0.0-dev.<commit>.

[[ -z "${GW_PACKAGE_LIB_LOADED:-}" ]] || return 0
GW_PACKAGE_LIB_LOADED=1

# shellcheck source=../ci/set-version.sh
source "$GW_ROOT/scripts/ci/set-version.sh"

readonly GW_LINUX_TARGETS=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl)
readonly GW_WINDOWS_TARGETS=(x86_64-pc-windows-msvc aarch64-pc-windows-msvc)
readonly GW_MIN_VERSION_FILE="release/min-version"
readonly GW_PACKAGE_VERSION_PATTERN='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$'

# The stamped semver of this pipeline (see set-version.sh for the order).
release_version() { resolve_version ""; }

# The release version with "+" read as "."; fails on anything that is not a package version.
package_version() {
    local version="${1:-$(release_version)}"
    version="${version//+/.}"
    [[ "$version" =~ $GW_PACKAGE_VERSION_PATTERN ]] || die "not a package version: '$version'"
    printf '%s' "$version"
}

is_dev_snapshot() { [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+-dev\.[0-9A-Za-z]+$ ]]; }
is_plain_release() { [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; }

# NSIS setups exist for X.Y.Z releases and develop snapshots only (package-nsis.sh).
builds_nsis() { is_plain_release "$1" || is_dev_snapshot "$1"; }

# True for a version that has manifest-github.json next to manifest.json. Snapshots are never on
# GitHub, and 0.1.0 was published before the file existed; its files are immutable.
has_github_manifest() { ! is_dev_snapshot "$1" && [[ "$1" != 0.1.0 ]]; }

# True on a main pipeline without a release VERSION: release:prepare found nothing to release, so
# the packaging, assembly and signing jobs succeed without producing anything.
no_release_on_main() {
    if [[ "${CI_COMMIT_BRANCH:-}" == main && ! -f "$GW_ROOT/VERSION" ]]; then
        log_skip "main pipeline without a VERSION file: nothing to release"
        return 0
    fi
    return 1
}

# Generic registry package: GW_REGISTRY_PACKAGE, else gameweaver-dev for snapshots and gameweaver
# for releases.
registry_package() {
    local package="${GW_REGISTRY_PACKAGE:-}"
    if [[ -z "$package" ]]; then
        if is_dev_snapshot "$1"; then package=gameweaver-dev; else package=gameweaver; fi
    fi
    [[ "$package" =~ ^gameweaver(-dev|-dryrun)?$ ]] || die "GW_REGISTRY_PACKAGE must be gameweaver, gameweaver-dev or gameweaver-dryrun"
    printf '%s' "$package"
}

# Generic registry base URL (no trailing slash); empty when neither GW_REGISTRY_BASE nor the CI
# variables are set.
registry_base() {
    local base="${GW_REGISTRY_BASE:-}"
    if [[ -z "$base" && -n "${CI_API_V4_URL:-}" && -n "${CI_PROJECT_ID:-}" ]]; then
        base="$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic"
    fi
    [[ -z "$base" || "$base" =~ ^https://[a-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~%+-]+)*/?$ ]] ||
        die "GW_REGISTRY_BASE must be an https URL with a lower-case host and no credentials, query or fragment"
    printf '%s' "${base%/}"
}

# The releases page of the public repository on GitHub (GW_GITHUB_REPOSITORY, <owner>/<name>).
# The files of a release are under <page>/download/v<version>/, those of the newest one that is
# neither a draft nor a pre-release also under <page>/latest/download/.
github_releases_url() {
    local repository="${GW_GITHUB_REPOSITORY:-}"
    [[ "$repository" =~ ^[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_-][A-Za-z0-9._-]*$ ]] ||
        die "GW_GITHUB_REPOSITORY must be <owner>/<name>"
    printf 'https://github.com/%s/releases' "$repository"
}

# What every artifact URL of a release manifest starts with: the generic registry in manifest.json,
# GitHub in manifest-github.json.
manifest_url_prefix() { # manifest-name version
    local base package
    case "$1" in
        manifest.json)
            base="$(registry_base)" || exit 1
            [[ -n "$base" ]] || die "no registry base: set GW_REGISTRY_BASE or run in CI (CI_API_V4_URL, CI_PROJECT_ID)"
            package="$(registry_package "$2")" || exit 1
            printf '%s/%s/%s/' "$base" "$package" "$2"
            ;;
        manifest-github.json)
            base="$(github_releases_url)" || exit 1
            printf '%s/download/v%s/' "$base" "$2"
            ;;
        *) die "unknown release manifest $1" ;;
    esac
}

# The generated THIRD_PARTY_LICENSES.md every package carries (scripts/ci/licenses.sh, the
# package:licenses job); GW_THIRD_PARTY_LICENSES overrides the default dist/THIRD_PARTY_LICENSES.md.
third_party_licenses() {
    local file="${GW_THIRD_PARTY_LICENSES:-$GW_ROOT/dist/THIRD_PARTY_LICENSES.md}"
    [[ -s "$file" ]] || die "missing $file; generate it with scripts/ci/licenses.sh (the package:licenses job)"
    printf '%s' "$file"
}

deb_arch() { case "$1" in x86_64) echo amd64 ;; aarch64) echo arm64 ;; *) die "unknown arch $1" ;; esac; }
short_arch() { printf '%s' "${1%%-*}"; }

sha256_of() { sha256sum "$1" | cut -d' ' -f1; }
size_of() { wc -c <"$1" | tr -d ' '; }
# Sum of the sizes of every regular file below a directory, in bytes.
total_size() { find "$1" -type f -exec wc -c {} + | awk '$2 != "total" { s += $1 } END { print s + 0 }'; }

# Compares two package versions by semver precedence; prints -1, 0 or 1.
semver_compare() {
    awk -v a="$1" -v b="$2" '
    function cmp_ids(x, y,   nx, ny, px, py, i, xn, yn) {
        nx = split(x, px, "."); ny = split(y, py, ".")
        for (i = 1; i <= nx && i <= ny; i++) {
            xn = (px[i] ~ /^[0-9]+$/); yn = (py[i] ~ /^[0-9]+$/)
            if (xn && yn) { if (px[i] + 0 != py[i] + 0) return (px[i] + 0 < py[i] + 0) ? -1 : 1; continue }
            if (xn != yn) return xn ? -1 : 1
            if (px[i] != py[i]) return (px[i] < py[i]) ? -1 : 1
        }
        return (nx == ny) ? 0 : ((nx < ny) ? -1 : 1)
    }
    function split_version(v, parts,   dash) {
        dash = index(v, "-")
        parts["pre"] = dash ? substr(v, dash + 1) : ""
        parts["core"] = dash ? substr(v, 1, dash - 1) : v
    }
    BEGIN {
        split_version(a, pa); split_version(b, pb)
        c = cmp_ids(pa["core"], pb["core"])
        if (c == 0) {
            if (pa["pre"] == "" && pb["pre"] != "") c = 1
            else if (pa["pre"] != "" && pb["pre"] == "") c = -1
            else if (pa["pre"] != "") c = cmp_ids(pa["pre"], pb["pre"])
        }
        print c
    }'
}

# min_version_allowed for a manifest of package version $1: release/min-version for releases
# (it may not be above the version), the version itself for develop snapshots, which sort below
# every release.
min_version_for() {
    local version="$1" floor
    if is_dev_snapshot "$version"; then
        printf '%s' "$version"
        return 0
    fi
    [[ -f "$GW_ROOT/$GW_MIN_VERSION_FILE" ]] || die "$GW_MIN_VERSION_FILE is missing"
    floor="$(grep -v -e '^#' -e '^[[:space:]]*$' "$GW_ROOT/$GW_MIN_VERSION_FILE" | head -n 1 | tr -d '[:space:]')"
    [[ "$floor" =~ $GW_PACKAGE_VERSION_PATTERN ]] || die "$GW_MIN_VERSION_FILE holds no valid version"
    [[ "$(semver_compare "$floor" "$version")" != 1 ]] || die "$GW_MIN_VERSION_FILE ($floor) is above the release version $version"
    printf '%s' "$floor"
}

# released_at of a manifest: the commit time (SOURCE_DATE_EPOCH), so a rerun writes the same bytes.
release_timestamp() {
    local epoch="${SOURCE_DATE_EPOCH:-$(git -C "$GW_ROOT" log -1 --format=%ct)}"
    [[ "$epoch" =~ ^[0-9]+$ ]] || die "SOURCE_DATE_EPOCH is not a number"
    date -u -d "@$epoch" +%Y-%m-%dT%H:%M:%SZ
}

# GitLab release notes page of a release; empty for snapshots or without CI_PROJECT_URL.
notes_url_for() {
    local version="$1" project="${CI_PROJECT_URL:-}"
    if is_dev_snapshot "$version" || [[ -z "$project" ]]; then
        return 0
    fi
    [[ "$project" =~ ^https://[a-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~-]+)+$ ]] || die "CI_PROJECT_URL is not a plain https URL"
    printf '%s/-/releases/v%s' "$project" "$version"
}

# Writes an update manifest (8-1 schema) in the fixed line format that install.sh parses after
# the signature verified: one field per line in a fixed order, then one artifact per line sorted
# by key. Entries come from file $6 as "key url sha256 size" lines.
write_manifest() { # out scope version min_version notes_url entries
    local out="$1" scope="$2" version="$3" min="$4" notes="$5" entries="$6" released
    released="$(release_timestamp)" || exit 1
    [[ "$scope" =~ ^(release|woven-bundle)$ ]] || die "unknown manifest scope $scope"
    [[ "$version" =~ $GW_PACKAGE_VERSION_PATTERN && "$min" =~ $GW_PACKAGE_VERSION_PATTERN ]] ||
        die "manifest version '$version' or min_version_allowed '$min' is not a package version"
    [[ -z "$notes" || "$notes" =~ ^https://[^\"[:space:]]+$ ]] || die "notes_url must be https"
    [[ -s "$entries" ]] || die "no artifacts for $out"
    {
        printf '{\n'
        printf '  "schema": 1,\n'
        printf '  "product": "gameweaver",\n'
        printf '  "scope": "%s",\n' "$scope"
        printf '  "channel": "stable",\n'
        printf '  "version": "%s",\n' "$version"
        printf '  "released_at": "%s",\n' "$released"
        printf '  "min_version_allowed": "%s",\n' "$min"
        if [[ -n "$notes" ]]; then printf '  "notes_url": "%s",\n' "$notes"; fi
        printf '  "artifacts": {\n'
        LC_ALL=C sort -k1,1 "$entries" | awk '
            { if ($1 !~ /^[a-z0-9._-]+$/ || $2 ~ /["\\ ]/ || $3 !~ /^[0-9a-f]{64}$/ || $4 !~ /^[1-9][0-9]*$/) { bad = 1; exit 1 } }
            seen[$1]++ { dup = 1; exit 1 }
            { line[NR] = sprintf("    \"%s\": { \"url\": \"%s\", \"sha256\": \"%s\", \"size\": %s }", $1, $2, $3, $4) }
            END {
                if (bad || dup) exit 1
                for (i = 1; i <= NR; i++) printf "%s%s\n", line[i], (i < NR ? "," : "")
            }' || die "invalid or duplicate artifact entry for $out"
        printf '  }\n'
        printf '}\n'
    } >"$out"
}

# Prints "key url sha256 size" for every artifact line of a manifest written by write_manifest.
manifest_entries() {
    sed -n 's/^    "\([a-z0-9._-]*\)": { "url": "\([^"]*\)", "sha256": "\([0-9a-f]*\)", "size": \([0-9]*\) },\{0,1\}$/\1 \2 \3 \4/p' "$1"
}

# The value of a top-level string field of a manifest written by write_manifest.
manifest_field() { # file name
    sed -n "s/^  \"$2\": \"\\([^\"]*\\)\",\$/\\1/p" "$1" | head -n 1
}

# A manifest without the parts that depend on where its files are: the given start of every artifact
# URL and notes_url.
manifest_without_addresses() { # file url-prefix
    awk -v prefix="\"url\": \"$2" '
        /^  "notes_url": / { next }
        { at = index($0, prefix) }
        at { $0 = substr($0, 1, at - 1) "\"url\": \"" substr($0, at + length(prefix)) }
        { print }' "$1"
}

# Fails unless manifest.json and manifest-github.json describe the same release: the same version,
# floor, date, artifacts, file names, hashes and sizes, at their two addresses.
check_manifests_agree() { # dir version
    local gitlab github difference
    gitlab="$(manifest_url_prefix manifest.json "$2")" || exit 1
    github="$(manifest_url_prefix manifest-github.json "$2")" || exit 1
    difference="$(diff <(manifest_without_addresses "$1/manifest.json" "$gitlab") \
        <(manifest_without_addresses "$1/manifest-github.json" "$github"))" || {
        printf '%s\n' "$difference" >&2
        die "manifest.json (left) and manifest-github.json (right) disagree"
    }
}

# The value stamped into an install.sh line: NAME='value' # stamp:<marker>
stamp_sh() { sed -n "s/^[A-Z0-9_]*='\\([^']*\\)' # stamp:$2\$/\\1/p" "$1"; }
# The value stamped into an install.ps1 line: ... = "value" # stamp:<marker>
stamp_ps1() { tr -d '\r' <"$1" | sed -n "s/^.* = \"\\([^\"]*\\)\" # stamp:$2\$/\\1/p"; }

# The bundle and release file names of each artifact kind (package-tarball.sh, package-nfpm.sh,
# package-zip.ps1, package-nsis.sh and the checker copies).
artifact_file() { # component kind target version
    local component="$1" kind="$2" target="$3" version="$4" arch
    arch="$(short_arch "$target")"
    case "$kind" in
        tarball) printf 'gameweaver-%s-%s-%s.tar.gz' "$component" "$version" "$target" ;;
        deb) printf 'gameweaver-%s-%s-%s.deb' "$component" "$version" "$(deb_arch "$arch")" ;;
        rpm) printf 'gameweaver-%s-%s-%s.rpm' "$component" "$version" "$arch" ;;
        zip) printf 'gameweaver-%s-%s-%s.zip' "$component" "$version" "$target" ;;
        nsis) printf 'gameweaver-%s-%s-%s-setup.exe' "$component" "$version" "$arch" ;;
        verifier)
            if [[ "$target" == *-windows-* ]]; then
                printf 'gameweaver-verify-%s-%s.exe' "$version" "$target"
            else
                printf 'gameweaver-verify-%s-%s' "$version" "$target"
            fi
            ;;
        *) die "unknown artifact kind $kind" ;;
    esac
}

# "key kind target" of every Woven and update-helper artifact of a release, the bundle's update
# artifacts and the Woven part of the release manifest.
woven_artifact_keys() { # version
    local target
    for target in "${GW_LINUX_TARGETS[@]}"; do
        printf 'woven tarball %s\nwoven deb %s\nwoven rpm %s\n' "$target" "$target" "$target"
        printf 'update-helper deb %s\nupdate-helper rpm %s\n' "$target" "$target"
    done
    for target in "${GW_WINDOWS_TARGETS[@]}"; do
        printf 'woven zip %s\n' "$target"
        if builds_nsis "$1"; then printf 'woven nsis %s\n' "$target"; fi
    done
}

# The same for the server packages.
server_artifact_keys() { # version
    local target
    for target in "${GW_LINUX_TARGETS[@]}"; do
        printf 'server tarball %s\nserver deb %s\nserver rpm %s\n' "$target" "$target" "$target"
    done
    for target in "${GW_WINDOWS_TARGETS[@]}"; do
        printf 'server zip %s\n' "$target"
        if builds_nsis "$1"; then printf 'server nsis %s\n' "$target"; fi
    done
}

# The checker the build left for a target: dist/<target>/gw-verify on Linux, the copy
# build-windows.ps1 writes as dist/gw-verify-<target>.exe on Windows.
built_verifier() { # dist_dir target
    if [[ "$2" == *-windows-* ]]; then
        printf '%s/gw-verify-%s.exe' "$1" "$2"
    else
        printf '%s/%s/gw-verify' "$1" "$2"
    fi
}
