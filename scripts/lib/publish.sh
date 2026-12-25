#!/usr/bin/env bash
# Shared helpers for the publishing scripts (upload-generic.sh, create-tag.sh, create-release.sh,
# cleanup-snapshots.sh) and the release assembly check of the baked update manifest URL. Source
# this file after common.sh; do not execute it.
#
# Generic registry layout (<base> = $CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic):
#   <base>/gameweaver/<version>/<file>          every file of a release, immutable
#   <base>/gameweaver-latest/stable/<file>      manifest.json and manifest.json.minisig2 of the
#                                               newest release, replaced by each release; the
#                                               default update check URL of release builds
#   <base>/gameweaver-dev/<snapshot>/<file>     develop snapshots 0.0.0-dev.<commit>, deleted after
#                                               7 days by cleanup-snapshots.sh
#   <base>/gameweaver-dryrun[-latest]/...       the same for the release dry run
# The checker file names gameweaver-verify-<version>-<target>[.exe] under gameweaver/<version>/
# are a contract with older install scripts, which download their own checker from there.

[[ -z "${GW_PUBLISH_LIB_LOADED:-}" ]] || return 0
GW_PUBLISH_LIB_LOADED=1

# shellcheck source=package.sh
source "$GW_ROOT/scripts/lib/package.sh"
# shellcheck source=gitlab.sh
source "$GW_ROOT/scripts/lib/gitlab.sh"

readonly GW_LATEST_VERSION="stable"
# Release files: flat names, also valid generic package file names.
readonly GW_RELEASE_FILE_PATTERN='^[A-Za-z0-9][A-Za-z0-9._+-]*$'

# The pointer package of a release package; snapshots have none.
latest_package() { # registry package
    case "$1" in
        gameweaver) printf 'gameweaver-latest' ;;
        gameweaver-dryrun) printf 'gameweaver-dryrun-latest' ;;
        *) die "$1 has no latest pointer package" ;;
    esac
}

# The URL release builds bake in as the default update check (GW_UPDATE_MANIFEST_URL).
latest_manifest_url() { # version
    local base package
    base="$(registry_base)" || exit 1
    [[ -n "$base" ]] || die "no registry base: set GW_REGISTRY_BASE or run in CI (CI_API_V4_URL, CI_PROJECT_ID)"
    package="$(registry_package "$1")" || exit 1
    printf '%s/%s/%s/manifest.json' "$base" "$(latest_package "$package")" "$GW_LATEST_VERSION"
}

# The generic package upload URL of a file, from the API base of gitlab_init.
generic_upload_url() { # package version file
    printf '%s/packages/generic/%s/%s/%s' "$(gitlab_project_url)" "$1" "$2" "$3"
}

# The file names of a flat release directory, sorted; fails on anything else.
release_files() { # dir
    local entry name
    while IFS= read -r entry; do
        name="${entry#"$1"/}"
        [[ -f "$entry" && ! -L "$entry" ]] || die "$entry is not a regular file; the release directory must be flat"
        [[ "$name" =~ $GW_RELEASE_FILE_PATTERN ]] || die "unexpected file name in the release: $name"
        printf '%s\n' "$name"
    done < <(find "$1" -mindepth 1 -maxdepth 1 | LC_ALL=C sort)
}

