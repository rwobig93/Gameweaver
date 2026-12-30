#!/usr/bin/env bash
# Tests `scripts/ci/ci-cache.sh incremental-prune` and the CARGO_INCREMENTAL default of
# scripts/lib/common.sh on a target directory in a temporary directory.
#
# Usage: scripts/ci/tests/ci-cache.sh
# Exit: 0 all passed; 1 a check failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT
readonly TARGET="$WORK/target"

PASSED=0
FAILED=0
check() { # description command...
    local what="$1"
    shift
    if "$@"; then
        PASSED=$((PASSED + 1))
    else
        FAILED=$((FAILED + 1))
        log_error "$what"
    fi
}
prune() { # limit
    CARGO_TARGET_DIR="$TARGET" GW_TARGET_LIMIT_GB="$1" bash "$GW_ROOT/scripts/ci/ci-cache.sh" incremental-prune >"$WORK/out.log" 2>&1
}

readonly PROFILES=(debug x86_64-unknown-linux-musl/debug llvm-cov-target/x86_64-unknown-linux-musl/debug)
for profile in "${PROFILES[@]}"; do
    mkdir -p "$TARGET/$profile/incremental/unit" "$TARGET/$profile/build"
    printf 'x' >"$TARGET/$profile/incremental/unit/data"
    printf 'x' >"$TARGET/$profile/build/kept"
done

check "a target below the limit passes" prune 30
check "and keeps its incremental folders" test -f "$TARGET/debug/incremental/unit/data"
check "and says nothing" test ! -s "$WORK/out.log"

# Any content is above 0 GiB.
check "a target above the limit passes" prune 0
check "it says what it does" grep -q "deleting the incremental folders" "$WORK/out.log"
for profile in "${PROFILES[@]}"; do
    check "$profile loses its incremental folder" test ! -e "$TARGET/$profile/incremental"
    check "$profile keeps the other outputs" test -f "$TARGET/$profile/build/kept"
done
if prune nonsense; then rc=0; else rc=$?; fi
check "a limit that is not a number is refused" test "$rc" -ne 0

incremental() { # value of GW_CARGO_INCREMENTAL, empty for unset
    env -u GW_CARGO_INCREMENTAL ${1:+"GW_CARGO_INCREMENTAL=$1"} CARGO_INCREMENTAL=1 \
        bash -c 'source "$1" && printf %s "$CARGO_INCREMENTAL"' common "$GW_ROOT/scripts/lib/common.sh"
}
check "scripts build without incremental data by default" test "$(incremental "")" = 0
check "a caller can ask for it" test "$(incremental 1)" = 1

((FAILED == 0)) || die "$FAILED of $((PASSED + FAILED)) checks failed"
log_ok "$PASSED checks passed"
