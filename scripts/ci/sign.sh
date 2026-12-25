#!/usr/bin/env bash
# Signs release files with minisign 2 (SLH-DSA, the default mode: no -E, no -l), writing
# <file>.minisig2 next to each, and verifies every signature before it succeeds, so a wrong key
# or mode fails the job.
#
# Usage: scripts/ci/sign.sh [--test-key <dir>] <file>...
#   (default)         the release key: GW_MINISIGN_SECRET_KEY (the second line of the encrypted
#                     secret key file) and GW_MINISIGN_PASSWORD (given to minisign on stdin);
#                     signatures are checked against keys/release-signing.pub. Only the jobs
#                     release:sign-woven-bundle and release:sign (main, environment production)
#                     have these variables
#   --test-key <dir>  a throwaway unencrypted key in <dir> (test.key, test.pub), created when
#                     absent; for develop pipelines with DEV_SIGNING=1 and the release dry run.
#                     Release binaries never trust it. Refused when the release key is set
#
# The secret key file is rebuilt in a fresh mktemp directory (0700, file 0600) that a trap deletes
# on every exit; it never touches the working tree or the artifacts. Nothing here echoes a
# variable or enables tracing. The log shows, per file, the SHA-256 and size that were signed,
# the manifest version and, for SHA256SUMS, its content.
#
# Exit: 0 every file signed and verified; 1 bad usage, missing key or file, a signing or
#   verification failure.
set +x
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly SECRET_KEY_COMMENT="untrusted comment: minisign2 encrypted secret key"
readonly RELEASE_PUBLIC_KEY="$GW_ROOT/keys/release-signing.pub"

usage() { die "usage: scripts/ci/sign.sh [--test-key <dir>] <file>..."; }

KEY_DIR=""
cleanup() {
    if [[ -n "$KEY_DIR" ]]; then rm -rf "$KEY_DIR"; fi
}
trap cleanup EXIT

# Rebuilds the release secret key in a private directory.
release_key() {
    [[ -n "${GW_MINISIGN_SECRET_KEY:-}" ]] || die "GW_MINISIGN_SECRET_KEY is not set (only the main signing jobs with environment production have it)"
    [[ -n "${GW_MINISIGN_PASSWORD:-}" ]] || die "GW_MINISIGN_PASSWORD is not set"
    [[ "$GW_MINISIGN_SECRET_KEY" =~ ^[A-Za-z0-9+/=]+$ ]] || die "GW_MINISIGN_SECRET_KEY is not a single base64 line"
    [[ -f "$RELEASE_PUBLIC_KEY" ]] || die "missing $RELEASE_PUBLIC_KEY"
    KEY_DIR="$(mktemp -d)"
    chmod 0700 "$KEY_DIR"
    SECRET_KEY="$KEY_DIR/release.key"
    (umask 0077 && printf '%s\n%s\n' "$SECRET_KEY_COMMENT" "$GW_MINISIGN_SECRET_KEY" >"$SECRET_KEY")
    chmod 0600 "$SECRET_KEY"
    unset GW_MINISIGN_SECRET_KEY
    PUBLIC_KEY="$RELEASE_PUBLIC_KEY"
    MODE="release"
}

# Uses or creates a throwaway unencrypted key in $1.
test_key() {
    [[ -z "${GW_MINISIGN_SECRET_KEY:-}" ]] || die "--test-key is refused while the release key is set"
    mkdir -p "$1"
    if [[ ! -f "$1/test.key" ]]; then
        (umask 0077 && minisign -G -W -p "$1/test.pub" -s "$1/test.key" >/dev/null) || die "could not create a test key in $1"
        log_info "created a throwaway test key in $1 (never trusted by release binaries)"
    fi
    [[ -f "$1/test.pub" ]] || die "$1 has test.key but no test.pub"
    SECRET_KEY="$1/test.key"
    PUBLIC_KEY="$1/test.pub"
    MODE="test"
}

sign_file() {
    local file="$1" sig="$1.minisig2"
    rm -f "$sig"
    if [[ "$MODE" == release ]]; then
        local errors
        # stderr only: it holds the reason after the prompt, never the password
        errors="$(printf '%s' "$GW_MINISIGN_PASSWORD" | minisign -S -s "$SECRET_KEY" -m "$file" -x "$sig" 2>&1 >/dev/null)" ||
            die "minisign could not sign $file (wrong key or password?): $(sed -e 's/^Password[^:]*: *//' -e '/^$/d' <<<"$errors" | tail -n 1)"
    else
        minisign -S -s "$SECRET_KEY" -m "$file" -x "$sig" </dev/null >/dev/null 2>&1 || die "minisign could not sign $file"
    fi
    minisign -V -q -m "$file" -x "$sig" -p "$PUBLIC_KEY" || die "the signature of $file does not verify against $PUBLIC_KEY"
}

describe() {
    local file="$1" version
    log_info "signed $(basename "$file"): sha256 $(sha256sum "$file" | cut -d' ' -f1), $(wc -c <"$file" | tr -d ' ') bytes"
    version="$(sed -n 's/^  "version": "\([^"]*\)",$/\1/p' "$file" | head -n 1)"
    if [[ -n "$version" ]]; then log_info "  manifest version $version"; fi
    if [[ "$(basename "$file")" == SHA256SUMS ]]; then
        log_info "  SHA256SUMS content:"
        sed 's/^/    /' "$file"
    fi
}

main() {
    local test_dir=""
    if [[ "${1:-}" == --test-key ]]; then
        [[ $# -ge 2 ]] || usage
        test_dir="$2"
        shift 2
    fi
    [[ $# -ge 1 ]] || usage
    require_cmd minisign
    local file
    for file in "$@"; do
        [[ -f "$file" && ! -L "$file" ]] || die "not a regular file: $file"
    done
    if [[ -n "$test_dir" ]]; then test_key "$test_dir"; else release_key; fi
    for file in "$@"; do
        sign_file "$file"
        describe "$file"
    done
    log_ok "signed and verified $# file(s) with the $MODE key ($(sed -n 's/^untrusted comment: //p' "$PUBLIC_KEY" | head -n 1))"
}

main "$@"
