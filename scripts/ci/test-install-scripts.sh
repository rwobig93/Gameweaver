#!/usr/bin/env bash
# Tests of the Linux install scripts (packaging/linux/install.sh and uninstall.sh) and of
# scripts/ci/package-tarball.sh, with stand-in binaries and a stand-in checker. Installs go
# under a prefix (GW_INSTALL_ROOT), so no root, systemd or network is needed; the server-mode
# cases need openssl and curl and are skipped without them. GW_REQUIRE_TLS_CASES=1 fails
# instead of skipping them (CI sets it: they test CA pinning before the enrollment token is sent
# and the redirect rules of release downloads).
#
# Usage: scripts/ci/test-install-scripts.sh
# Run it on Ubuntu to match the install target: dash for sh and mawk for awk.
#   docker run --rm -v "$PWD:/w:ro" ubuntu:24.04 bash -c 'apt-get update -qq && apt-get install -y -qq curl openssl >/dev/null && bash /w/scripts/ci/test-install-scripts.sh'
# Exit: 0 all passed; 1 a check failed.
# The stand-in scripts are written from single-quoted text on purpose.
# shellcheck disable=SC2016
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly INSTALL="$GW_ROOT/packaging/linux/install.sh"
readonly UNINSTALL="$GW_ROOT/packaging/linux/uninstall.sh"
readonly PACKAGE="$GW_ROOT/scripts/ci/package-tarball.sh"
readonly VERSION="1.3.0"
ARCH="$(uname -m)"
[[ "$ARCH" == arm64 ]] && ARCH=aarch64
OTHER=aarch64
[[ "$ARCH" == aarch64 ]] && OTHER=x86_64
readonly ARCH OTHER
readonly TARGET="$ARCH-unknown-linux-musl"
readonly OTHER_TARGET="$OTHER-unknown-linux-musl"

WORK="$(mktemp -d)"
readonly WORK
SERVER_PID=""
REDIRECT_PID=""
cleanup() {
    [[ -z "$SERVER_PID" ]] || kill "$SERVER_PID" 2>/dev/null || true
    [[ -z "$REDIRECT_PID" ]] || kill "$REDIRECT_PID" 2>/dev/null || true
    rm -rf "$WORK"
}
trap cleanup EXIT

PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}
check() { # description command...
    local description="$1"
    shift
    if "$@" >/dev/null 2>&1; then pass; else fail "$description"; fi
}
check_not() {
    local description="$1"
    shift
    if "$@" >/dev/null 2>&1; then fail "$description"; else pass; fi
}
contains() { grep -q -F -- "$2" <<<"$1"; }
expect_in() { # description text needle
    if contains "$2" "$3"; then pass; else fail "$1 (wanted: $3; got: $2)"; fi
}

# Whether this file system keeps modes (it does not on Windows checkouts).
MODES=0
touch "$WORK/modeprobe"
chmod 0640 "$WORK/modeprobe"
[[ "$(stat -c %a "$WORK/modeprobe")" == 640 ]] && MODES=1
readonly MODES
check_mode() { # path mode description
    if [[ "$MODES" -eq 0 || "$(stat -c %a "$1")" == "$2" ]]; then pass; else fail "$3"; fi
}
check_text() { # actual wanted description
    if [[ "$1" == "$2" ]]; then pass; else fail "$3 (got: $1)"; fi
}
rc_is() { # wanted description ; reads RC
    if [[ $RC -eq $1 ]]; then pass; else fail "$2 (exit $RC: $OUT)"; fi
}
rc_not0() { # description ; reads RC
    if [[ $RC -ne 0 ]]; then pass; else fail "$1"; fi
}

# --- fixtures ---------------------------------------------------------------------------------

