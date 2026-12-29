#!/usr/bin/env bash
# Shared helpers for the publishing scripts (upload-generic.sh, create-tag.sh, create-release.sh,
# fetch-release.sh, publish-github.sh, cleanup-snapshots.sh) and the release assembly checks of the
# addresses the binaries and install scripts carry. Source this file after common.sh; do not
# execute it. Functions that name $WORK need the caller's private temporary directory in it.
#
# Generic registry layout (<base> = $CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic):
#   <base>/gameweaver/<version>/<file>          every file of a release, immutable
#   <base>/gameweaver-latest/stable/<file>      manifest.json and manifest.json.minisig2 of the
#                                               newest release, replaced by each release. 0.1.0
#                                               installs check only this address and later ones ask
#                                               it when GitHub gives no answer, so it stays and its
#                                               manifest keeps registry URLs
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
# shellcheck source=project-url.sh
source "$GW_ROOT/scripts/lib/project-url.sh"

readonly GW_LATEST_VERSION="stable"
# Release files: flat names, also valid generic package file names.
readonly GW_RELEASE_FILE_PATTERN='^[A-Za-z0-9][A-Za-z0-9._+-]*$'
# The part of them that GitHub keeps. It renames an asset with another character or a trailing
# period, and SHA256SUMS, the manifest and the install scripts would then name a missing file.
readonly GW_GITHUB_FILE_PATTERN='^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9_-])?$'

# The pointer package of a release package; snapshots have none.
latest_package() { # registry package
    case "$1" in
        gameweaver) printf 'gameweaver-latest' ;;
        gameweaver-dryrun) printf 'gameweaver-dryrun-latest' ;;
        *) die "$1 has no latest pointer package" ;;
    esac
}

# The address of manifest.json in the pointer package of a release package.
pointer_manifest_url() { # registry package
    local base package
    base="$(registry_base)" || exit 1
    [[ -n "$base" ]] || die "no registry base: set GW_REGISTRY_BASE or run in CI (CI_API_V4_URL, CI_PROJECT_ID)"
    package="$(latest_package "$1")" || exit 1
    printf '%s/%s/%s/manifest.json' "$base" "$package" "$GW_LATEST_VERSION"
}

# The URL release builds bake in as the default update check (GW_UPDATE_MANIFEST_URL): the newest
# release on GitHub, or the pointer package of the release dry run, which is never on GitHub.
default_manifest_url() { # version
    local base package
    package="$(registry_package "$1")" || exit 1
    if [[ "$package" == gameweaver ]]; then
        base="$(github_releases_url)" || exit 1
        printf '%s/latest/download/manifest-github.json' "$base"
        return 0
    fi
    pointer_manifest_url "$package"
}

# The URL release builds bake in for when the default one gives no answer
# (GW_UPDATE_FALLBACK_MANIFEST_URL): the pointer package on GitLab. Empty for the release dry run,
# whose default already is on GitLab and which must never look at a real release.
fallback_manifest_url() { # version
    local package
    package="$(registry_package "$1")" || exit 1
    if [[ "$package" == gameweaver ]]; then pointer_manifest_url "$package"; fi
}

# The generic package upload URL of a file, from the API base of gitlab_init.
generic_upload_url() { # package version file
    printf '%s/packages/generic/%s/%s/%s' "$(gitlab_project_url)" "$1" "$2" "$3"
}

# Lists the files of the generic package <package>/<version> into $WORK/files as "name sha256 id"
# lines (newest last) and sets PACKAGE_IDS.
load_package_files() { # package version
    local ids id
    gitlab_get_all "$(gitlab_project_url)/packages?package_type=generic&package_name=$1&package_version=$2" "$WORK/packages"
    ids="$(json_query "$WORK/packages" \
        'd.filter(p => p.name === a[0] && p.version === a[1] && p.status !== "pending_destruction").map(p => p.id)' "$1" "$2")"
    # shellcheck disable=SC2034 # read by upload-generic.sh
    PACKAGE_IDS="$ids"
    : >"$WORK/files"
    for id in $ids; do
        [[ "$id" =~ ^[0-9]+$ ]] || die "unexpected package id $id"
        gitlab_get_all "$(gitlab_project_url)/packages/$id/package_files" "$WORK/package-files"
        json_query "$WORK/package-files" \
            'd.filter(f => f.status !== "pending_destruction").sort((x, y) => x.id - y.id).map(f => f.file_name + " " + (f.file_sha256 || "-") + " " + f.id)' \
            >>"$WORK/files"
    done
}