# Checks a release directory before anything is published:
#   - SHA256SUMS lists every file except itself and the signatures made after it, and matches
#   - manifest.json is for <version> and every artifact URL is under <base>/<package>/<version>/
#   - with <signed> 1: SHA256SUMS.minisig2 and manifest.json.minisig2 exist and verify with
#     minisign against GW_RELEASE_PUBKEY (default keys/release-signing.pub)
check_release_dir() { # dir version signed
    local dir="$1" version="$2" signed="$3" name prefix url listed names
    [[ -d "$dir" ]] || die "no release directory $dir"
    [[ -f "$dir/SHA256SUMS" && -f "$dir/manifest.json" ]] || die "$dir lacks SHA256SUMS or manifest.json"
    listed="$(sed -n 's/^[0-9a-f]\{64\}  \(.*\)$/\1/p' "$dir/SHA256SUMS")"
    names="$(release_files "$dir")" || exit 1
    while IFS= read -r name; do
        case "$name" in SHA256SUMS | SHA256SUMS.minisig2 | manifest.json.minisig2) continue ;; esac
        grep -qxF -- "$name" <<<"$listed" || die "$name is not listed in SHA256SUMS"
    done <<<"$names"
    (cd "$dir" && sha256sum -c SHA256SUMS >/dev/null 2>&1) || die "a file in $dir does not match SHA256SUMS"

    [[ "$(manifest_field "$dir/manifest.json" version)" == "$version" ]] ||
        die "manifest.json is for version $(manifest_field "$dir/manifest.json" version), not $version"
    prefix="$(registry_base)/$(registry_package "$version")/$version/"
    [[ "$prefix" == https://* ]] || die "no registry base for the manifest check"
    while read -r _ url _ _; do
        [[ "$url" == "$prefix"* ]] || die "manifest.json points at $url, outside $prefix"
    done < <(manifest_entries "$dir/manifest.json")

    if [[ "$signed" == 1 ]]; then
        local key="${GW_RELEASE_PUBKEY:-$GW_ROOT/keys/release-signing.pub}" file
        require_cmd minisign
        [[ -f "$key" ]] || die "no public key $key"
        for file in SHA256SUMS manifest.json; do
            [[ -f "$dir/$file.minisig2" ]] || die "$dir/$file is not signed"
            minisign -V -q -m "$dir/$file" -x "$dir/$file.minisig2" -p "$key" >/dev/null ||
                die "$dir/$file.minisig2 does not verify with $key"
        done
        log_ok "SHA256SUMS and manifest.json signatures verify with ${key##*/}"
    fi
    log_ok "$dir: $(wc -l <<<"$names" | tr -d ' ') files match SHA256SUMS; manifest.json is for $version under $prefix"
}

# The description of a release: the notes file, then a "Downloads" section that says the server
# packages carry the Woven bundle of the same version, lists the file groups, explains the checks
# (the gameweaver-verify-<version>-<target> checker the install scripts use, with minisign 2.0 or
# newer as the optional independent check) and names the server image <image>:<version>. <image>
# is a repository without tag or digest; empty leaves the image out. A caller that needs other
# links or mentions in the notes rewrites them in the notes file it passes.
# shellcheck disable=SC2016 # the backticks are Markdown code spans
write_release_description() { # notes out version image
    local notes="$1" out="$2" version="$3" image="$4" moving=""
    # docker-build.sh moves latest-v<major> for X.Y.Z releases only
    if is_plain_release "$version"; then moving=", also tagged \`latest-v${version%%.*}\`"; fi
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
            printf -- '- Server image (linux/amd64 tested, linux/arm64): `%s:%s`%s\n' "$image" "$version" "$moving"
        fi
    } >"$out"
}

# "<link_type> <name>" of a release asset link: the name carries the group shown on the release
# page (Linux, Windows, checksums and signatures, SBOM, provenance, Docker image, changelog).
release_link() { # file
    local file="$1"
    case "$file" in
        gameweaver-verify-*)
            printf 'other Checksums and signatures: %s (signature checker the install scripts use)' "$file" ;;
        gameweaver-*-setup.exe | gameweaver-*.zip) printf 'package Windows: %s' "$file" ;;
        gameweaver-*.tar.gz | gameweaver-*.deb | gameweaver-*.rpm) printf 'package Linux: %s' "$file" ;;
        SHA256SUMS | SHA256SUMS.minisig2 | manifest.json | manifest.json.minisig2 | woven-bundle.json | \
            woven-bundle.json.minisig2 | RPM-GPG-KEY-gameweaver)
            printf 'other Checksums and signatures: %s' "$file" ;;
        *.cdx.json) printf 'other SBOM: %s' "$file" ;;
        *-metadata.json) printf 'other Provenance: %s' "$file" ;;
        image-digest.txt) printf 'image Docker image: %s' "$file" ;;
        CHANGELOG.md) printf 'other Changelog: %s' "$file" ;;
        *) printf 'other Other: %s' "$file" ;;
    esac
}

# Release builds embed the latest pointer URL as the default update check (GW_UPDATE_MANIFEST_URL,
# set from GW_RELEASE_MANIFEST_URL by the release build jobs). Fails unless GW_RELEASE_MANIFEST_URL
# equals the pointer the publish job writes and every gw-server of the release carries it.
# Develop snapshots are built without it and skipped.
check_baked_manifest_url() { # dist version
    local dist="$1" version="$2" want target file
    if is_dev_snapshot "$version"; then
        log_skip "develop snapshot: no update manifest URL is baked in"
        return 0
    fi
    want="${GW_RELEASE_MANIFEST_URL:-}"
    [[ -n "$want" ]] || die "GW_RELEASE_MANIFEST_URL is not set; release builds must bake in the update manifest URL"
    [[ "$want" == "$(latest_manifest_url "$version")" ]] ||
        die "GW_RELEASE_MANIFEST_URL ($want) is not the pointer the publish job writes ($(latest_manifest_url "$version"))"
    for target in "${GW_LINUX_TARGETS[@]}" "${GW_WINDOWS_TARGETS[@]}"; do
        file="$dist/$target/gw-server"
        [[ "$target" == *-windows-* ]] && file="$file.exe"
        [[ -f "$file" ]] || die "missing $file"
        grep -qF -- "$want" "$file" || die "$file was built without GW_UPDATE_MANIFEST_URL=$want"
    done
    log_ok "every gw-server checks $want by default"
}
