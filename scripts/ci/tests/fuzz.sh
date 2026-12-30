#!/usr/bin/env bash
# Tests the log handling of `scripts/ci/fuzz.sh run` with stub cargo, rustup, rustc and c++ on a
# copy of the script in a temporary directory. No toolchain and no network.
#
# Usage: scripts/ci/tests/fuzz.sh
# Exit: 0 all passed; 1 a check failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT

mkdir -p "$WORK/bin" "$WORK/repo/scripts/ci" "$WORK/repo/scripts/lib" "$WORK/repo/fuzz/fuzz_targets"
cp "$GW_ROOT/scripts/ci/fuzz.sh" "$WORK/repo/scripts/ci/"
cp "$GW_ROOT/scripts/lib/common.sh" "$WORK/repo/scripts/lib/"
printf 'channel = "nightly-stub"\n' >"$WORK/repo/fuzz/rust-toolchain.toml"
touch "$WORK/repo/fuzz/fuzz_targets/"{alpha,beta,gamma}.rs

printf '#!/bin/sh\nexit 0\n' >"$WORK/bin/rustup"
printf '#!/bin/sh\nexit 0\n' >"$WORK/bin/c++"
printf '#!/bin/sh\necho "host: x86_64-unknown-linux-gnu"\n' >"$WORK/bin/rustc"
# `cargo fuzz run --sanitizer <name> <target> ...`: noise, then a summary, or for the targets of
# STUB_FAIL a panic far above a long last line and the reproducer.
cat >"$WORK/bin/cargo" <<'EOF'
#!/usr/bin/env bash
if [[ "$2" == --version ]]; then
    echo "cargo-fuzz 0.13.2"
    exit 0
fi
target="$5"
awk -v t="$target" 'BEGIN { for (i = 1; i <= 300; i++) print "noise " t " " i }'
if [[ " ${STUB_FAIL:-} " == *" $target "* ]]; then
    echo "thread '<unnamed>' panicked at src/$target.rs:1:1:" >&2
    echo "assertion failed in $target" >&2
    awk -v t="$target" 'BEGIN { for (i = 1; i <= 100; i++) print "  frame " t " " i }' >&2
    printf 'input of %s: %05000d\n' "$target" 0 >&2
    echo "Reproduce with: cargo fuzz run $target artifact" >&2
    exit 77
fi
printf 'Done 4242 runs in 1 second(s)\nstat::peak_rss_mb: 40\n'
EOF
chmod +x "$WORK/bin/"*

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
not() { ! "$@"; }
has() { grep -qF -- "$1" "$WORK/out.log"; }
logged() { grep -qxF -- "$2" "$WORK/repo/fuzz/work/logs/$1.log"; }

run_fuzz() { # failing targets
    RC=0
    STUB_FAIL="$1" PATH="$WORK/bin:$PATH" bash "$WORK/repo/scripts/ci/fuzz.sh" run >"$WORK/out.log" 2>&1 || RC=$?
}

run_fuzz ""
check "a run without failures passes" test "$RC" -eq 0
check "it prints the summary of each target" test "$(grep -c '^Done 4242 runs' "$WORK/out.log")" -eq 3
check "it prints the final stats" has "stat::peak_rss_mb: 40"
check "it leaves the fuzzer output out" not has "noise"
check "the whole output is in the file of the target" logged gamma "noise gamma 1"

run_fuzz "alpha beta"
check "a failed target fails the run" test "$RC" -eq 1
check "the targets after a failure still run" logged gamma "Done 4242 runs in 1 second(s)"
check "every failed target is named at the end" grep -qF "failed targets: alpha beta" <<<"$(tail -n 1 "$WORK/out.log")"
check "the panic is printed although the stack trace pushes it out of the tail" has "assertion failed in alpha"
check "the reproducer is printed" has "Reproduce with: cargo fuzz run beta artifact"
check "only the end of the output is printed" not has "noise"
check "long lines are cut" test "$(awk '{ if (length($0) > n) n = length($0) } END { print n }' "$WORK/out.log")" -le 400
check "the file keeps the long line" test "$(awk '/^input of alpha/ { print length($0) }' "$WORK/repo/fuzz/work/logs/alpha.log")" -gt 5000

if ((FAILED > 0)); then
    log_error "output of the last run:"
    cat "$WORK/out.log" >&2
    die "$FAILED of $((PASSED + FAILED)) checks failed"
fi
log_ok "$PASSED checks passed"