# Prints the "sha256 id" lines of a file name in $WORK/files, oldest first.
existing_copies() { awk -v n="$1" '$1 == n { print $2, $3 }' "$WORK/files"; }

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

# Fails when a file name of a release (one per line) is not one GitHub keeps; a snapshot is never
# there and may use every name release_files accepts.
check_release_names() { # version names
    local name
    if is_dev_snapshot "$1"; then return 0; fi
    while IFS= read -r name; do
        [[ "$name" =~ $GW_GITHUB_FILE_PATTERN ]] || die "GitHub would rename the release file $name"
    done <<<"$2"
}

# The install scripts of a release directory are the ones the Woven bundle manifest lists: a server
# puts the SHA-256 it has from that manifest into the commands that download them from the release.
check_release_scripts() { # dir bundle-manifest
    local key name expected
    for name in install.sh install.ps1; do
        key="${name//./-}"
        expected="$(manifest_entries "$2" | awk -v k="$key" '$1 == k { print $3 }')"
        [[ -n "$expected" ]] || die "$2 lists no $key"
        [[ -f "$1/$name" ]] || die "$1 lacks $name"
        [[ "$(sha256_of "$1/$name")" == "$expected" ]] || die "$1/$name is not the $key of the Woven bundle"
    done
    log_ok "install.sh and install.ps1 are those of the Woven bundle"
}

# Checks a release directory before anything is published:
#   - every file name is one GitHub keeps
#   - SHA256SUMS lists every file except itself and the signatures made after it, and matches
#   - manifest.json, and manifest-github.json for versions that have it (has_github_manifest), are
#     for <version>, every artifact URL is under the address of that manifest and names a file
#     SHA256SUMS lists with the same hash, and the two agree
#   - with <signed> 1: SHA256SUMS and every manifest have a .minisig2 that verifies with minisign
#     against GW_RELEASE_PUBKEY (default keys/release-signing.pub)
check_release_dir() { # dir version signed
    local dir="$1" version="$2" signed="$3" name listed names manifests=(manifest.json)
    [[ -d "$dir" ]] || die "no release directory $dir"
    if has_github_manifest "$version"; then
        manifests+=(manifest-github.json)
    elif [[ -e "$dir/manifest-github.json" || -e "$dir/manifest-github.json.minisig2" ]]; then
        die "$dir holds a manifest-github.json, which $version does not have"
    fi
    for name in SHA256SUMS "${manifests[@]}"; do
        [[ -f "$dir/$name" ]] || die "$dir lacks $name"
    done
    listed="$(sed -n 's/^[0-9a-f]\{64\}  \(.*\)$/\1/p' "$dir/SHA256SUMS")"
    names="$(release_files "$dir")" || exit 1
    check_release_names "$version" "$names"
    while IFS= read -r name; do
        case "$name" in SHA256SUMS | SHA256SUMS.minisig2 | manifest.json.minisig2 | manifest-github.json.minisig2) continue ;; esac
        grep -qxF -- "$name" <<<"$listed" || die "$name is not listed in SHA256SUMS"
    done <<<"$names"
    (cd "$dir" && sha256sum -c SHA256SUMS >/dev/null 2>&1) || die "a file in $dir does not match SHA256SUMS"

    for name in "${manifests[@]}"; do check_manifest_addresses "$dir" "$name" "$version"; done
    if [[ "${#manifests[@]}" == 2 ]]; then check_manifests_agree "$dir" "$version"; fi
    for name in "${manifests[@]}"; do check_manifest_files "$dir" "$name" "$version"; done

    if [[ "$signed" == 1 ]]; then
        local key="${GW_RELEASE_PUBKEY:-$GW_ROOT/keys/release-signing.pub}" file
        require_cmd minisign
        [[ -f "$key" ]] || die "no public key $key"
        for file in SHA256SUMS "${manifests[@]}"; do
            [[ -f "$dir/$file.minisig2" ]] || die "$dir/$file is not signed"
            minisign -V -q -m "$dir/$file" -x "$dir/$file.minisig2" -p "$key" >/dev/null ||
                die "$dir/$file.minisig2 does not verify with $key"
        done
        log_ok "the signatures of SHA256SUMS and ${manifests[*]} verify with ${key##*/}"
    fi
    log_ok "$dir: $(wc -l <<<"$names" | tr -d ' ') files match SHA256SUMS; ${manifests[*]} for $version"
}

