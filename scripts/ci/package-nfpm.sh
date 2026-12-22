#!/usr/bin/env bash
# Builds the .deb and .rpm of one component for one architecture with nfpm: the binaries from an
# existing build, the units (their ExecStart paths moved to /usr/bin and /usr/libexec/gameweaver),
# the polkit rules, the example config and the maintainer scripts. deb packages are not signed;
# integrity comes from SHA256SUMS and its .minisig2 (repository signing is a later option). rpm
# packages are GPG-signed when GW_RPM_SIGNING_KEY is set (release pipelines) and every rpm ships
# the public key, which its %post imports so the update helper's rpm -U checks signatures.
#
# Usage: scripts/ci/package-nfpm.sh <server|woven|update-helper> <x86_64|aarch64> <version>
#                                   [--woven-bundle <dir>] [--out-dir <dir>] [--bin-dir <dir>]
#                                   [--format deb|rpm|both]
#   --woven-bundle  required for server: the dir with woven-bundle.json (and its .minisig2),
#                   installed to /usr/share/gameweaver/woven-bundle/
#   --out-dir       default dist
#   --bin-dir       default target/<arch>-unknown-linux-musl/release; holds gw-server, gw-woven
#                   and gw-shim or gw-update-helper
#   --format        default both
#
# Output: <out-dir>/gameweaver-<component>-<version>-<arch>.<deb|rpm> where <arch> is amd64 or
# arm64 for deb and x86_64 or aarch64 for rpm. The version inside the package maps a pre-release
# suffix to "~" (1.3.0-rc.1 becomes 1.3.0~rc.1), which sorts before 1.3.0 in both formats and which
# the update helper maps back to semver. Build the update-helper and woven packages before the
# server package: they are inputs of its bundle.
#
# Env:
#   GW_MAINTAINER   package maintainer; default a placeholder address
#   GW_HOMEPAGE     project URL (CI_PROJECT_URL in the pipeline); omitted when unset
#   REQUIRE_SIGNED_BUNDLE   1 refuses a bundle dir without woven-bundle.json.minisig2
#   GW_THIRD_PARTY_LICENSES licence inventory installed as /usr/share/doc/<package>/THIRD_PARTY_LICENSES.md;
#                           default dist/THIRD_PARTY_LICENSES.md (scripts/ci/licenses.sh)
#   SOURCE_DATE_EPOCH       timestamp of every file; default the HEAD commit time
#   GW_RPM_SIGNING_KEY      base64 of the ASCII-armoured private GPG key that signs the rpm; unset
#                           builds unsigned rpm packages (develop snapshots)
#   GW_RPM_SIGNING_PASSPHRASE   passphrase of that key, handed to nfpm through its environment only
#   REQUIRE_SIGNED_RPM      1 refuses to build an rpm without GW_RPM_SIGNING_KEY
#   GW_RPM_PUBLIC_KEY_FILE  public key shipped in the rpm and imported by %post; default
#                           keys/rpm-signing.asc (tests pass a throwaway key)
# The private key is decoded into a private mktemp directory (0700, file 0600) that a trap
# removes, is never printed and never reaches the output directory.
#
# Exit: 0 packages written; 1 bad usage, missing input or failed check.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

cd "$GW_ROOT" || exit 1

usage() {
    die "usage: scripts/ci/package-nfpm.sh <server|woven|update-helper> <x86_64|aarch64> <version> [--woven-bundle <dir>] [--out-dir <dir>] [--bin-dir <dir>] [--format deb|rpm|both]"
}

[[ $# -ge 3 ]] || usage
readonly COMPONENT="$1" ARCH="$2" VERSION="$3"
shift 3

BUNDLE_DIR=""
OUT_DIR="dist"
BIN_DIR=""
FORMAT="both"
while [[ $# -gt 0 ]]; do
    [[ $# -ge 2 ]] || usage
    case "$1" in
        --woven-bundle) BUNDLE_DIR="$2" ;;
        --out-dir) OUT_DIR="$2" ;;
        --bin-dir) BIN_DIR="$2" ;;
        --format) FORMAT="$2" ;;
        *) usage ;;
    esac
    shift 2
done

case "$COMPONENT" in server | woven | update-helper) ;; *) usage ;; esac
case "$ARCH" in x86_64 | aarch64) ;; *) usage ;; esac
case "$FORMAT" in deb | rpm | both) ;; *) usage ;; esac
# A hyphen would end the upstream version early in the helper's version mapping.
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$ ]] || die "invalid version: $VERSION"
PKG_VERSION="${VERSION/-/\~}"
BIN_DIR="${BIN_DIR:-target/$ARCH-unknown-linux-musl/release}"
[[ -d "$BIN_DIR" ]] || die "no build output at $BIN_DIR"
require_cmd nfpm

case "$COMPONENT" in
    server) BINARIES=(gw-server) ;;
    woven) BINARIES=(gw-woven gw-shim) ;;
    update-helper) BINARIES=(gw-update-helper) ;;
