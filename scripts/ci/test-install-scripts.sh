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
make_bin gw-woven 'if [ "$1" = enroll ]; then cat >"$GW_TEST_ENROLL_LOG"; echo "$*" >>"$GW_TEST_ENROLL_LOG"; fi'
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
export GW_REGISTRY_PACKAGE=gameweaver GW_REGISTRY_BASE=https://registry.invalid/packages/generic
unset GW_DOWNLOAD_BASE
printf 'stand-in third-party licence inventory\n' >"$WORK/THIRD_PARTY_LICENSES.md"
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
check "the server tarball carries the licence inventory" bash -c \
    "tar -xzOf '$SERVER_TGZ' gameweaver-server-$VERSION-$TARGET/THIRD_PARTY_LICENSES.md | cmp -s - '$GW_THIRD_PARTY_LICENSES'"
check "the woven tarball carries the licence inventory unchanged" cmp "$WOVEN_DIR/THIRD_PARTY_LICENSES.md" "$GW_THIRD_PARTY_LICENSES"
check_not "a tarball without the licence inventory is refused" env GW_THIRD_PARTY_LICENSES="$WORK/missing.md" \
    bash "$PACKAGE" woven "$TARGET" "$VERSION" --verifier-dir "$WORK/verifiers" --bin-dir "$BIN" --out-dir "$WORK/dist-nolic"

# --- the stamped download address ---------------------------------------------------------------

GITHUB_BASE=https://github.invalid/owner/repo/releases/download
stamped_registry() { # package download-base ; sets STAMPED, RC and OUT
    rm -rf "$WORK/dist-gh" "$WORK/unpack-gh"
    mkdir -p "$WORK/dist-gh" "$WORK/unpack-gh"
    set +e
    OUT="$(GW_REGISTRY_PACKAGE="$1" GW_DOWNLOAD_BASE="$2" build_tarball woven "$WORK/dist-gh" 2>&1)"
    RC=$?
    set -e
    STAMPED=""
    [[ $RC -eq 0 ]] || return 0
    tar -xzf "$WORK/dist-gh/gameweaver-woven-$VERSION-$TARGET.tar.gz" -C "$WORK/unpack-gh"
    STAMPED="$(sed -n "s/^GW_STAMP_REGISTRY='\([^']*\)'.*/\1/p" "$WORK/unpack-gh/gameweaver-woven-$VERSION-$TARGET/install.sh")"
}
stamped_registry gameweaver-dev "$GITHUB_BASE"
check_text "$STAMPED" "$GW_REGISTRY_BASE" "a snapshot package keeps the registry"
stamped_registry gameweaver "http://github.invalid/owner/repo/releases/download"
rc_not0 "an http download base is refused"
stamped_registry gameweaver "https://github.invalid/owner/repo/releases"
rc_not0 "a download base that is not a release download URL is refused"
stamped_registry gameweaver "$GITHUB_BASE/"
check_text "$STAMPED" "$GITHUB_BASE" "a release package is stamped with the download base"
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
# with the download function replaced by a copy from a local directory.
mkdir -p "$WORK/woven-lone"
cp "$WOVEN_DIR/install.sh" "$WORK/woven-lone/install.sh"
cat >"$WORK/woven-lone/run.sh" <<'RUN'
GW_INSTALL_SOURCE_ONLY=1
. "$(dirname "$0")/install.sh"
fetch_public() { printf '%s\n' "$1" >>"$URLS"; cp "$REG/${1##*/}" "$2" || return 1; }
main woven --yes "$@"
RUN
cp "$WORK/woven-lone/run.sh" "$GITHUB_SCRIPT/run.sh"
URLS="$WORK/urls"
registry_case() { # description registry-dir expected-rc needle [script-dir [args...]]
    local script="${5:-$WORK/woven-lone}"
    new_prefix reg
    rm -f "$URLS"
    set +e
    OUT="$(GW_INSTALL_ROOT="$PREFIX" TMPDIR="$WORK" REG="$2" URLS="$URLS" sh "$script/run.sh" "${@:6}" 2>&1)"
    RC=$?
    set -e
    if [[ $RC -eq $3 ]]; then pass; else fail "$1: exit $RC, wanted $3 ($OUT)"; fi
    [[ -z "$4" ]] || expect_in "$1" "$OUT" "$4"
}
registry_case "a good release installs" "$REG" 0 ""
check "the registry install lays out the binary" test -f "$PREFIX/opt/gameweaver/bin/gw-woven"
urls_are() { # base-of-the-release description
    local name wanted=""
    for name in SHA256SUMS SHA256SUMS.minisig2 "gameweaver-verify-$VERSION-$TARGET" "gameweaver-woven-$VERSION-$TARGET.tar.gz"; do
        wanted+="$1/$name"$'\n'
    done
    check_text "$(cat "$URLS")" "${wanted%$'\n'}" "$2"
}
urls_are "$GW_REGISTRY_BASE/gameweaver/$VERSION" "a registry base takes the package and version segments"
registry_case "a release downloads from the stamped GitHub base" "$REG" 0 "" "$GITHUB_SCRIPT"
urls_are "$GITHUB_BASE/v$VERSION" "a release download base takes the v<version> segment"
registry_case "--registry-base overrides a GitHub stamp" "$REG" 0 "" "$GITHUB_SCRIPT" --registry-base https://mirror.invalid/generic/
urls_are "https://mirror.invalid/generic/gameweaver/$VERSION" "--registry-base keeps the registry layout"
registry_case "--registry-base takes a release download URL" "$REG" 0 "" "$WORK/woven-lone" --registry-base "$GITHUB_BASE/"
urls_are "$GITHUB_BASE/v$VERSION" "--registry-base with a release download URL takes the v<version> segment"

BAD_REG="$WORK/registry-bad-tar"
cp -R "$REG" "$BAD_REG"
printf 'x' >>"$BAD_REG/gameweaver-woven-$VERSION-$TARGET.tar.gz"
registry_case "a tampered tarball stops" "$BAD_REG" 1 "hash mismatch"
check_not "nothing is installed after a hash mismatch" test -e "$PREFIX/opt/gameweaver/bin/gw-woven"

BAD_SUMS="$WORK/registry-bad-sums"
cp -R "$REG" "$BAD_SUMS"
printf '%s  %s\n' "$(printf 'a%.0s' {1..64})" "gameweaver-woven-$VERSION-$TARGET.tar.gz" >"$BAD_SUMS/SHA256SUMS"
registry_case "a tampered SHA256SUMS stops" "$BAD_SUMS" 1 "signature of SHA256SUMS is not valid"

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