# A manifest is for the version, and every artifact URL is under its address.
check_manifest_addresses() { # dir name version
    local found prefix url entries
    found="$(manifest_field "$1/$2" version)"
    [[ "$found" == "$3" ]] || die "$2 is for version $found, not $3"
    prefix="$(manifest_url_prefix "$2" "$3")" || exit 1
    entries="$(manifest_entries "$1/$2")"
    [[ -n "$entries" ]] || die "$2 lists no artifact"
    while read -r _ url _ _; do
        [[ "$url" == "$prefix"* ]] || die "$2 points at $url, outside $prefix"
    done <<<"$entries"
    log_info "$2: artifacts under $prefix"
}

# Every artifact of a manifest is a file SHA256SUMS lists, with the same hash and size.
check_manifest_files() { # dir name version
    local prefix url sha size file
    prefix="$(manifest_url_prefix "$2" "$3")" || exit 1
    while read -r _ url sha size; do
        file="${url#"$prefix"}"
        grep -qxF -- "$sha  $file" "$1/SHA256SUMS" || die "$2 lists $file with a SHA-256 that is not in SHA256SUMS"
        [[ "$(size_of "$1/$file")" == "$size" ]] || die "$2 lists $file with $size bytes, not its size"
    done < <(manifest_entries "$1/$2")
}

# The description of a release: the notes file, then "Install" (the pull of the server image
# <image>:<version> with its moving tag, what the packages hold, the install guide) and "Verify"
# (the signature and hashes with the gameweaver-verify-<version>-<target> checker the install scripts
# use, minisign 2.0 or newer as the optional independent check, the image digest and the SBOMs).
# <image> is a repository without tag or digest; empty leaves the image out. <project files> is the
# address of the files at the release tag (.../blob/v<version>); empty leaves the guide link out.
# <moving> 0 leaves out that latest-v<major> points at this release. A caller that needs other
# links or mentions in the notes rewrites them in the notes file it passes.
# shellcheck disable=SC2016 # the backticks are Markdown code spans
write_release_description() { # notes out version image [project files] [moving]
    local notes="$1" out="$2" version="$3" image="$4" files="${5:-}" moving="${6:-1}"
    local update_manifests='manifest `manifest.json`' checker="gameweaver-verify-$3-x86_64-unknown-linux-musl"
    if has_github_manifest "$version"; then
        update_manifests='manifests `manifest.json` (files on GitLab) and `manifest-github.json` (files on GitHub)'
    fi
    # docker-build.sh moves latest-v<major> for X.Y.Z releases only
    is_plain_release "$version" || moving=0
    {
        # Without the blank lines the notes end with.
        printf '%s\n\n## Install\n\n' "$(cat "$notes")"
        if [[ -n "$image" ]]; then
            printf '```sh\ndocker pull %s:%s\n```\n\n' "$image" "$version"
            if [[ "$moving" == 1 ]]; then
                printf '`%s:latest-v%s` now points at this release\n\n' "$image" "${version%%.*}"
            fi
        fi
        printf 'Every server package (tarball, .deb, .rpm, zip, setup program and the server image) includes the Woven bundle of the same version, %s, so the server can install and update Woven on your hosts\n\n' "$version"
        printf -- '- Linux: server, Woven and update helper tarballs, .deb and .rpm packages for x86_64 (tested) and aarch64\n'
        printf -- '- Windows: server and Woven zips and setup programs for x64 (tested) and arm64\n'
        if [[ -n "$image" ]]; then
            printf -- '- Server image: linux/amd64 (tested) and linux/arm64\n'
        fi
        printf -- '- Checksums and signatures: `SHA256SUMS` with its signature `SHA256SUMS.minisig2`, the update %s, the Woven bundle manifest `woven-bundle.json` with their signatures, and the rpm signing key `RPM-GPG-KEY-gameweaver`\n' "$update_manifests"
        if [[ -n "$files" ]]; then
            printf '\nFollow the [install guide](%s/docs/user/README.md) for your system\n' "$files"
        fi

        printf '\n## Verify\n\n'
        printf 'Download the files you need, `SHA256SUMS`, `SHA256SUMS.minisig2` and the signature checker `gameweaver-verify-%s-<target>` for your system. Check the signature, then the files:\n\n' "$version"
        printf '```sh\nchmod +x %s\n./%s verify SHA256SUMS SHA256SUMS.minisig2\nsha256sum --check --ignore-missing SHA256SUMS\n```\n\n' "$checker" "$checker"
        printf 'On Windows run the `.exe` checker with the same arguments, then compare `Get-FileHash <file>` with the line of the file in `SHA256SUMS`\n\n'
        printf 'An optional independent check uses minisign 2.0 or newer and `release-signing.pub` from the repository:\n\n'
        printf '```sh\nminisign -Vm SHA256SUMS -x SHA256SUMS.minisig2 -p release-signing.pub\n```\n\n'
        if [[ -n "$image" ]]; then
            printf 'Check the image you pulled. The digest shown must end in the same `sha256:` value as the one in the attached `image-digest.txt`:\n\n'
            printf '```sh\ndocker image inspect --format \047{{index .RepoDigests 0}}\047 %s:%s\n```\n\n' "$image" "$version"
        fi
        printf 'The SBOMs are CycloneDX JSON lists of what is inside the release. Read one with `jq`:\n\n'
        printf '```sh\njq -r \047.components[] | "\\(.name) \\(.version)"\047 sbom-web.cdx.json\n```\n\n'
        printf -- '- `sbom-rust-<crate>.cdx.json`: the Rust crates a program is built from\n'
        printf -- '- `sbom-web.cdx.json`: the npm packages bundled in the web app\n'
    } >"$out"
}

