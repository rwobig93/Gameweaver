#!/usr/bin/env bash
# Fails when a dist build could carry test-only code: the gw-update / gw-verify `test-keys`
# feature (test release keys), the gw-update `fuzzing` feature (unsigned manifest parser), the gw-server `demo` feature (seed data and
# fake hosts) or the `test-support` feature of gw-server (indexes unsigned Woven bundles,
# accepts other keys and addresses for the game catalog) or gw-common (trusts a test authority).
#
# Usage: scripts/ci/assert-release-features.sh [<gw-verify binary>...]
#
# Checks:
#   1. `cargo tree -e normal,build,features --target all` for every shipped crate (gw-server,
#      gw-woven, gw-shim, gw-update-helper, gw-verify) lists no `test-keys` or `fuzzing` feature, no
#      `test-support` feature of gw-server or gw-common, and gw-server lists no `demo` feature. Dev-dependency edges are left out: they enable
#      test-keys and test-support for the crates' own tests and never reach a dist build.
#   2. Each given gw-verify binary (from a dist build; run only when it can execute on this host)
#      prints `current <ID>` and `next <ID>` equal to the key IDs in keys/release-signing.pub and
#      keys/release-signing-next.pub (072DE7A6B20128EC and 3C662A97DF500F03).
#
# Exit: 0 clean; 1 a test-only feature is enabled or the embedded keys are not the release keys.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly CRATES=(gw-server gw-woven gw-shim gw-update-helper gw-verify)

key_id() { # public key file
    sed -n '1s/^untrusted comment: minisign2 public key \([0-9A-F]\{16\}\)$/\1/p' "$1"
}

check_features() {
    local crate tree failed=0
    require_cmd cargo
    for crate in "${CRATES[@]}"; do
        tree="$(cargo tree --locked -p "$crate" -e normal,build,features --target all -f '{p} [{f}]' --prefix none)" ||
            die "cargo tree failed for $crate"
        if grep -E 'feature "(test-keys|fuzzing)"|[[,](test-keys|fuzzing)[],]' <<<"$tree" >/dev/null; then
            log_error "$crate: the test-keys or fuzzing feature is enabled in its dist dependency graph:"
            grep -E 'test-keys|fuzzing' <<<"$tree" | LC_ALL=C sort -u | sed 's/^/  /' >&2
            failed=1
        fi
        if [[ "$crate" == gw-server ]] && grep -E '^gw-server .*(feature "demo"|[[,]demo[],])' <<<"$tree" >/dev/null; then
            log_error "gw-server: the demo feature is enabled in its dist dependency graph"
            failed=1
        fi
        if grep -E '^gw-(server|common) .*(feature "test-support"|[[,]test-support[],])' <<<"$tree" >/dev/null; then
            log_error "$crate: the test-support feature of gw-server or gw-common is enabled in its dist dependency graph"
            failed=1
        fi
        if [[ "$crate" == gw-server ]] && grep -E '^gw-testkit ' <<<"$tree" >/dev/null; then
            log_error "gw-server: gw-testkit is in its dist dependency graph"
            failed=1
        fi
    done
    [[ "$failed" == 0 ]] || die "test-only features reach a dist build"
    log_ok "no test-keys or fuzzing feature in ${CRATES[*]}; no test-support feature; no demo feature in gw-server"
}

check_binary() { # gw-verify path
    local output current next
    current="$(key_id "$GW_ROOT/keys/release-signing.pub")"
    next="$(key_id "$GW_ROOT/keys/release-signing-next.pub")"
    [[ -n "$current" && -n "$next" ]] || die "cannot read the key IDs from keys/release-signing*.pub"
    output="$("$1" keys)" || die "$1 keys failed"
    printf '%s\n' "$output"
    grep -qx "current $current" <<<"$output" || die "$1 does not embed the current release key $current"
    grep -qx "next $next" <<<"$output" || die "$1 does not embed the next release key $next"
    log_ok "$1 embeds the release keys $current and $next"
}

main() {
    cd "$GW_ROOT" || exit 1
    check_features
    local binary
    for binary in "$@"; do
        [[ -f "$binary" ]] || die "no such binary: $binary"
        check_binary "$binary"
    done
}

main "$@"