esac
for name in "${BINARIES[@]}"; do
    [[ -f "$BIN_DIR/$name" ]] || die "missing build output $BIN_DIR/$name"
done

if [[ "$COMPONENT" == server ]]; then
    [[ -n "$BUNDLE_DIR" ]] || die "the server package needs --woven-bundle"
    [[ -f "$BUNDLE_DIR/woven-bundle.json" ]] || die "$BUNDLE_DIR has no woven-bundle.json"
    if [[ "${REQUIRE_SIGNED_BUNDLE:-0}" == 1 && ! -f "$BUNDLE_DIR/woven-bundle.json.minisig2" ]]; then
        die "REQUIRE_SIGNED_BUNDLE=1 but $BUNDLE_DIR has no woven-bundle.json.minisig2"
    fi
    while IFS= read -r name; do
        [[ -f "$BUNDLE_DIR/$name" ]] || die "the bundle manifest lists $name, which is not in $BUNDLE_DIR"
    done < <(sed -n 's/^.*"url": "\([A-Za-z0-9._+-]*\)".*$/\1/p' "$BUNDLE_DIR/woven-bundle.json")
elif [[ -n "$BUNDLE_DIR" ]]; then
    die "--woven-bundle is for the server package only"
fi

EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || true)}"
[[ "$EPOCH" =~ ^[0-9]+$ ]] || die "set SOURCE_DATE_EPOCH (no git history to take it from)"
export SOURCE_DATE_EPOCH="$EPOCH"

export GW_MAINTAINER="${GW_MAINTAINER:-Gameweaver contributors <noreply@gameweaver.invalid>}"
WORK="$(mktemp -d)"
KEY_DIR=""
RPM_KEY_FILE=""
trap 'rm -rf "$WORK" ${KEY_DIR:+"$KEY_DIR"}' EXIT

RPM_PUBLIC_KEY="${GW_RPM_PUBLIC_KEY_FILE:-keys/rpm-signing.asc}"
[[ -f "$RPM_PUBLIC_KEY" ]] || die "missing rpm public key $RPM_PUBLIC_KEY"
grep -q '^-----BEGIN PGP PUBLIC KEY BLOCK-----' "$RPM_PUBLIC_KEY" || die "$RPM_PUBLIC_KEY is not an ASCII-armoured public key"

# Decodes GW_RPM_SIGNING_KEY into a private directory once and drops the variable, so no child
# process (nfpm included) sees the encoded key; nfpm reads the file and the passphrase only.
prepare_rpm_signing() {
    RPM_KEY_FILE=""
    if [[ -z "${GW_RPM_SIGNING_KEY:-}" ]]; then
        [[ "${REQUIRE_SIGNED_RPM:-0}" != 1 ]] || die "REQUIRE_SIGNED_RPM=1 but GW_RPM_SIGNING_KEY is not set"
        return 0
    fi
    [[ -n "${GW_RPM_SIGNING_PASSPHRASE:-}" ]] || die "GW_RPM_SIGNING_KEY is set but GW_RPM_SIGNING_PASSPHRASE is not"
    KEY_DIR="$(mktemp -d)"
    chmod 0700 "$KEY_DIR"
    RPM_KEY_FILE="$KEY_DIR/rpm-signing.key"
    (umask 0077 && printf '%s' "$GW_RPM_SIGNING_KEY" | base64 -d >"$RPM_KEY_FILE" 2>/dev/null) ||
        die "GW_RPM_SIGNING_KEY is not valid base64"
    chmod 0600 "$RPM_KEY_FILE"
    unset GW_RPM_SIGNING_KEY
    local dashes="-----" header="PGP PRIVATE"
    grep -q "^${dashes}BEGIN ${header} KEY BLOCK${dashes}" "$RPM_KEY_FILE" ||
        die "GW_RPM_SIGNING_KEY does not decode to an ASCII-armoured private key"
}