# The server image on GitHub's registry, without a tag: the repository in lower case, as GHCR wants it.
github_image() {
    github_releases_url >/dev/null || exit 1
    printf 'ghcr.io/%s' "${GW_GITHUB_REPOSITORY,,}"
}

# Rewrites a notes file for GitHub. A commit link to <project>, the project page on GitLab, points
# at the same commit of the mirror. GitHub notifies whoever "@name" names and links "#12" and "GH-12"
# to an issue of the mirror that has nothing to do with it, so a zero-width space after the sign keeps
# commit text from doing either; it is invisible and, unlike a character reference, also right in a
# code span. A character reference could spell the signs, so it is broken up the same way; &lt; is
# the one release-notes.sh writes. Commit text cannot spell a link: release-notes.sh breaks up "](".
write_github_notes() { # notes out project
    local releases
    [[ "$3" =~ $GW_PROJECT_URL_PATTERN ]] || die "CI_PROJECT_URL is not a plain https URL"
    releases="$(github_releases_url)" || exit 1
    node -e '
        const fs = require("fs");
        const [notes, out, project, mirror] = process.argv.slice(1);
        const text = fs.readFileSync(notes, "utf8")
            .replace(/&(?!lt;)(?=#?[A-Za-z0-9]+;)/g, "&\u200b")
            .replace(/(?<![A-Za-z0-9])@(?=[A-Za-z0-9])/g, "@\u200b")
            .replace(/#(?=[0-9])/g, "#\u200b")
            .replace(/\bGH-(?=[0-9])/gi, (sign) => sign + "\u200b")
            .split("](" + project + "/-/commit/").join("](" + mirror + "/commit/");
        fs.writeFileSync(out, text);
    ' "$1" "$2" "$3" "${releases%/releases}"
}

# "<link_type> <name>" of a release asset link: the name carries the group shown on the release
# page (Linux, Windows, checksums and signatures, SBOM, provenance, Docker image, changelog).
release_link() { # file
    local file="$1"
    case "$file" in
        install.sh) printf 'package Linux: %s' "$file" ;;
        install.ps1) printf 'package Windows: %s' "$file" ;;
        gameweaver-verify-*)
            printf 'other Checksums and signatures: %s (signature checker the install scripts use)' "$file" ;;
        gameweaver-*-setup.exe | gameweaver-*.zip) printf 'package Windows: %s' "$file" ;;
        gameweaver-*.tar.gz | gameweaver-*.deb | gameweaver-*.rpm) printf 'package Linux: %s' "$file" ;;
        SHA256SUMS | SHA256SUMS.minisig2 | manifest.json | manifest.json.minisig2 | manifest-github.json | \
            manifest-github.json.minisig2 | woven-bundle.json | woven-bundle.json.minisig2 | RPM-GPG-KEY-gameweaver)
            printf 'other Checksums and signatures: %s' "$file" ;;
        *.cdx.json) printf 'other SBOM: %s' "$file" ;;
        *-metadata.json) printf 'other Provenance: %s' "$file" ;;
        image-digest.txt) printf 'image Docker image: %s' "$file" ;;
        CHANGELOG.md) printf 'other Changelog: %s' "$file" ;;
        *) printf 'other Other: %s' "$file" ;;
    esac
}