BIN="$WORK/bin"
mkdir -p "$BIN" "$WORK/verifiers"
make_bin() { printf '#!/bin/sh\n%s\n' "$2" >"$BIN/$1"; chmod 0755 "$BIN/$1"; }
make_bin gw-server 'if [ "$1 $2" = "secrets init-kek" ]; then
    while [ $# -gt 0 ]; do [ "$1" = --out ] && out=$2; shift; done
    printf kek >"$out"
fi'
make_bin gw-woven 'if [ "$1" = enroll ]; then
    cat >"$GW_TEST_ENROLL_LOG"; echo "$*" >>"$GW_TEST_ENROLL_LOG"
    [ -z "${GW_TEST_PROBE:-}" ] || { env; cat /proc/[0-9]*/cmdline; } >"$GW_TEST_PROBE" 2>/dev/null
    exit "${GW_TEST_ENROLL_RC:-0}"
fi'
make_bin gw-update-helper 'echo helper'
make_bin gw-shim 'echo shim'

# The stand-in checker accepts a signature file that holds the SHA-256 of the signed file.
for t in "$TARGET" "$OTHER_TARGET"; do
    printf '#!/bin/sh\n# %s\n[ "$1" = verify ] && [ "$(sha256sum "$2" | cut -d" " -f1)" = "$(cat "$3")" ]\n' "$t" \
        >"$WORK/verifiers/gameweaver-verify-$VERSION-$t"
done
sign() { sha256sum "$1" | cut -d' ' -f1 >"$1.minisig2"; }

printf 'untrusted comment: test current\nRWTESTKEYCURRENT0123456789abcdefghijklmnopqrstuvwxyz+/=\n' >"$WORK/current.pub"
printf 'untrusted comment: test next\nRWTESTKEYNEXT0123456789abcdefghijklmnopqrstuvwxyzAB+/=\n' >"$WORK/next.pub"

export SOURCE_DATE_EPOCH=1700000000
export GW_KEY_CURRENT_FILE="$WORK/current.pub" GW_KEY_NEXT_FILE="$WORK/next.pub"
# The registry base comes from the cases alone, not from the pipeline that runs them.
unset CI_API_V4_URL CI_PROJECT_ID
export GW_REGISTRY_PACKAGE=gameweaver GW_REGISTRY_BASE=https://registry.invalid/packages/generic
unset GW_DOWNLOAD_BASE
printf 'stand-in third-party license inventory\n' >"$WORK/THIRD_PARTY_LICENSES.md"
export GW_THIRD_PARTY_LICENSES="$WORK/THIRD_PARTY_LICENSES.md"

# Manifest in the strict one-entry-per-line format the release writes.
make_manifest() { # out scope version key=file...
    local out="$1" scope="$2" version="$3" dir entry key file n=0 total
    shift 3
    dir="$(dirname "$out")"
    total=$#
    {
        printf '{\n  "schema": 1,\n  "product": "gameweaver",\n  "scope": "%s",\n  "channel": "stable",\n' "$scope"
        printf '  "version": "%s",\n  "released_at": "2026-12-01T00:00:00Z",\n  "min_version_allowed": "1.0.0",\n' "$version"
        printf '  "notes_url": "https://example.invalid/notes",\n  "artifacts": {\n'
        for entry in "$@"; do
            key="${entry%%=*}"
            file="${entry#*=}"
            n=$((n + 1))
            printf '    "%s": { "url": "%s", "sha256": "%s", "size": %s }' "$key" "$file" \
                "$(sha256sum "$dir/$file" | cut -d' ' -f1)" "$(wc -c <"$dir/$file" | tr -d ' ')"
            [[ $n -lt $total ]] && printf ','
            printf '\n'
        done
        printf '  }\n}\n'
    } >"$out"
}

build_tarball() { # component out-dir [bundle]
    local component="$1" out="$2" bundle="${3:-}"
    local args=("$component" "$TARGET" "$VERSION" --verifier-dir "$WORK/verifiers" --bin-dir "$BIN" --out-dir "$out")
    [[ -z "$bundle" ]] || args+=(--woven-bundle "$bundle")
    bash "$PACKAGE" "${args[@]}"
}

# --- package-tarball.sh -------------------------------------------------------------------------

log_info "package-tarball.sh"
mkdir -p "$WORK/dist-w"
build_tarball woven "$WORK/dist-w" >/dev/null
WOVEN_TGZ="$WORK/dist-w/gameweaver-woven-$VERSION-$TARGET.tar.gz"
check "the woven tarball is written" test -f "$WOVEN_TGZ"

mkdir -p "$WORK/unpack-w"
tar -xzf "$WOVEN_TGZ" -C "$WORK/unpack-w"
WOVEN_DIR="$WORK/unpack-w/gameweaver-woven-$VERSION-$TARGET"
for f in bin/gw-woven libexec/gw-update-helper libexec/gw-shim gw-verify install.sh uninstall.sh LICENSE THIRD_PARTY_LICENSES.md README.txt \
    systemd/gameweaver-woven.service systemd/gw-game@.service systemd/gameweaver-update@.service \
    polkit/50-gameweaver-woven.rules polkit/60-gameweaver-update-woven.rules \
    tmpfiles.d/gameweaver-steam.conf config/woven.example.toml; do
    check "the woven tarball has $f" test -e "$WOVEN_DIR/$f"
done
check_not "the woven tarball has no unstamped value" grep -q "'@GW_" "$WOVEN_DIR/install.sh"
check "install.sh carries the version" grep -q "^GW_STAMP_VERSION='$VERSION'" "$WOVEN_DIR/install.sh"
check "install.sh carries both keys" grep -q "RWTESTKEYNEXT" "$WOVEN_DIR/install.sh"
check "install.sh carries the checker hash of this target" \
    grep -q "VERIFIER_${ARCH^^}_SHA='$(sha256sum "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" | cut -d' ' -f1)'" "$WOVEN_DIR/install.sh"
check "install.sh carries the checker hash of the other target" \
    grep -q "VERIFIER_${OTHER^^}_SHA='$(sha256sum "$WORK/verifiers/gameweaver-verify-$VERSION-$OTHER_TARGET" | cut -d' ' -f1)'" "$WOVEN_DIR/install.sh"

mkdir -p "$WORK/dist-w2"
build_tarball woven "$WORK/dist-w2" >/dev/null
check "the tarball is reproducible" cmp "$WOVEN_TGZ" "$WORK/dist-w2/gameweaver-woven-$VERSION-$TARGET.tar.gz"

# A server tarball needs a bundle.
BUNDLE="$WORK/bundle"
mkdir -p "$BUNDLE"
cp "$WOVEN_TGZ" "$BUNDLE/gameweaver-woven-$VERSION-$TARGET.tar.gz"
cp "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" "$BUNDLE/gw-verify-$TARGET"
cp "$WOVEN_DIR/install.sh" "$BUNDLE/install.sh"
make_manifest "$BUNDLE/woven-bundle.json" woven-bundle "$VERSION" \
    "woven-tarball-$TARGET=gameweaver-woven-$VERSION-$TARGET.tar.gz" "verifier-$TARGET=gw-verify-$TARGET" "install-sh=install.sh"
sign "$BUNDLE/woven-bundle.json"
mkdir -p "$WORK/dist-s"
check_not "a server tarball without a bundle is refused" build_tarball server "$WORK/dist-s"
BAD_BUNDLE="$WORK/bundle-missing"
mkdir -p "$BAD_BUNDLE"
cp "$BUNDLE/woven-bundle.json" "$BAD_BUNDLE/"
check_not "a bundle with a missing listed file is refused" build_tarball server "$WORK/dist-s" "$BAD_BUNDLE"
UNSIGNED="$WORK/bundle-unsigned"
cp -R "$BUNDLE" "$UNSIGNED"
rm "$UNSIGNED/woven-bundle.json.minisig2"
check_not "REQUIRE_SIGNED_BUNDLE refuses an unsigned bundle" env REQUIRE_SIGNED_BUNDLE=1 bash "$PACKAGE" server "$TARGET" "$VERSION" \
    --verifier-dir "$WORK/verifiers" --bin-dir "$BIN" --out-dir "$WORK/dist-s" --woven-bundle "$UNSIGNED"
build_tarball server "$WORK/dist-s" "$BUNDLE" >/dev/null
SERVER_TGZ="$WORK/dist-s/gameweaver-server-$VERSION-$TARGET.tar.gz"
check "the server tarball is written" test -f "$SERVER_TGZ"
check "the server tarball carries the bundle manifest and signature" bash -c \
    "tar -tzf '$SERVER_TGZ' | grep -q 'share/woven-bundle/woven-bundle.json.minisig2'"
check "the server tarball carries the license inventory" bash -c \
    "tar -xzOf '$SERVER_TGZ' gameweaver-server-$VERSION-$TARGET/THIRD_PARTY_LICENSES.md | cmp -s - '$GW_THIRD_PARTY_LICENSES'"
check "the woven tarball carries the license inventory unchanged" cmp "$WOVEN_DIR/THIRD_PARTY_LICENSES.md" "$GW_THIRD_PARTY_LICENSES"
check_not "a tarball without the license inventory is refused" env GW_THIRD_PARTY_LICENSES="$WORK/missing.md" \
    bash "$PACKAGE" woven "$TARGET" "$VERSION" --verifier-dir "$WORK/verifiers" --bin-dir "$BIN" --out-dir "$WORK/dist-nolic"

# --- the stamped download address ---------------------------------------------------------------

GITHUB_BASE=https://github.invalid/owner/repo/releases/download
stamped_registry() { # package download-base ; sets STAMPED, STAMPED_FALLBACK, RC and OUT
    rm -rf "$WORK/dist-gh" "$WORK/unpack-gh"
    mkdir -p "$WORK/dist-gh" "$WORK/unpack-gh"
    set +e
    OUT="$(GW_REGISTRY_PACKAGE="$1" GW_DOWNLOAD_BASE="$2" build_tarball woven "$WORK/dist-gh" 2>&1)"
    RC=$?
    set -e
    STAMPED=""
    STAMPED_FALLBACK=""
    [[ $RC -eq 0 ]] || return 0
    tar -xzf "$WORK/dist-gh/gameweaver-woven-$VERSION-$TARGET.tar.gz" -C "$WORK/unpack-gh"
    local script="$WORK/unpack-gh/gameweaver-woven-$VERSION-$TARGET/install.sh"
    STAMPED="$(sed -n "s/^GW_STAMP_REGISTRY='\([^']*\)'.*/\1/p" "$script")"
    STAMPED_FALLBACK="$(sed -n "s/^GW_STAMP_FALLBACK='\([^']*\)'.*/\1/p" "$script")"
}
stamped_registry gameweaver-dev "$GITHUB_BASE"
check_text "$STAMPED" "$GW_REGISTRY_BASE" "a snapshot package keeps the registry"
check_text "$STAMPED_FALLBACK" "" "a snapshot package has no fallback"
stamped_registry gameweaver ""
check_text "$STAMPED_FALLBACK" "" "without a download base there is no fallback"
stamped_registry gameweaver "http://github.invalid/owner/repo/releases/download"
rc_not0 "an http download base is refused"
stamped_registry gameweaver "https://github.invalid/owner/repo/releases"
rc_not0 "a download base that is not a release download URL is refused"
for bad in "$GITHUB_BASE" "$GITHUB_BASE/" "http://registry.invalid/packages/generic" "https://user@registry.invalid/generic"; do
    GW_REGISTRY_BASE="$bad" stamped_registry gameweaver "$GITHUB_BASE"
    rc_not0 "a release package with the fallback $bad is refused"
done
GW_REGISTRY_BASE="" stamped_registry gameweaver "$GITHUB_BASE"
rc_is 0 "a release package without a registry base is written ($OUT)"
check_text "$STAMPED_FALLBACK" "" "without a registry base there is no fallback"
stamped_registry gameweaver "$GITHUB_BASE/"
check_text "$STAMPED" "$GITHUB_BASE" "a release package is stamped with the download base"
check_text "$STAMPED_FALLBACK" "$GW_REGISTRY_BASE" "a release package is stamped with the registry as the fallback"
GITHUB_SCRIPT="$WORK/github-lone"
mkdir -p "$GITHUB_SCRIPT"
cp "$WORK/unpack-gh/gameweaver-woven-$VERSION-$TARGET/install.sh" "$GITHUB_SCRIPT/install.sh"

