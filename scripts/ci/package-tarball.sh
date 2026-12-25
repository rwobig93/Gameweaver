#!/usr/bin/env bash
# Builds the Linux tarball of one component for one target: the binaries from an existing build,
# units, polkit rules, example config, the stamped install script, uninstall.sh and the
# signature checker (gw-verify) of that target.
#
# Usage: scripts/ci/package-tarball.sh <server|woven> <target> <version> --verifier-dir <dir>
#                                       [--woven-bundle <dir>] [--out-dir <dir>] [--bin-dir <dir>]
#   target          x86_64-unknown-linux-musl | aarch64-unknown-linux-musl
#   --verifier-dir  holds gameweaver-verify-<version>-<target> for both Linux targets
#   --woven-bundle  required for server: the dir with woven-bundle.json (and its .minisig2),
#                   copied to share/woven-bundle/
#   --out-dir       default dist
#   --bin-dir       default target/<target>/release
#
# Env:
#   GW_REGISTRY_PACKAGE     generic registry package stamped into install.sh (gameweaver,
#                           gameweaver-dev or gameweaver-dryrun); default gameweaver
#   GW_REGISTRY_BASE        generic registry base URL stamped into install.sh; default
#                           $CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic, empty when unset
#   GW_DOWNLOAD_BASE        GitHub release download URL (ends in /releases/download); when set
#                           and the package is gameweaver, it is stamped into install.sh as the
#                           download address and the registry base as the fallback
#   GW_KEY_CURRENT_FILE     public key stamped as the current key; default keys/release-signing.pub
#   GW_KEY_NEXT_FILE        public key stamped as the next key; default keys/release-signing-next.pub
#   REQUIRE_SIGNED_BUNDLE   1 refuses a bundle dir without woven-bundle.json.minisig2
#   GW_THIRD_PARTY_LICENSES licence inventory shipped as THIRD_PARTY_LICENSES.md; default
#                           dist/THIRD_PARTY_LICENSES.md (scripts/ci/licenses.sh)
#   SOURCE_DATE_EPOCH       timestamp of every file; default the HEAD commit time
#
# The x86_64 and aarch64 tarballs of a release carry byte-identical install.sh files, because the
# stamp holds the checker hashes of both targets.
# Exit: 0 tarball written; 1 bad usage, missing input or failed check.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

cd "$GW_ROOT" || exit 1

usage() {
    die "usage: scripts/ci/package-tarball.sh <server|woven> <target> <version> --verifier-dir <dir> [--woven-bundle <dir>] [--out-dir <dir>] [--bin-dir <dir>]"
}

[[ $# -ge 3 ]] || usage
readonly COMPONENT="$1" TARGET="$2" VERSION="$3"
shift 3

VERIFIER_DIR=""
BUNDLE_DIR=""
OUT_DIR="dist"
BIN_DIR=""
while [[ $# -gt 0 ]]; do
    [[ $# -ge 2 ]] || usage
    case "$1" in
        --verifier-dir) VERIFIER_DIR="$2" ;;
        --woven-bundle) BUNDLE_DIR="$2" ;;
        --out-dir) OUT_DIR="$2" ;;
        --bin-dir) BIN_DIR="$2" ;;
        *) usage ;;
    esac
    shift 2
done

case "$COMPONENT" in server | woven) ;; *) usage ;; esac
case "$TARGET" in x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) ;; *) usage ;; esac
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || die "invalid version: $VERSION"
[[ -n "$VERIFIER_DIR" && -d "$VERIFIER_DIR" ]] || die "--verifier-dir must name an existing directory"
BIN_DIR="${BIN_DIR:-target/$TARGET/release}"
[[ -d "$BIN_DIR" ]] || die "no build output at $BIN_DIR"

PACKAGE="${GW_REGISTRY_PACKAGE:-gameweaver}"
[[ "$PACKAGE" =~ ^gameweaver(-dev|-dryrun)?$ ]] || die "GW_REGISTRY_PACKAGE must be gameweaver, gameweaver-dev or gameweaver-dryrun"
REGISTRY="${GW_REGISTRY_BASE:-}"
if [[ -z "$REGISTRY" && -n "${CI_API_V4_URL:-}" && -n "${CI_PROJECT_ID:-}" ]]; then
    REGISTRY="$CI_API_V4_URL/projects/$CI_PROJECT_ID/packages/generic"