# The units are shared with the tarball, whose ExecStart lines name /opt/gameweaver; only those
# lines change and nothing else may still point there.
stage_units() {
    local stage="$1" unit
    mkdir -p "$stage/units"
    for unit in packaging/systemd/gameweaver-*.service packaging/systemd/gw-*; do
        sed -e '/^ExecStart=/ s|/opt/gameweaver/bin/|/usr/bin/|' \
            -e '/^ExecStart=/ s|/opt/gameweaver/libexec/|/usr/libexec/gameweaver/|' \
            "$unit" >"$stage/units/$(basename "$unit")"
    done
    if grep -q '/opt/gameweaver' < <(grep -hv '^[[:space:]]*#' "$stage"/units/*); then
        die "a unit still names /opt/gameweaver outside a comment"
    fi
}

# Maintainer scripts with common.sh inlined at its marker line.
stage_scripts() {
    local stage="$1" src name
    mkdir -p "$stage/scripts"
    for src in packaging/nfpm/scripts/*.sh; do
        name="$(basename "$src")"
        [[ "$name" != common.sh ]] || continue
        grep -q '^# @COMMON@$' "$src" || die "$src has no # @COMMON@ line"
        sed -e '/^# @COMMON@$/ {' -e 'r packaging/nfpm/scripts/common.sh' -e 'd' -e '}' "$src" >"$stage/scripts/$name"
        chmod 0755 "$stage/scripts/$name"
    done
}

# A native deb needs a changelog, and an rpm one avoids the missing-changelog warning; the real
# notes are the release notes.
stage_changelog() {
    cat >"$1/changelog.yaml" <<YAML
- semver: $VERSION
  date: $(date -u -d "@$EPOCH" +%Y-%m-%dT%H:%M:%SZ)
  packager: ${GW_MAINTAINER}
  changes:
    - note: Release $VERSION; see the release notes
YAML
}

stage_bundle() {
    local stage="$1"
    cp -R "$BUNDLE_DIR" "$stage/woven-bundle"
    find "$stage/woven-bundle" -type d -exec chmod 0755 {} +
    find "$stage/woven-bundle" -type f -exec chmod 0644 {} +
    find "$stage/woven-bundle" -exec touch -h -d "@$EPOCH" {} +
}

# nfpm expands environment variables only in some fields, so every ${GW_*} in the config is
# replaced here; a value that is not set is an error.
render_config() {
    local line name
    while IFS= read -r line || [[ -n "$line" ]]; do
        while [[ "$line" =~ \$\{(GW_[A-Z0-9_]+)\} ]]; do
            name="${BASH_REMATCH[1]}"
            [[ -n "${!name+x}" ]] || die "$1 uses $name, which is not set"
            line="${line%%\$\{"$name"\}*}${!name}${line#*\$\{"$name"\}}"
        done
        printf '%s\n' "$line"
    done <"$1"
}

build() {
    local fmt="$1" stage="$WORK/$1" arch name out
    mkdir -p "$stage"
    stage_units "$stage"
    stage_scripts "$stage"
    install -m 0644 LICENSE "$stage/license"
    install -m 0644 "$(third_party_licenses)" "$stage/THIRD_PARTY_LICENSES.md"
    stage_changelog "$stage"
    [[ "$COMPONENT" != server ]] || stage_bundle "$stage"
    printf '%s\n' "$fmt" >"$stage/install-kind"
    install -m 0644 "$RPM_PUBLIC_KEY" "$stage/rpm-signing.asc"

    name="gameweaver-$COMPONENT"
    export GW_VERSION="$PKG_VERSION" GW_STAGE="$stage" GW_BIN_DIR="$BIN_DIR"
    export GW_HOMEPAGE="${GW_HOMEPAGE:-}"
    export GW_DEP_SYSTEMD=systemd
    case "$fmt" in
        deb)
            arch=$([[ "$ARCH" == x86_64 ]] && echo amd64 || echo arm64)
            export GW_RELEASE=""
            export GW_DEP_HELPER="gameweaver-update-helper (>= $PKG_VERSION)"
            export GW_DEP_SHADOW=passwd
            export GW_DEP_POLKIT="polkitd | policykit-1"
            export GW_REC_32BIT_A=lib32gcc-s1 GW_REC_32BIT_B=lib32stdc++6
            ;;
        rpm)
            arch="$ARCH"
            export GW_RELEASE=1
            export GW_DEP_HELPER="gameweaver-update-helper >= $PKG_VERSION"
            export GW_DEP_SHADOW=shadow-utils
            export GW_DEP_POLKIT=polkit
            export GW_REC_32BIT_A="glibc(x86-32)" GW_REC_32BIT_B="libstdc++(x86-32)"
            ;;
    esac
    GW_ARCH=$([[ "$ARCH" == x86_64 ]] && echo amd64 || echo arm64)
    export GW_ARCH
    out="$OUT_DIR/$name-$VERSION-$arch.$fmt"
    mkdir -p "$OUT_DIR"
    render_config "packaging/nfpm/$COMPONENT.yaml" >"$stage/nfpm.yaml"
    local signed=unsigned
    if [[ "$fmt" == rpm && -n "$RPM_KEY_FILE" ]]; then
        printf 'rpm:\n  signature:\n    key_file: %s\n' "$RPM_KEY_FILE" >>"$stage/nfpm.yaml"
        NFPM_RPM_PASSPHRASE="$GW_RPM_SIGNING_PASSPHRASE" nfpm package --packager "$fmt" --config "$stage/nfpm.yaml" --target "$out" >/dev/null
        signed="signed"
    else
        nfpm package --packager "$fmt" --config "$stage/nfpm.yaml" --target "$out" >/dev/null
    fi
    log_ok "$out ($(wc -c <"$out" | tr -d ' ') bytes, sha256 $(sha256sum "$out" | cut -d' ' -f1), $signed)"
}

if [[ "$FORMAT" == deb || "$FORMAT" == both ]]; then build deb; fi
if [[ "$FORMAT" == rpm || "$FORMAT" == both ]]; then
    prepare_rpm_signing
    build rpm
fi