# --- install.sh from a file, into a prefix ------------------------------------------------------

new_prefix() {
    PREFIX="$WORK/root-$1"
    O="$PREFIX/opt/gameweaver"
    rm -rf "$PREFIX"
    mkdir -p "$PREFIX"
}
run_install() { # args... ; sets OUT and RC
    set +e
    OUT="$(GW_INSTALL_ROOT="$PREFIX" TMPDIR="$WORK" GW_TEST_ENROLL_LOG="$WORK/enroll.log" sh "$@" 2>&1)"
    RC=$?
    set -e
}
leftover_temp() { compgen -G "$WORK/gameweaver-install.*" >/dev/null; }

log_info "install.sh --from-file (woven)"
new_prefix woven
run_install "$INSTALL" woven --from-file "$WOVEN_TGZ" --yes
rc_is 0 "woven --from-file succeeds ($OUT)"
expect_in "an unsigned file install says so" "$OUT" "no signature was checked"
for f in bin/gw-woven libexec/gw-shim libexec/gw-update-helper install-kind; do
    check "installed $f" test -f "$O/$f"
done
check_text "$(cat "$O/install-kind")" tarball "install-kind holds tarball"
check "the symlink points at the installed binary" test "$(readlink "$PREFIX/usr/local/bin/gw-woven")" = /opt/gameweaver/bin/gw-woven
check_not "the checker is not installed" test -e "$O/bin/gw-verify" -o -e "$O/libexec/gw-verify"
for f in etc/systemd/system/gameweaver-woven.service etc/systemd/system/gw-game@.service etc/systemd/system/gw-steam.socket \
    etc/systemd/system/gameweaver-update@.service etc/polkit-1/rules.d/50-gameweaver-woven.rules \
    etc/polkit-1/rules.d/60-gameweaver-update-woven.rules etc/tmpfiles.d/gameweaver-steam.conf \
    etc/gameweaver-woven/woven.toml srv/gameweaver-woven/servers; do
    check "installed $f" test -e "$PREFIX/$f"
done
check_mode "$O/bin/gw-woven" 755 "binary mode is 0755"
check_mode "$PREFIX/etc/gameweaver-woven/woven.toml" 640 "woven.toml mode is 0640"
check_mode "$PREFIX/srv/gameweaver-woven/servers" 2750 "servers dir mode is 2750"
check_not "no temporary files are left" leftover_temp
check_not "no staging files are left in the layout" bash -c "find '$PREFIX' -name '*.gw-new.*' | grep -q ."

echo "# edited by the admin" >>"$PREFIX/etc/gameweaver-woven/woven.toml"
echo "stale" >"$O/libexec/gw-shim"
run_install "$INSTALL" woven --from-file "$WOVEN_TGZ" --yes
rc_is 0 "the upgrade succeeds ($OUT)"
check "the upgrade keeps the admin's config" grep -q "edited by the admin" "$PREFIX/etc/gameweaver-woven/woven.toml"
check "the upgrade replaces the shim" grep -q shim "$O/libexec/gw-shim"

log_info "install.sh server and the bundle swap"
new_prefix server
run_install "$INSTALL" server --from-file "$SERVER_TGZ" --yes
rc_is 0 "server --from-file succeeds ($OUT)"
check "the bundle manifest is installed" test -f "$O/share/woven-bundle/woven-bundle.json"
check "the bundle signature is installed" test -f "$O/share/woven-bundle/woven-bundle.json.minisig2"
check "every listed artifact is installed" test -f "$O/share/woven-bundle/gameweaver-woven-$VERSION-$TARGET.tar.gz"
check "the key-encryption key is created" test -f "$PREFIX/etc/gameweaver/kek"
check_mode "$PREFIX/etc/gameweaver/kek" 400 "kek mode is 0400"
check_mode "$O/share/woven-bundle/woven-bundle.json" 644 "bundle files are 0644"
check "server.toml is created" test -f "$PREFIX/etc/gameweaver/server.toml"
check "the server unit is installed" test -f "$PREFIX/etc/systemd/system/gameweaver-server.service"
check "the server update rule is installed" test -f "$PREFIX/etc/polkit-1/rules.d/60-gameweaver-update-server.rules"
echo "old" >"$O/share/woven-bundle/stale-file"
echo "keep me" >"$PREFIX/etc/gameweaver/kek"
run_install "$INSTALL" server --from-file "$SERVER_TGZ" --yes
rc_is 0 "the server upgrade succeeds ($OUT)"
check_not "no file of the old bundle survives the swap" test -e "$O/share/woven-bundle/stale-file"
check "the upgrade keeps the key-encryption key" grep -q "keep me" "$PREFIX/etc/gameweaver/kek"
check_not "no bundle staging dirs are left" bash -c "ls '$O/share' | grep -q 'install-'"

log_info "install.sh from an unpacked tarball"
new_prefix local
run_install "$WOVEN_DIR/install.sh" woven --yes
rc_is 0 "installing the unpacked directory works ($OUT)"
check "the unpacked directory install lays out the binary" test -f "$PREFIX/opt/gameweaver/bin/gw-woven"

# --- uninstall.sh -------------------------------------------------------------------------------

log_info "uninstall.sh"
new_prefix un
run_install "$INSTALL" woven --from-file "$WOVEN_TGZ" --yes
mkdir -p "$PREFIX/var/lib/gameweaver-woven"
echo "identity" >"$PREFIX/var/lib/gameweaver-woven/id"
set +e
OUT="$(GW_INSTALL_ROOT="$PREFIX" sh "$UNINSTALL" woven --dry-run 2>&1)"
RC=$?
set -e
rc_is 0 "the dry run succeeds"
check "the dry run removes nothing" test -f "$PREFIX/opt/gameweaver/bin/gw-woven"
expect_in "the dry run lists the binary" "$OUT" "would remove: $PREFIX/opt/gameweaver/bin/gw-woven"
GW_INSTALL_ROOT="$PREFIX" sh "$UNINSTALL" woven --yes >/dev/null
check_not "uninstall removes the binary" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"
check_not "uninstall removes the units" test -e "$PREFIX/etc/systemd/system/gw-game@.service"
check_not "uninstall removes the polkit rules" test -e "$PREFIX/etc/polkit-1/rules.d/50-gameweaver-woven.rules"
check "uninstall keeps data" test -f "$PREFIX/var/lib/gameweaver-woven/id"
check "uninstall keeps the config" test -f "$PREFIX/etc/gameweaver-woven/woven.toml"
GW_INSTALL_ROOT="$PREFIX" sh "$UNINSTALL" woven --yes --purge >/dev/null
check_not "purge removes data" test -e "$PREFIX/var/lib/gameweaver-woven"
check_not "purge removes the config" test -e "$PREFIX/etc/gameweaver-woven"
check_not "purge removes the game servers directory" test -e "$PREFIX/srv/gameweaver-woven"

# --- the signed bundle manifest, offline --------------------------------------------------------

log_info "install.sh --bundle-manifest (offline)"
OFFLINE="$WORK/offline"
mkdir -p "$OFFLINE"
cp "$WOVEN_TGZ" "$OFFLINE/woven.tar.gz"
cp "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" "$OFFLINE/gw-verify"
cp "$WOVEN_DIR/install.sh" "$OFFLINE/install.sh"
make_manifest "$OFFLINE/woven-bundle.json" woven-bundle "$VERSION" "woven-tarball-$TARGET=woven.tar.gz"
sign "$OFFLINE/woven-bundle.json"
new_prefix offline
run_install "$OFFLINE/install.sh" woven --from-file "$OFFLINE/woven.tar.gz" --bundle-manifest "$OFFLINE/woven-bundle.json" --yes
rc_is 0 "the verified offline install succeeds ($OUT)"
expect_in "the offline install reports the verification" "$OUT" "Verified"

