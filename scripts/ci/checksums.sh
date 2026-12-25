#!/usr/bin/env bash
# Writes <dir>/SHA256SUMS over every release file in <dir>: tarballs, deb, rpm, zips, NSIS setup
# executables, the four gameweaver-verify checkers, the SBOMs, manifest.json, manifest-github.json,
# woven-bundle.json and its .minisig2, the rpm signing public key and the runner provenance metadata.
#
# Usage: scripts/ci/checksums.sh <dir>
#
# Every regular file directly in <dir> is listed, sorted by name, in `sha256sum` text format
# ("<hash>  <name>"), so `sha256sum --check SHA256SUMS` works in the release directory. Left out:
# SHA256SUMS itself and the signatures made after it (SHA256SUMS.minisig2, manifest.json.minisig2,
# manifest-github.json.minisig2).
# Subdirectories and links fail the run: the release directory is flat.
#
# Output: <dir>/SHA256SUMS; the log prints its content and SHA-256.
# Exit: 0 written; 1 bad usage, an unexpected entry or an empty directory.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

[[ $# -eq 1 && -d "$1" ]] || die "usage: scripts/ci/checksums.sh <dir>"
cd "$1" || exit 1

names=()
while IFS= read -r entry; do
    name="${entry#./}"
    case "$name" in
        SHA256SUMS | SHA256SUMS.minisig2 | manifest.json.minisig2 | manifest-github.json.minisig2) continue ;;
    esac
    [[ -f "$name" && ! -L "$name" ]] || die "$1/$name is not a regular file; the release directory must be flat"
    [[ "$name" =~ ^[A-Za-z0-9][A-Za-z0-9._+-]*$ ]] || die "unexpected file name in the release: $name"
    names+=("$name")
done < <(find . -mindepth 1 -maxdepth 1 | LC_ALL=C sort)

[[ ${#names[@]} -gt 0 ]] || die "$1 holds no release files"
sha256sum -- "${names[@]}" >SHA256SUMS.tmp
mv SHA256SUMS.tmp SHA256SUMS

log_info "SHA256SUMS (${#names[@]} files):"
sed 's/^/  /' SHA256SUMS
log_ok "SHA256SUMS sha256 $(sha256sum SHA256SUMS | cut -d' ' -f1)"