fi
[[ -z "$REGISTRY" || "$REGISTRY" =~ ^https://[A-Za-z0-9.:/_~-]+$ ]] || die "GW_REGISTRY_BASE must be an https URL without credentials"
REGISTRY="${REGISTRY%/}"
# Snapshot and dry-run files are never published there, so only release packages take it.
FALLBACK=""
if [[ -n "${GW_DOWNLOAD_BASE:-}" && "$PACKAGE" == gameweaver ]]; then
    FALLBACK="$REGISTRY"
    [[ "$FALLBACK" != */releases/download ]] ||
        die "GW_REGISTRY_BASE is the fallback of GW_DOWNLOAD_BASE and must be a generic registry, not a release download URL"
    REGISTRY="${GW_DOWNLOAD_BASE%/}"
    [[ "$REGISTRY" =~ ^https://[A-Za-z0-9.:/_~-]+/releases/download$ ]] ||
        die "GW_DOWNLOAD_BASE must be an https URL without credentials that ends in /releases/download"
fi

# First line of a minisign public key file that is not the comment.
key_line() {
    local line
    line="$(grep -v -e '^untrusted comment:' -e '^[[:space:]]*$' "$1" | head -n 1 | tr -d '\r')"
    [[ "$line" =~ ^[A-Za-z0-9+/=]+$ ]] || die "$1 does not hold a minisign public key"
    printf '%s' "$line"
}

KEY_CURRENT="$(key_line "${GW_KEY_CURRENT_FILE:-keys/release-signing.pub}")"
KEY_NEXT="$(key_line "${GW_KEY_NEXT_FILE:-keys/release-signing-next.pub}")"

verifier_file() {
    local file="$VERIFIER_DIR/gameweaver-verify-$VERSION-$1"
    [[ -f "$file" ]] || die "missing checker $file"
    printf '%s' "$file"
}

for file in "$BIN_DIR/gw-$COMPONENT" "$BIN_DIR/gw-update-helper"; do
    [[ -f "$file" ]] || die "missing build output $file"
done
if [[ "$COMPONENT" == woven ]]; then
    [[ -f "$BIN_DIR/gw-shim" ]] || die "missing build output $BIN_DIR/gw-shim"
fi

if [[ "$COMPONENT" == server ]]; then
    [[ -n "$BUNDLE_DIR" ]] || die "the server tarball needs --woven-bundle"
    [[ -f "$BUNDLE_DIR/woven-bundle.json" ]] || die "$BUNDLE_DIR has no woven-bundle.json"
    if [[ "${REQUIRE_SIGNED_BUNDLE:-0}" == 1 && ! -f "$BUNDLE_DIR/woven-bundle.json.minisig2" ]]; then
        die "REQUIRE_SIGNED_BUNDLE=1 but $BUNDLE_DIR has no woven-bundle.json.minisig2"
    fi
    while IFS= read -r name; do
        [[ -f "$BUNDLE_DIR/$name" ]] || die "the bundle manifest lists $name, which is not in $BUNDLE_DIR"
    done < <(sed -n 's/^.*"url": "\([A-Za-z0-9._+-]*\)".*$/\1/p' "$BUNDLE_DIR/woven-bundle.json")
elif [[ -n "$BUNDLE_DIR" ]]; then
    die "--woven-bundle is for the server tarball only"
fi

EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || true)}"
[[ "$EPOCH" =~ ^[0-9]+$ ]] || die "set SOURCE_DATE_EPOCH (no git history to take it from)"

NAME="gameweaver-$COMPONENT-$VERSION-$TARGET"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ROOT="$WORK/$NAME"
mkdir -p "$ROOT"/{bin,libexec,systemd,polkit,config}

install -m 0755 "$BIN_DIR/gw-$COMPONENT" "$ROOT/bin/gw-$COMPONENT"
install -m 0755 "$BIN_DIR/gw-update-helper" "$ROOT/libexec/gw-update-helper"
install -m 0755 "$(verifier_file "$TARGET")" "$ROOT/gw-verify"
install -m 0755 packaging/linux/uninstall.sh "$ROOT/uninstall.sh"
install -m 0644 LICENSE "$ROOT/LICENSE"
install -m 0644 "$(third_party_licenses)" "$ROOT/THIRD_PARTY_LICENSES.md"
install -m 0644 "packaging/systemd/gameweaver-$COMPONENT.service" "$ROOT/systemd/"
install -m 0644 packaging/systemd/gameweaver-update@.service "$ROOT/systemd/"
install -m 0644 "packaging/linux/polkit/60-gameweaver-update-$COMPONENT.rules" "$ROOT/polkit/"
if [[ "$COMPONENT" == woven ]]; then
    install -m 0755 "$BIN_DIR/gw-shim" "$ROOT/libexec/gw-shim"
    install -m 0644 packaging/systemd/gw-game@.service packaging/systemd/gw-steam.socket \
        packaging/systemd/gw-steam@.service "$ROOT/systemd/"
    install -m 0644 packaging/linux/polkit/50-gameweaver-woven.rules "$ROOT/polkit/"
    install -D -m 0644 packaging/linux/tmpfiles.d/gameweaver-steam.conf "$ROOT/tmpfiles.d/gameweaver-steam.conf"
    install -m 0644 crates/gw-woven/config/woven.example.toml "$ROOT/config/"
else
    install -m 0644 crates/gw-server/config/server.example.toml "$ROOT/config/"
    mkdir -p "$ROOT/share"
    cp -R "$BUNDLE_DIR" "$ROOT/share/woven-bundle"
fi

cat >"$ROOT/README.txt" <<TXT
Gameweaver $COMPONENT $VERSION ($TARGET)

Install (as root):   sh install.sh $COMPONENT
Uninstall:           sh uninstall.sh $COMPONENT   (add --purge to delete data and accounts)

install.sh checks nothing about this directory; verify the tarball against the release's signed
SHA256SUMS first, or let install.sh download the release itself. gw-verify is used only while
installing and is never installed.

Documentation: docs/user/install-server-linux.md and docs/user/install-woven.md in the repository.
TXT

# Stamp install.sh: version, registry, keys and the checker hashes of both Linux targets.
stamp_value() { # marker value
    local marker="$1" value="$2" tmp="$ROOT/install.sh.stamp"
    sed "/ # stamp:$marker\$/ s|'@[A-Z0-9_]*@'|'$value'|" "$ROOT/install.sh" >"$tmp"
    mv "$tmp" "$ROOT/install.sh"
}
install -m 0755 packaging/linux/install.sh "$ROOT/install.sh"
stamp_value version "$VERSION"
stamp_value package "$PACKAGE"
stamp_value registry "$REGISTRY"
stamp_value fallback "$FALLBACK"
stamp_value key-current "$KEY_CURRENT"
stamp_value key-next "$KEY_NEXT"
for arch in x86_64 aarch64; do
    verifier="$(verifier_file "$arch-unknown-linux-musl")"
    sha="$(sha256sum "$verifier" | cut -d' ' -f1)"
    size="$(wc -c <"$verifier" | tr -d ' ')"
    stamp_value "verifier-$arch-sha" "$sha"
    stamp_value "verifier-$arch-size" "$size"
done
if grep -q "'@GW_" "$ROOT/install.sh"; then
    die "install.sh still has an unstamped value"
fi
chmod 0755 "$ROOT/install.sh"

find "$ROOT" -type d -exec chmod 0755 {} +
find "$ROOT" -type f ! -perm -u+x -exec chmod 0644 {} +
find "$ROOT" -type f -perm -u+x -exec chmod 0755 {} +

mkdir -p "$OUT_DIR"
OUT="$OUT_DIR/$NAME.tar.gz"
tar --sort=name --format=gnu --owner=0 --group=0 --numeric-owner \
    --mtime="@$EPOCH" -C "$WORK" -cf - "$NAME" | gzip -9n >"$OUT"
log_ok "$OUT ($(wc -c <"$OUT" | tr -d ' ') bytes, sha256 $(sha256sum "$OUT" | cut -d' ' -f1))"