cp "$OFFLINE/woven.tar.gz" "$OFFLINE/tampered.tar.gz"
printf 'x' >>"$OFFLINE/tampered.tar.gz"
new_prefix tamper
run_install "$OFFLINE/install.sh" woven --from-file "$OFFLINE/tampered.tar.gz" --bundle-manifest "$OFFLINE/woven-bundle.json" --yes
rc_not0 "a file that does not match its entry is refused"
expect_in "the refusal names the manifest" "$OUT" "does not match any entry"
check_not "nothing is installed after a refusal" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"

cp "$OFFLINE/woven-bundle.json" "$OFFLINE/bad-sig.json"
printf '%s\n' "not a signature" >"$OFFLINE/bad-sig.json.minisig2"
run_install "$OFFLINE/install.sh" woven --from-file "$OFFLINE/woven.tar.gz" --bundle-manifest "$OFFLINE/bad-sig.json" --yes
rc_not0 "a bad manifest signature is refused"
expect_in "the refusal names the signature" "$OUT" "signature"

# Valid signature, unexpected shape.
shape_case() { # description sed-expression
    local description="$1" expr="$2"
    sed "$expr" "$OFFLINE/woven-bundle.json" >"$OFFLINE/shape.json"
    sign "$OFFLINE/shape.json"
    run_install "$OFFLINE/install.sh" woven --from-file "$OFFLINE/woven.tar.gz" --bundle-manifest "$OFFLINE/shape.json" --yes
    rc_not0 "$description is refused"
    expect_in "$description names the shape" "$OUT" "unexpected shape"
}
shape_case "an unexpected line" 's/^  "channel": "stable",$/  "channel": "stable",\n  "extra": 1,/'
shape_case "another scope" 's/"woven-bundle"/"release"/'
shape_case "a trailing comma" 's/ }$/ },/'
shape_case "an unsafe file name" 's/"url": "woven.tar.gz"/"url": "..\/x"/'

# --- the checker is trusted only through its stamped hash ---------------------------------------

log_info "checker pinning"
EVIL="$WORK/evil"
mkdir -p "$EVIL"
cp "$OFFLINE/install.sh" "$EVIL/install.sh"
cp "$OFFLINE/woven.tar.gz" "$EVIL/woven.tar.gz"
cp "$OFFLINE/woven-bundle.json" "$OFFLINE/woven-bundle.json.minisig2" "$EVIL/"
printf '#!/bin/sh\ntouch "%s"\nexit 0\n' "$WORK/marker" >"$EVIL/gw-verify"
chmod 0755 "$EVIL/gw-verify"
new_prefix evil
run_install "$EVIL/install.sh" woven --from-file "$EVIL/woven.tar.gz" --bundle-manifest "$EVIL/woven-bundle.json" --yes
rc_not0 "an unpinned checker next to the script is not used"
expect_in "the failure lists the fixes" "$OUT" "install minisign 2.0"
expect_in "the failure names the script version" "$OUT" "this script is version $VERSION"
check_not "the unpinned checker never ran" test -e "$WORK/marker"
run_install "$EVIL/install.sh" woven --from-file "$EVIL/woven.tar.gz" --bundle-manifest "$EVIL/woven-bundle.json" --verifier "$EVIL/gw-verify" --yes
rc_not0 "--verifier with the wrong hash is refused"
check_not "the wrong --verifier never ran" test -e "$WORK/marker"
check_not "nothing is installed" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"
run_install "$EVIL/install.sh" woven --from-file "$EVIL/woven.tar.gz" --bundle-manifest "$EVIL/woven-bundle.json" \
    --verifier "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" --yes
rc_is 0 "--verifier with the stamped hash works ($OUT)"

# A stand-in for minisign 2.0 or newer.
printf '#!/bin/sh\nif [ "$1" = -v ]; then echo "minisign 2.0.1"; exit 0; fi\n[ "$1" = -V ] && [ "$(sha256sum "$3" | cut -d" " -f1)" = "$(cat "$5")" ]\n' >"$WORK/minisign"
chmod 0755 "$WORK/minisign"
printf '#!/bin/sh\necho "minisign 0.12"\n' >"$WORK/minisign-old"
chmod 0755 "$WORK/minisign-old"
new_prefix minisign
run_install "$EVIL/install.sh" woven --from-file "$EVIL/woven.tar.gz" --bundle-manifest "$EVIL/woven-bundle.json" --minisign "$WORK/minisign" --yes
rc_is 0 "minisign 2.0 is used when no pinned checker matches ($OUT)"
run_install "$EVIL/install.sh" woven --from-file "$EVIL/woven.tar.gz" --bundle-manifest "$EVIL/woven-bundle.json" --minisign "$WORK/minisign-old" --yes
rc_not0 "minisign older than 2.0 is refused"

# --- the installed package kept for rollbacks (deb and rpm installs) ----------------------------

log_info "install.sh seeds the update helper's package cache"
SEED="$WORK/seed"
mkdir -p "$SEED/root/usr/libexec/gameweaver"
printf '#!/bin/sh\nprintf "%%s\\n" "$*" >"%s"\nexit "${GW_TEST_SEED_RC:-0}"\n' "$SEED/args" \
    >"$SEED/root/usr/libexec/gameweaver/gw-update-helper"
chmod 0755 "$SEED/root/usr/libexec/gameweaver/gw-update-helper"
# Sourced next to the stamped script and checker, so load_manifest verifies for real.
cat >"$OFFLINE/seed-run.sh" <<'RUN'
GW_INSTALL_SOURCE_ONLY=1
. "$(dirname "$0")/install.sh"
detect_target
TMP=$(mkprivate)
trap cleanup EXIT
COMPONENT=woven
if [ "${GW_TEST_SEED_PROOF:-1}" = 1 ]; then
    load_manifest "$(dirname "$0")/woven-bundle.json" "$(dirname "$0")/woven-bundle.json.minisig2"
fi
seed_rollback_package /downloads/woven.deb
RUN
seed_case() { # proof helper-rc
    rm -f "$SEED/args"
    set +e
    OUT="$(GW_INSTALL_ROOT="$SEED/root" TMPDIR="$WORK" GW_TEST_SEED_PROOF="$1" GW_TEST_SEED_RC="$2" sh "$OFFLINE/seed-run.sh" 2>&1)"
    RC=$?
    set -e
}
seed_case 1 0
rc_is 0 "seeding after a verified package install succeeds ($OUT)"
check_text "$(cat "$SEED/args" 2>/dev/null)" \
    "seed-package --component woven --package /downloads/woven.deb --bundle-manifest $OFFLINE/woven-bundle.json --signature $OFFLINE/woven-bundle.json.minisig2" \
    "the helper gets the package and the verified bundle manifest"
seed_case 1 1
rc_is 0 "a failed seed does not fail the install"
expect_in "a failed seed names the command to run" "$OUT" "seed-package --component woven --package <this package> --sums SHA256SUMS"
seed_case 0 0
rc_is 0 "an unchecked package install still succeeds"
check_not "an unchecked package is never handed to the helper" test -e "$SEED/args"
expect_in "an unchecked package install names the command to run" "$OUT" "updates are refused until you run"
check_not "no temporary files are left after seeding" leftover_temp

# --- downloads from the registry, with the network stubbed --------------------------------------

log_info "install.sh registry download"
REG="$WORK/registry"
mkdir -p "$REG"
cp "$WOVEN_TGZ" "$REG/"
(cd "$REG" && sha256sum "gameweaver-woven-$VERSION-$TARGET.tar.gz" >SHA256SUMS)
sign "$REG/SHA256SUMS"
cp "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" "$REG/"

