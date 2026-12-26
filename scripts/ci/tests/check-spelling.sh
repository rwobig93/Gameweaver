#!/usr/bin/env bash
# Tests of scripts/ci/check-spelling.sh against a throwaway git repository. No network.
#
# Usage: scripts/ci/tests/check-spelling.sh
# Exit: 0 all passed; 1 a check failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

readonly CHECK="$GW_ROOT/scripts/ci/check-spelling.sh"

require_cmd git

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT
git -C "$WORK" init -q
printf 'ignored.txt\n' >"$WORK/.gitignore"

PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}

# put <file> <text>: a new file, untracked as it is before its first commit.
put() {
    mkdir -p "$WORK/$(dirname "$1")"
    printf '%s\n' "$2" >"$WORK/$1"
}
run_check() { OUTPUT="$(bash "$CHECK" "$WORK" 2>&1)" && RESULT=0 || RESULT=$?; }
expect_line() {
    if grep -qF -- "$1" <<<"$OUTPUT"; then pass; else fail "wanted '$1' in: $OUTPUT"; fi
}

# Nothing here may be reported: US words, words that only look British, a word that appears only
# across a camelCase border, the exceptions, and an ignored file.
put docs/us.md "The catalog of favorite servers was canceled; the license is gray."
put docs/same.md "Exercise, advise, promise, surprise, precise, otherwise, enterprise, organism"
put docs/near.md "analyses, enrolled, enrolls, fulfilled, programmed, programmer, four hours, optimistic"
put src/camel.ts "percentRemaining + splitResult + inspectResult"
put web/aria.tsx "aria-labelledby={id} labelledBy={id}"
put crates/token.rs "stop.cancelled().await; stop.is_cancelled(); stop.cancelled_owned()"
put Cargo.lock 'name = "colour"'
put ignored.txt "the colour"
run_check
if ((RESULT == 0)); then pass; else fail "a repository in US English is refused: $OUTPUT"; fi

put docs/british.md "first line
The catalogue of games."
put src/names.rs "fn normaliseEmail() {}
let is_hex_colour = 1;
const NOT_CANCELLABLE: u8 = 1;
type SteamCatalogue = ();"
put src/several.ts "the licence, serialisation and enrolment"
put src/colours.css "a {}"
# The exceptions hold only for their path and their text
put web/labels.tsx "aria-labelledby={id} is labelled"
put web/token.ts "stop.cancelled()"
put crates/state.rs "state = cancelled; stop.cancelled().await"
run_check
if ((RESULT == 1)); then pass; else fail "British spellings gave exit $RESULT"; fi
expect_line 'docs/british.md:2: "catalogue" is British, use the US form (catalog)'
expect_line 'src/names.rs:1: "normalise"'
expect_line 'src/names.rs:2: "colour"'
expect_line 'src/names.rs:3: "cancellable"'
expect_line 'src/names.rs:4: "catalogue"'
expect_line 'src/several.ts:1: "licence"'
expect_line 'src/several.ts:1: "serialisation"'
expect_line 'src/several.ts:1: "enrolm"'
expect_line 'src/colours.css (file name): "colour"'
expect_line 'web/labels.tsx:1: "labelled"'
expect_line 'web/token.ts:1: "cancelled"'
expect_line 'crates/state.rs:1: "cancelled"'
hits="$(grep -c 'is British' <<<"$OUTPUT")"
if ((hits == 12)); then pass; else fail "$hits hits instead of 12: $OUTPUT"; fi

if ((FAILED > 0)); then
    die "$FAILED of $((PASSED + FAILED)) spelling check tests failed"
fi
log_ok "$PASSED spelling check tests passed"