# Fails unless a variable the release build jobs bake in holds the address this release needs.
check_release_address() { # variable expected description
    [[ -n "${!1:-}" ]] || die "$1 is not set; release builds must bake in the $3"
    [[ "${!1}" == "$2" ]] || die "$1 (${!1}) is not the $3 of this release ($2)"
}

# Fails unless a gw-server carries exactly the given update check addresses; an empty one must be
# absent, whatever its host. Both are plain strings in the binary, so this cannot tell which one is
# the default.
check_server_addresses() { # file default fallback
    local file="$1" default="$2" fallback="$3" path
    [[ -f "$file" ]] || die "missing $file"
    [[ -z "$default" ]] || grep -qF -- "$default" "$file" || die "$file was built without GW_UPDATE_MANIFEST_URL=$default"
    [[ -z "$fallback" ]] || grep -qF -- "$fallback" "$file" || die "$file was built without GW_UPDATE_FALLBACK_MANIFEST_URL=$fallback"
    for path in /releases/latest/download/manifest-github.json \
        "/gameweaver-latest/$GW_LATEST_VERSION/manifest.json" "/gameweaver-dryrun-latest/$GW_LATEST_VERSION/manifest.json"; do
        if [[ "$default" == *"$path" || "$fallback" == *"$path" ]]; then continue; fi
        ! grep -qF -- "$path" "$file" || die "$file carries an update check address it must not have (...$path)"
    done
}

# Release builds embed two update check addresses: GW_UPDATE_MANIFEST_URL and, for when that gives
# no answer, GW_UPDATE_FALLBACK_MANIFEST_URL. The build jobs set them from GW_RELEASE_MANIFEST_URL
# and GW_RELEASE_FALLBACK_MANIFEST_URL. Fails unless both variables hold the addresses of
# default_manifest_url and fallback_manifest_url and every gw-server carries both. The dry run has
# only the first and develop snapshots have neither; there the others must be absent.
check_baked_manifest_urls() { # dist version
    local dist="$1" version="$2" default="" fallback="" target file
    if ! is_dev_snapshot "$version"; then
        default="$(default_manifest_url "$version")" || exit 1
        fallback="$(fallback_manifest_url "$version")" || exit 1
        check_release_address GW_RELEASE_MANIFEST_URL "$default" "update check address"
        if [[ -n "$fallback" ]]; then
            check_release_address GW_RELEASE_FALLBACK_MANIFEST_URL "$fallback" "fallback address of the update check"
        fi
    fi
    for target in "${GW_LINUX_TARGETS[@]}" "${GW_WINDOWS_TARGETS[@]}"; do
        file="$dist/$target/gw-server"
        [[ "$target" == *-windows-* ]] && file="$file.exe"
        check_server_addresses "$file" "$default" "$fallback"
    done
    log_ok "every gw-server checks ${default:-no address} by default, with ${fallback:-no address} as the fallback"
}

# install.sh and install.ps1 download from the address they are stamped with: GitHub for a release
# (GW_DOWNLOAD_BASE of the packaging jobs) with the generic registry as the fallback, the generic
# registry alone for snapshots and the dry run. Fails when either script of <dir> carries another
# address or fallback, or has no fallback line at all.
check_stamped_registry() { # dir version
    local package registry expected fallback="" stamped name reader
    package="$(registry_package "$2")" || exit 1
    registry="$(registry_base)" || exit 1
    [[ -n "$registry" ]] || die "no registry base: set GW_REGISTRY_BASE or run in CI (CI_API_V4_URL, CI_PROJECT_ID)"
    expected="$registry"
    if [[ "$package" == gameweaver ]]; then
        expected="$(github_releases_url)/download" || exit 1
        fallback="$registry"
    fi
    for name in install.sh install.ps1; do
        reader=stamp_sh
        [[ "$name" == *.ps1 ]] && reader=stamp_ps1
        stamped="$("$reader" "$1/$name" registry)"
        [[ "$stamped" == "$expected" ]] || die "$name downloads from '$stamped', not from $expected"
        [[ "$(grep -cE $'# stamp:fallback\r?$' "$1/$name")" == 1 ]] || die "$name has no line for the fallback address"
        stamped="$("$reader" "$1/$name" fallback)"
        [[ "$stamped" == "$fallback" ]] || die "$name falls back to '$stamped', expected '$fallback'"
    done
    log_ok "install.sh and install.ps1 download from $expected, with ${fallback:-no address} as the fallback"
}