# A script on its own (no tarball directory, no checker next to it), as downloaded by a user,
# with curl replaced by one that serves $NET/<host>/<file name>. A <file name>.fault or all.fault
# file there holds the exit status and HTTP status to answer with instead.
NET="$WORK/net"
FAKE_CURL="$WORK/fake-curl"
mkdir -p "$WORK/woven-lone" "$FAKE_CURL"
cp "$WOVEN_DIR/install.sh" "$WORK/woven-lone/install.sh"
cat >"$FAKE_CURL/curl" <<'CURL'
#!/bin/sh
out='' previous='' url=''
for arg in "$@"; do
    [ "$previous" = --output ] && out=$arg
    previous=$arg
    url=$arg
done
printf '%s\n' "$url" >>"$URLS"
[ -z "${ENVLOG:-}" ] || env >>"$ENVLOG"
rest=${url#https://}
dir=$NET/${rest%%/*}
name=${url##*/}
[ -d "$dir" ] || { printf 000; exit 6; }
fault=$dir/$name.fault
[ -f "$fault" ] || fault=$dir/all.fault
if [ -f "$fault" ]; then
    read -r rc status <"$fault"
    printf 'partial' >"$out"
    printf '%s' "$status"
    exit "$rc"
fi
[ -f "$dir/$name" ] || { printf 404; exit 22; }
cp "$dir/$name" "$out"
printf 200
CURL
chmod 0755 "$FAKE_CURL/curl"

GH=github.invalid
GL=registry.invalid
NAME="gameweaver-woven-$VERSION-$TARGET.tar.gz"
CHECKER="gameweaver-verify-$VERSION-$TARGET"
new_net() { # both hosts carry the release
    rm -rf "$NET"
    mkdir -p "$NET"
    cp -R "$REG" "$NET/$GH"
    cp -R "$REG" "$NET/$GL"
}
fault() { printf '%s\n' "$3" >"$NET/$1/$2.fault"; } # host file|all "exit status"

URLS="$WORK/urls"
registry_case() { # description expected-rc needle [script-dir [args...]]
    local script="${4:-$GITHUB_SCRIPT}"
    new_prefix reg
    rm -f "$URLS"
    touch "$URLS"
    set +e
    OUT="$(PATH="$FAKE_CURL:$PATH" GW_INSTALL_ROOT="$PREFIX" TMPDIR="$WORK" NET="$NET" URLS="$URLS" \
        sh "$script/install.sh" woven --yes "${@:5}" 2>&1)"
    RC=$?
    set -e
    if [[ $RC -eq $2 ]]; then pass; else fail "$1: exit $RC, wanted $2 ($OUT)"; fi
    [[ -z "$3" ]] || expect_in "$1" "$OUT" "$3"
    check_not "$1: no temporary files are left" leftover_temp
}
release_urls() { # base-of-the-release ; the four requests of one host
    local name
    for name in SHA256SUMS SHA256SUMS.minisig2 "$CHECKER" "$NAME"; do
        printf '%s/%s\n' "$1" "$name"
    done
}
urls_are() { # description url...
    local description="$1"
    shift
    check_text "$(cat "$URLS")" "$(printf '%s\n' "$@")" "$description"
}
installed() { check "$1: the binary is installed" test -f "$PREFIX/opt/gameweaver/bin/gw-woven"; }
not_installed() { check_not "$1: nothing is installed" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"; }
GH_RELEASE="$GITHUB_BASE/v$VERSION"
GL_RELEASE="$GW_REGISTRY_BASE/gameweaver/$VERSION"
mapfile -t FROM_GH < <(release_urls "$GH_RELEASE")
mapfile -t FROM_GL < <(release_urls "$GL_RELEASE")

new_net
registry_case "a release downloads from the stamped GitHub base" 0 "from $GH"
urls_are "a good GitHub release never asks GitLab" "${FROM_GH[@]}"
installed "from GitHub"
registry_case "a stamp without a fallback uses the registry" 0 "" "$WORK/woven-lone"
urls_are "a registry base takes the package and version segments" "${FROM_GL[@]}"
registry_case "--registry-base overrides the stamps" 0 "" "$GITHUB_SCRIPT" --registry-base "https://$GL/packages/generic/"
urls_are "--registry-base keeps the registry layout" "${FROM_GL[@]}"
registry_case "--registry-base takes a release download URL" 0 "" "$WORK/woven-lone" --registry-base "$GITHUB_BASE/"
urls_are "--registry-base with a release download URL takes the v<version> segment" "${FROM_GH[@]}"

# No usable answer: every curl status of that kind reaches GitLab and says why.
while IFS='|' read -r answer why; do
    new_net
    fault "$GH" all "$answer"
    registry_case "GitHub answering '$answer' falls back" 0 \
        "no usable answer from $GH (SHA256SUMS: $why); using $GL instead and downloading every release file again from there"
    urls_are "after '$answer' every file comes from GitLab" "$GH_RELEASE/SHA256SUMS" "${FROM_GL[@]}"
    installed "after '$answer'"
done <<'CASES'
5 000|the host name cannot be resolved
6 000|the host name cannot be resolved
7 000|cannot connect
97 000|cannot connect
28 200|timed out
35 000|the TLS connection failed
16 200|the connection broke off
18 200|the connection broke off
52 000|the connection broke off
55 000|the connection broke off
56 200|the connection broke off
92 200|the connection broke off
22 404|HTTP 404
22 429|HTTP 429
22 503|HTTP 503
0 302|HTTP 302
63 502|HTTP 502
CASES

# Refused: the install stops and GitLab is never asked.
while IFS='|' read -r answer why; do
    new_net
    fault "$GH" all "$answer"
    registry_case "GitHub answering '$answer' stops" 1 "refusing SHA256SUMS from $GH: $why; nothing was installed"
    urls_are "after '$answer' GitLab is not asked" "$GH_RELEASE/SHA256SUMS"
    not_installed "after '$answer'"
done <<'CASES'
1 302|the download address is not https
47 302|the download was redirected more than 5 times
60 000|the certificate of the host is not trusted
51 000|the certificate of the host is not trusted
63 200|the download is larger than the expected 1048576 bytes
3 302|curl exit 3
8 000|curl exit 8
23 200|curl exit 23
99 000|curl exit 99
CASES

stops_at_github() { # description needle last-github-request-count
    registry_case "$1" 1 "$2"
    urls_are "$1: GitLab is not asked" "${FROM_GH[@]:0:$3}"
    not_installed "$1"
}
new_net
head -c 16385 /dev/zero >"$NET/$GH/SHA256SUMS.minisig2"
stops_at_github "a signature over the size limit stops" "larger than the expected 16384 bytes" 2
new_net
printf '%s  %s\n' "$(printf 'a%.0s' {1..64})" "$NAME" >"$NET/$GH/SHA256SUMS"
stops_at_github "a bad signature stops" "signature of SHA256SUMS is not valid" 3
new_net
printf '#!/bin/sh\nexit 0\n' >"$NET/$GH/$CHECKER"
stops_at_github "a checker with another hash stops" "does not match the checker stamped into this script" 3
new_net
head -c 4096 /dev/zero >"$NET/$GH/$CHECKER"
stops_at_github "a checker over its stamped size stops" "larger than the expected" 3
new_net
printf 'x' >>"$NET/$GH/$NAME"
stops_at_github "a tampered tarball stops" "hash mismatch" 4

# The fallback is checked like the first host.
new_net
fault "$GH" all "7 000"
printf 'x' >>"$NET/$GL/$NAME"
registry_case "a tampered tarball on GitLab stops" 1 "hash mismatch"
not_installed "a tampered tarball on GitLab"

# A host given up later is left entirely: GitLab's own checksums go with its own archive, here
# another compression of the same files.
new_net
gzip -dc "$REG/$NAME" | gzip -1n >"$NET/$GL/$NAME"
(cd "$NET/$GL" && sha256sum "$NAME" >SHA256SUMS)
sign "$NET/$GL/SHA256SUMS"
fault "$GH" "$NAME" "18 200"
registry_case "an archive that breaks off switches hosts" 0 "($NAME: the connection broke off); using $GL"
urls_are "every file is fetched again from GitLab" "${FROM_GH[@]}" "${FROM_GL[@]}"
installed "after a broken archive"

new_net
rm "$NET/$GH/$CHECKER"
registry_case "a missing checker switches hosts" 0 "($CHECKER: HTTP 404); using $GL"
urls_are "the checker comes from GitLab with the rest" "${FROM_GH[@]:0:3}" "${FROM_GL[@]}"
new_net
rm "$NET/$GH/$CHECKER"
printf '#!/bin/sh\nif [ "$1" = -v ]; then echo "minisign 2.0.1"; exit 0; fi\n[ "$1" = -V ] && [ "$(sha256sum "$3" | cut -d" " -f1)" = "$(cat "$5")" ]\n' >"$FAKE_CURL/minisign"
chmod 0755 "$FAKE_CURL/minisign"
registry_case "with minisign a missing checker does not switch hosts" 0 ""
urls_are "minisign checks GitHub's files" "${FROM_GH[@]}"
rm "$FAKE_CURL/minisign"

new_net
fault "$GH" all "22 404"
fault "$GL" all "7 000"
registry_case "both hosts failing names both" 1 \
    "cannot download the release from $GH (SHA256SUMS: HTTP 404) or from $GL (SHA256SUMS: cannot connect); nothing was installed"
expect_in "both hosts failing points to --from-file" "$OUT" "install with --from-file"
urls_are "each host is asked once" "$GH_RELEASE/SHA256SUMS" "$GL_RELEASE/SHA256SUMS"
not_installed "both hosts failing"
new_net
fault "$GL" all "22 404"
registry_case "a single host failing is named" 1 "cannot download the release from $GL (SHA256SUMS: HTTP 404)" "$WORK/woven-lone"
registry_case "--registry-base has no fallback" 1 "cannot download the release from $GL (SHA256SUMS: HTTP 404)" \
    "$GITHUB_SCRIPT" --registry-base "https://$GL/packages/generic"
urls_are "--registry-base is the only source" "$GL_RELEASE/SHA256SUMS"

# Server mode takes only the checker from a release host, with the same rules.
server_checker() { # ; sets OUT and RC to those of resolve_registry_verifier
    rm -f "$URLS"
    touch "$URLS"
    set +e
    OUT="$(PATH="$FAKE_CURL:$PATH" TMPDIR="$WORK" NET="$NET" URLS="$URLS" GW_INSTALL_SOURCE_ONLY=1 sh -c '
        . "$1"; detect_target; TMP=$(mkprivate); trap cleanup EXIT
        resolve_registry_verifier; [ -n "$VERIFIER" ] && echo resolved' sh "$GITHUB_SCRIPT/install.sh" 2>&1)"
    RC=$?
    set -e
}
new_net
fault "$GH" all "6 000"
server_checker
expect_in "server mode takes the checker from GitLab" "$OUT" "resolved"
expect_in "server mode says which host it uses" "$OUT" "no usable answer from $GH ($CHECKER: the host name cannot be resolved); using $GL instead"
urls_are "server mode asks only for the checker" "$GH_RELEASE/$CHECKER" "$GL_RELEASE/$CHECKER"
new_net
fault "$GH" all "60 000"
server_checker
rc_not0 "server mode stops on an untrusted certificate"
urls_are "server mode does not fall back after a refusal" "$GH_RELEASE/$CHECKER"

# --- server mode against a local TLS listener ---------------------------------------------------

if command -v openssl >/dev/null 2>&1 && command -v curl >/dev/null 2>&1; then
    log_info "install.sh server mode"
    TLS="$WORK/tls"
    mkdir -p "$TLS"
    openssl ecparam -name prime256v1 -genkey -noout -out "$TLS/ca.key" 2>/dev/null
    openssl req -x509 -new -key "$TLS/ca.key" -subj /CN=test-ca -days 2 -out "$TLS/ca.pem" \
        -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign 2>/dev/null
    openssl ecparam -name prime256v1 -genkey -noout -out "$TLS/leaf.key" 2>/dev/null
    openssl req -new -key "$TLS/leaf.key" -subj /CN=localhost -out "$TLS/leaf.csr" 2>/dev/null
    printf 'basicConstraints=CA:FALSE\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n' >"$TLS/leaf.ext"
    openssl x509 -req -in "$TLS/leaf.csr" -CA "$TLS/ca.pem" -CAkey "$TLS/ca.key" -CAcreateserial -days 2 \
        -extfile "$TLS/leaf.ext" -out "$TLS/leaf.pem" 2>/dev/null
    PIN="$(openssl x509 -in "$TLS/ca.pem" -pubkey -noout | openssl pkey -pubin -outform der | sha256sum | cut -d' ' -f1)"
    WRONG_PIN="$(printf 'b%.0s' {1..64})"

    SRV="$WORK/srvroot"
    FILES="$SRV/woven/v1/install/files"
    mkdir -p "$FILES"
    cp "$BUNDLE/woven-bundle.json" "$BUNDLE/woven-bundle.json.minisig2" "$FILES/"
    cp "$WOVEN_TGZ" "$FILES/woven-tarball-$TARGET"
    cp "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" "$FILES/verifier-$TARGET"
    make_manifest "$FILES/woven-bundle.json" woven-bundle "$VERSION" \
        "woven-tarball-$TARGET=woven-tarball-$TARGET" "verifier-$TARGET=verifier-$TARGET"
    sign "$FILES/woven-bundle.json"

    PORT=$((20000 + RANDOM % 20000))
    (cd "$SRV" && exec openssl s_server -accept "$PORT" -cert "$TLS/leaf.pem" -key "$TLS/leaf.key" \
        -cert_chain "$TLS/ca.pem" -tls1_3 -WWW -quiet >/dev/null 2>&1) &
    SERVER_PID=$!
    for _ in $(seq 1 50); do
        if openssl s_client -connect "127.0.0.1:$PORT" </dev/null >/dev/null 2>&1; then break; fi
        sleep 0.1
    done

    ALONE="$WORK/alone"
    mkdir -p "$ALONE"
    cp "$WOVEN_DIR/install.sh" "$ALONE/install.sh"
    TOKEN_VALUE="$(printf 'ab%.0s' {1..32})"
    URL="https://127.0.0.1:$PORT"
    server_case() { # description rc needle args...
        local description="$1" wanted="$2" needle="$3"
        shift 3
        set +e
        OUT="$(GW_INSTALL_ROOT="$PREFIX" TMPDIR="$WORK" GW_ENROLL_TOKEN="$TOKEN_VALUE" GW_TEST_ENROLL_LOG="$WORK/enroll.log" \
            sh "$ALONE/install.sh" woven --server "$URL" "$@" --yes 2>&1)"
        RC=$?
        set -e
        if [[ $RC -eq $wanted ]]; then pass; else fail "$description: exit $RC, wanted $wanted ($OUT)"; fi
        [[ -z "$needle" ]] || expect_in "$description" "$OUT" "$needle"
        if contains "$OUT" "$TOKEN_VALUE"; then fail "$description: the token appears in the output"; else pass; fi
        check_not "$description: no temporary files are left" leftover_temp
    }

    new_prefix pin
    server_case "a wrong pin stops before the token is sent" 1 "the token was not sent" --ca-sha256 "$WRONG_PIN"
    check_not "nothing is installed after a wrong pin" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"

    # No checker next to the script and a server checker that matches: no minisign needed.
    rm -f "$WORK/enroll.log"
    new_prefix server-mode
    server_case "the install from the server works" 0 "Installed and enrolled" --ca-sha256 "$PIN"
    check "the bundle's Woven tarball is installed" test -f "$PREFIX/opt/gameweaver/bin/gw-woven"
    check "enrollment received the token" grep -q "$TOKEN_VALUE" "$WORK/enroll.log"
    check "enrollment received the pin" grep -q -- "--ca-sha256 $PIN" "$WORK/enroll.log"

    new_prefix no-enroll
    server_case "--no-enroll installs without enrolling" 0 "Enroll this host" --ca-sha256 "$PIN" --no-enroll

    # The server serves another release's checker: it is never run and the script stops.
    printf '#!/bin/sh\ntouch "%s"\nexit 0\n' "$WORK/server-marker" >"$FILES/verifier-$TARGET"
    new_prefix other-release
    server_case "a checker of another release is not used" 1 "install minisign 2.0" --ca-sha256 "$PIN"
    check_not "the other release's checker never ran" test -e "$WORK/server-marker"
    expect_in "the stop names both versions" "$OUT" "the server bundle is version $VERSION"
    new_prefix other-release-minisign
    server_case "minisign 2.0 lets another release's script proceed" 0 "Installed and enrolled" --ca-sha256 "$PIN" --minisign "$WORK/minisign"
    cp "$WORK/verifiers/gameweaver-verify-$VERSION-$TARGET" "$FILES/verifier-$TARGET"

    # A manifest with a valid signature over changed content is refused; a swapped artifact too.
    cp "$FILES/woven-tarball-$TARGET" "$WORK/artifact.keep"
    printf 'X' | dd of="$FILES/woven-tarball-$TARGET" bs=1 count=1 conv=notrunc 2>/dev/null
    new_prefix tampered-artifact
    server_case "a tampered artifact is refused" 1 "does not match the signed manifest" --ca-sha256 "$PIN"
    check_not "nothing is installed after a tampered artifact" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"
    cp "$WORK/artifact.keep" "$FILES/woven-tarball-$TARGET"
    cp "$FILES/woven-bundle.json" "$WORK/manifest.keep"
    sed -i 's/"channel": "stable"/"channel": "beta"/' "$FILES/woven-bundle.json"
    new_prefix tampered-manifest
    server_case "a tampered manifest is refused" 1 "signature is not valid" --ca-sha256 "$PIN"
    cp "$WORK/manifest.keep" "$FILES/woven-bundle.json"

    server_case "--server without a port is refused" 1 "must include the port" --ca-sha256 "$PIN" --server https://127.0.0.1

    # --- a release install that enrolls afterward -----------------------------------------------
    log_info "install.sh --enroll"
    ENVLOG="$WORK/child-env"
    PROBE="$WORK/enroll-probe"
    enroll_case() { # description rc needle token args... ; a release install from the stubbed hosts
        local description="$1" wanted="$2" needle="$3" token="$4"
        shift 4
        new_prefix enroll
        new_net
        rm -f "$URLS" "$ENVLOG" "$PROBE" "$WORK/enroll.log"
        touch "$URLS"
        set +e
        OUT="$(PATH="$FAKE_CURL:$PATH" GW_INSTALL_ROOT="$PREFIX" TMPDIR="$WORK" NET="$NET" URLS="$URLS" ENVLOG="$ENVLOG" \
            GW_ENROLL_TOKEN="$token" GW_TEST_ENROLL_LOG="$WORK/enroll.log" GW_TEST_PROBE="$PROBE" \
            $NO_TTY sh "$GITHUB_SCRIPT/install.sh" woven --yes "$@" 2>&1 </dev/null)"
        RC=$?
        set -e
        if [[ $RC -eq $wanted ]]; then pass; else fail "$description: exit $RC, wanted $wanted ($OUT)"; fi
        [[ -z "$needle" ]] || expect_in "$description" "$OUT" "$needle"
        if contains "$OUT" "$TOKEN_VALUE"; then fail "$description: the token appears in the output"; else pass; fi
        check_not "$description: no temporary files are left" leftover_temp
    }
    untouched() { # description ; nothing was downloaded, installed or enrolled
        check_text "$(cat "$URLS")" "" "$1: nothing is downloaded"
        check_not "$1: nothing is installed" test -e "$PREFIX/opt"
        check_not "$1: nothing is enrolled" test -e "$WORK/enroll.log"
    }
    NO_TTY=""

    enroll_case "a release install enrolls" 0 "Installed and enrolled" "$TOKEN_VALUE" --enroll "$URL" --ca-sha256 "$PIN"
    urls_are "--enroll keeps the release download" "${FROM_GH[@]}"
    check_text "$(cat "$WORK/enroll.log" 2>/dev/null)" \
        "$TOKEN_VALUE"$'\n'"enroll --server $URL --ca-sha256 $PIN --token-file -" "enrollment gets the token on standard input"
    check "the process list was read during enrollment" grep -a -q -- "--token-file" "$PROBE"
    check_not "the token is in no process argument and not in the environment of gw-woven" grep -a -q "$TOKEN_VALUE" "$PROBE"
    check "the environment of the downloads was recorded" test -s "$ENVLOG"
    check_not "the downloads do not inherit the token" grep -q "$TOKEN_VALUE" "$ENVLOG"
    TOKEN=inherited enroll_case "an inherited TOKEN variable is not exported" 0 "" "$TOKEN_VALUE" --enroll "$URL" --ca-sha256 "$PIN"
    check_not "the downloads do not inherit the token through TOKEN" grep -q "$TOKEN_VALUE" "$ENVLOG"

    enroll_case "--enroll with --server is refused" 1 "--enroll and --server cannot be used together" "$TOKEN_VALUE" \
        --enroll "$URL" --server "$URL" --ca-sha256 "$PIN"
    untouched "--enroll with --server"
    enroll_case "--enroll without the pin is refused" 1 "--enroll needs --ca-sha256" "$TOKEN_VALUE" --enroll "$URL"
    untouched "--enroll without the pin"
    enroll_case "--enroll with --no-enroll is refused" 1 "--enroll and --no-enroll cannot be used together" "$TOKEN_VALUE" \
        --enroll "$URL" --ca-sha256 "$PIN" --no-enroll
    untouched "--enroll with --no-enroll"
    enroll_case "--enroll without a port is refused" 1 "--enroll must include the port" "$TOKEN_VALUE" \
        --enroll https://127.0.0.1 --ca-sha256 "$PIN"
    untouched "--enroll without a port"
    enroll_case "a wrong pin stops --enroll" 1 "the token was not sent" "$TOKEN_VALUE" --enroll "$URL" --ca-sha256 "$WRONG_PIN"
    untouched "a wrong pin"
    enroll_case "a malformed token stops --enroll" 1 "the token must be 64 hex characters" nope --enroll "$URL" --ca-sha256 "$PIN"
    untouched "a malformed token"
    if command -v setsid >/dev/null 2>&1; then
        NO_TTY="setsid -w"
        enroll_case "--enroll without a terminal or token stops" 1 "no terminal for the token prompt; set GW_ENROLL_TOKEN" "" \
            --enroll "$URL" --ca-sha256 "$PIN"
        untouched "no terminal"
        NO_TTY=""
    else
        log_skip "the missing terminal case needs setsid"
    fi

    GW_TEST_ENROLL_RC=1 enroll_case "a failed enrollment says how to retry it" 1 \
        "Retry only the enrollment with: sudo $WORK/root-enroll/opt/gameweaver/bin/gw-woven enroll --server $URL --ca-sha256 $PIN (" \
        "$TOKEN_VALUE" --enroll "$URL" --ca-sha256 "$PIN"
    installed "after a failed enrollment"

    # The hidden prompt on a real terminal; the token is typed once the prompt shows.
    if script --version 2>/dev/null | grep -q util-linux; then
        new_prefix prompt
        new_net
        rm -f "$WORK/enroll.log" "$WORK/keys" "$WORK/session"
        mkfifo "$WORK/keys"
        PATH="$FAKE_CURL:$PATH" GW_INSTALL_ROOT="$PREFIX" TMPDIR="$WORK" NET="$NET" URLS="$URLS" \
            GW_TEST_ENROLL_LOG="$WORK/enroll.log" timeout 60 script -q -e -f -c \
            "sh '$GITHUB_SCRIPT/install.sh' woven --yes --enroll $URL --ca-sha256 $PIN; stty -a" /dev/null \
            <"$WORK/keys" >"$WORK/session" 2>&1 &
        SESSION_PID=$!
        exec 3>"$WORK/keys"
        for _ in $(seq 1 300); do
            if grep -q "Enrollment token (hidden): " "$WORK/session"; then break; fi
            sleep 0.1
        done
        printf '%s\n' "$TOKEN_VALUE" >&3
        set +e
        wait "$SESSION_PID"
        RC=$?
        set -e
        exec 3>&-
        OUT="$(cat "$WORK/session")"
        rc_is 0 "the prompted enrollment succeeds"
        expect_in "the prompted enrollment reports success" "$OUT" "Installed and enrolled"
        check "the typed token reaches enrollment" grep -q "$TOKEN_VALUE" "$WORK/enroll.log"
        check_not "the typed token is not shown" grep -q "$TOKEN_VALUE" "$WORK/session"
        check "echo is on again afterward" grep -q -E '(^| )echo( |$)' "$WORK/session"
    else
        log_skip "the prompt case needs script from util-linux"
    fi

    # The real download function against canned responses; -HTTP sends each file as it is.
    log_info "install.sh download redirects"
    HOPS="$WORK/redirects"
    mkdir -p "$HOPS/woven/v1/install/files"
    REDIRECT_PORT=$((PORT + 1))
    REDIRECT_URL="https://127.0.0.1:$REDIRECT_PORT"
    redirect_to() { # file location
        printf 'HTTP/1.0 302 Found\r\nLocation: %s\r\n\r\n' "$2" >"$HOPS/$1"
    }
    printf 'HTTP/1.0 200 OK\r\n\r\npayload' >"$HOPS/ok"
    redirect_to hop-1 "$REDIRECT_URL/ok"
    for n in 2 3 4 5 6; do redirect_to "hop-$n" "$REDIRECT_URL/hop-$((n - 1))"; done
    redirect_to to-http "http://127.0.0.1:$REDIRECT_PORT/ok"
    redirect_to woven/v1/install/files/moved "$REDIRECT_URL/ok"
    (cd "$HOPS" && exec openssl s_server -accept "$REDIRECT_PORT" -cert "$TLS/leaf.pem" -key "$TLS/leaf.key" \
        -cert_chain "$TLS/ca.pem" -tls1_3 -HTTP -quiet >/dev/null 2>&1) &
    REDIRECT_PID=$!
    for _ in $(seq 1 50); do
        if openssl s_client -connect "127.0.0.1:$REDIRECT_PORT" </dev/null >/dev/null 2>&1; then break; fi
        sleep 0.1
    done
    fetch_case() { # path ; sets OUT and RC to those of fetch_public
        rm -f "$WORK/fetched"
        set +e
        OUT="$(CURL_CA_BUNDLE="$TLS/ca.pem" GW_INSTALL_SOURCE_ONLY=1 sh -c '. "$1"; fetch_public "$2" "$3" 1024' \
            sh "$ALONE/install.sh" "$REDIRECT_URL/$1" "$WORK/fetched" 2>&1)"
        RC=$?
        set -e
    }
    fetch_case hop-1
    rc_is 0 "a redirect is followed"
    check_text "$(cat "$WORK/fetched" 2>/dev/null)" payload "the redirect target is downloaded"
    fetch_case hop-5
    rc_is 0 "five redirects are followed"
    fetch_case hop-6
    rc_is 47 "a sixth redirect is refused"
    fetch_case to-http
    rc_is 1 "a redirect to http is refused"
    check_not "nothing is downloaded from an http target" test -s "$WORK/fetched"

    # What the real curl reports for each kind of answer.
    release_dir="$HOPS/gameweaver/$VERSION"
    mkdir -p "$release_dir"
    printf 'HTTP/1.0 200 OK\r\n\r\npayload' >"$release_dir/ok"
    printf 'HTTP/1.0 404 Not Found\r\n\r\nno' >"$release_dir/missing"
    { printf 'HTTP/1.0 503 Unavailable\r\nContent-Length: 4000\r\n\r\n'; head -c 4000 /dev/zero; } >"$release_dir/big-error"
    printf 'HTTP/1.0 200 OK\r\nContent-Length: 100\r\n\r\nshort' >"$release_dir/cut-off"
    printf 'HTTP/1.0 200 OK\r\nContent-Length: 4000\r\n\r\nshort' >"$release_dir/declared-big"
    { printf 'HTTP/1.0 200 OK\r\n\r\n'; head -c 4000 /dev/zero; } >"$release_dir/sent-big"
    printf 'HTTP/1.0 302 Found\r\nLocation: http://127.0.0.1:%s/ok\r\n\r\n' "$REDIRECT_PORT" >"$release_dir/to-http"
    printf 'HTTP/1.0 302 Found\r\nLocation: %s/hop-5\r\n\r\n' "$REDIRECT_URL" >"$release_dir/six-hops"
    release_case() { # base name ca-bundle ; sets OUT and RC to those of fetch_release_file
        set +e
        OUT="$(CURL_CA_BUNDLE="$3" GW_INSTALL_SOURCE_ONLY=1 sh -c '. "$1"; rc=0
            fetch_release_file "$2" "$3" "$4" "$5" 1024 || rc=$?
            printf "\n%s" "$FAILED_WHY"; exit "$rc"' sh "$ALONE/install.sh" "$1" "$VERSION" "$2" "$WORK/release-file" 2>&1)"
        RC=$?
        set -e
    }
    release_case "$REDIRECT_URL" ok "$TLS/ca.pem"
    rc_is 0 "a release file is downloaded"
    for case in "missing|HTTP 404" "big-error|HTTP 503" "cut-off|the connection broke off"; do
        release_case "$REDIRECT_URL" "${case%|*}" "$TLS/ca.pem"
        rc_is 1 "${case%|*} is no usable answer"
        expect_in "${case%|*} says why" "$OUT" "${case%|*}: ${case#*|}"
        check_not "${case%|*} leaves no file" test -e "$WORK/release-file"
    done
    release_case "https://127.0.0.1:1" ok "$TLS/ca.pem"
    expect_in "a closed port is no usable answer" "$OUT" "ok: cannot connect"
    release_case "https://no-such-host.invalid" ok "$TLS/ca.pem"
    expect_in "an unknown host is no usable answer" "$OUT" "ok: the host name cannot be resolved"
    for case in "declared-big|larger than the expected 1024 bytes" "sent-big|larger than the expected 1024 bytes" \
        "to-http|the download address is not https" "six-hops|redirected more than 5 times"; do
        release_case "$REDIRECT_URL" "${case%|*}" "$TLS/ca.pem"
        rc_is 1 "${case%|*} stops"
        expect_in "${case%|*} is refused" "$OUT" "refusing ${case%|*} from 127.0.0.1:$REDIRECT_PORT: "
        expect_in "${case%|*} says why" "$OUT" "${case#*|}"
    done
    release_case "$REDIRECT_URL" ok ""
    expect_in "an untrusted certificate is refused" "$OUT" "the certificate of the host is not trusted"

    # The pinned download of server mode takes a redirect as a failure.
    set +e
    OUT="$(GW_INSTALL_SOURCE_ONLY=1 sh -c '. "$1"; TMP=$2; CA_FILE=$3; HDR_FILE=$2/auth.hdr; SERVER_URL=$4
        : >"$HDR_FILE"; server_fetch moved "$2/moved" 1024' \
        sh "$ALONE/install.sh" "$HOPS" "$TLS/ca.pem" "$REDIRECT_URL" 2>&1)"
    RC=$?
    set -e
    rc_not0 "the pinned download refuses a redirect"
    expect_in "the refusal names the status" "$OUT" "answered 302"
elif [[ "${GW_REQUIRE_TLS_CASES:-0}" == 1 ]]; then
    fail "the server mode cases need openssl and curl, and GW_REQUIRE_TLS_CASES=1 forbids skipping them"
else
    log_skip "server mode cases need openssl and curl"
fi

printf '\n%d passed, %d failed\n' "$PASSED" "$FAILED"
[[ "$FAILED" -eq 0 ]]
