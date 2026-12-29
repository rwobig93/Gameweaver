#!/usr/bin/env bash
# Small release directories for the tests of the publishing scripts (publish-release.sh, github.sh),
# signed with a throwaway key. Source this file after common.sh; do not execute it.
#
# The caller sets T (its temporary directory), GW_REGISTRY_BASE and GITHUB_RELEASES
# (https://github.com/<GW_GITHUB_REPOSITORY>/releases). Sourcing makes the key in $T/key and exports
# GW_RELEASE_PUBKEY.

mkdir -p "$T/key"
printf 'the key is made with the first signature\n' >"$T/key/first"
bash "$GW_ROOT/scripts/ci/sign.sh" --test-key "$T/key" "$T/key/first" >/dev/null
export GW_RELEASE_PUBKEY="$T/key/test.pub"

# Runs functions of scripts/lib/publish.sh in a shell of their own.
publish_lib() { # script argument...
    bash -c 'source "$GW_ROOT/scripts/lib/common.sh" && source "$GW_ROOT/scripts/lib/publish.sh" && eval "$1"' _ "$1" "${@:2}"
}

# seal <dir> [sign 0|1]: SHA256SUMS and the signatures over what the directory holds now.
seal() {
    local dir="$1" files=("$1/SHA256SUMS" "$1/manifest.json")
    rm -f "$dir"/SHA256SUMS* "$dir"/manifest*.minisig2
    bash "$GW_ROOT/scripts/ci/checksums.sh" "$dir" >/dev/null
    if [[ "${2:-1}" == 0 ]]; then return 0; fi
    if [[ -f "$dir/manifest-github.json" ]]; then files+=("$dir/manifest-github.json"); fi
    bash "$GW_ROOT/scripts/ci/sign.sh" --test-key "$T/key" "${files[@]}" >/dev/null
}

# make_release <dir> <version> [package] [salt] [sign 0|1]: a small release directory as
# release:assemble and release:sign leave it. 0.1.0 and snapshots have no manifest-github.json.
make_release() {
    local dir="$1" version="$2" package="${3:-gameweaver}" salt="${4:-a}" sign="${5:-1}" f prefix name
    rm -rf "$dir"
    mkdir -p "$dir"
    printf 'server %s %s\n' "$version" "$salt" >"$dir/gameweaver-server-$version-x86_64-unknown-linux-musl.tar.gz"
    printf 'deb %s %s\n' "$version" "$salt" >"$dir/gameweaver-woven-$version-amd64.deb"
    printf 'zip %s %s\n' "$version" "$salt" >"$dir/gameweaver-server-$version-x86_64-pc-windows-msvc.zip"
    printf 'checker %s %s\n' "$version" "$salt" >"$dir/gameweaver-verify-$version-x86_64-unknown-linux-musl"
    printf 'checker %s %s\n' "$version" "$salt" >"$dir/gameweaver-verify-$version-x86_64-pc-windows-msvc.exe"
    printf '#!/bin/sh\n# install %s %s\n' "$version" "$salt" >"$dir/install.sh"
    printf '# install %s %s\r\n' "$version" "$salt" >"$dir/install.ps1"
    : >"$T/entries"
    for f in install.sh install.ps1; do
        printf '%s %s %s %s\n' "${f//./-}" "$f" "$(sha256sum "$dir/$f" | cut -d' ' -f1)" "$(wc -c <"$dir/$f" | tr -d ' ')" >>"$T/entries"
    done
    # shellcheck disable=SC2016 # expanded by the inner shell
    publish_lib 'write_manifest "$2" woven-bundle "$3" "$3" "" "$4"' "$dir/woven-bundle.json" "$version" "$T/entries"
    printf '{"bomFormat":"CycloneDX"}\n' >"$dir/sbom-web.cdx.json"
    printf '{}\n' >"$dir/server-linux-metadata.json"
    printf 'registry.example.test/group/gameweaver/server@sha256:%064d\n' 1 >"$dir/image-digest.txt"
    : >"$T/entries"
    for f in "$dir"/gameweaver-server-*.tar.gz "$dir"/gameweaver-woven-*.deb; do
        printf '%s %s %s %s\n' "$(basename "$f" | tr 'A-Z_' 'a-z-' | cut -c1-40)" "$(basename "$f")" \
            "$(sha256sum "$f" | cut -d' ' -f1)" "$(wc -c <"$f" | tr -d ' ')" >>"$T/entries"
    done
    for name in manifest.json manifest-github.json; do
        prefix="$GW_REGISTRY_BASE/$package/$version/"
        if [[ "$name" == manifest-github.json ]]; then
            case "$version" in 0.1.0 | *-dev.*) continue ;; esac
            prefix="$GITHUB_RELEASES/download/v$version/"
        fi
        awk -v prefix="$prefix" '{ print $1, prefix $2, $3, $4 }' "$T/entries" >"$T/entries.urls"
        # shellcheck disable=SC2016 # expanded by the inner shell
        publish_lib 'write_manifest "$2" release "$3" "$3" "" "$4"' "$dir/$name" "$version" "$T/entries.urls"
    done
    seal "$dir" "$sign"
}
