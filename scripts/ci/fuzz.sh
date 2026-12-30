#!/usr/bin/env bash
# Builds and runs the cargo-fuzz targets in fuzz/ for a fixed time each.
#
# Usage: scripts/ci/fuzz.sh list
#        scripts/ci/fuzz.sh build [target...]
#        scripts/ci/fuzz.sh run [target...]       (default: every target)
#   list    prints the targets
#   build   compiles the targets without running them
#   run     runs each target for FUZZ_SECONDS (default 120) starting from the committed seeds in
#           fuzz/corpus/<target>; new inputs go to fuzz/work/corpus/<target> (not committed) and a
#           crash is written to fuzz/artifacts/<target>/. A failed target does not stop the others: the
#           run goes on, names every failed target at the end and exits with 1. The output of each
#           target (build and fuzzer) goes to fuzz/work/logs/<target>.log; the console gets the
#           libFuzzer summary, and for a failure the report lines and the end of that file.
#
# Environment: FUZZ_SECONDS (time per target), FUZZ_SANITIZER (default `address`), CARGO_FUZZ_VERSION
# (installed with --locked when the `cargo fuzz` subcommand is missing or another version). The
# nightly toolchain is pinned in fuzz/rust-toolchain.toml and installed by rustup on first use.
# Run it on a glibc host with a C++ compiler (the pipeline job uses FUZZ_IMAGE): libFuzzer crashes
# on its first mutation on musl hosts such as the default pipeline image, so the script refuses.
#
# Reproduce a crash locally: scripts/ci/fuzz.sh repro <target> <artifact file>
# Exit: 0 no crash; 1 a crash, a build failure, a missing tool or a bad argument.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly FUZZ_DIR="$GW_ROOT/fuzz"
readonly CARGO_FUZZ_VERSION="${CARGO_FUZZ_VERSION:-0.13.2}"
readonly FUZZ_SECONDS="${FUZZ_SECONDS:-120}"
readonly MAX_LEN=65536
readonly RSS_LIMIT_MB=2048
# GitLab cuts a job log off at 4 MiB, so only this much of a failed target is printed.
readonly FAILURE_LINES=60
readonly LINE_WIDTH=400

usage() { die "usage: fuzz.sh list | build [target...] | run [target...] | repro <target> <file>"; }

list_targets() {
    local file
    for file in "$FUZZ_DIR"/fuzz_targets/*.rs; do
        basename "$file" .rs
    done
}

sanitizer() {
    printf '%s' "${FUZZ_SANITIZER:-address}"
}

require_glibc_host() {
    [[ "$(rustc -vV | sed -n 's/^host: //p')" != *-musl ]] ||
        die "libFuzzer does not run on musl hosts; use a glibc host such as the FUZZ_IMAGE of ci/image-pins.env"
    require_cmd c++
}

# The pinned nightly of fuzz/rust-toolchain.toml. RUSTUP_TOOLCHAIN set by the CI toolchain step
# would override that file, so it is exported here.
use_nightly() {
    local nightly
    nightly="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' "$FUZZ_DIR/rust-toolchain.toml")"
    [[ -n "$nightly" ]] || die "no channel in fuzz/rust-toolchain.toml"
    rustup toolchain install "$nightly" --profile minimal --no-self-update
    export RUSTUP_TOOLCHAIN="$nightly"
}

ensure_cargo_fuzz() {
    require_cmd cargo
    require_cmd rustup
    use_nightly
    require_glibc_host
    if grep -qF "cargo-fuzz $CARGO_FUZZ_VERSION" <<<"$(cargo fuzz --version 2>/dev/null)"; then
        return
    fi
    log_info "installing cargo-fuzz $CARGO_FUZZ_VERSION"
    cargo install cargo-fuzz --version "$CARGO_FUZZ_VERSION" --locked
}

validate_targets() {
    local wanted known
    known="$(list_targets)"
    for wanted in "$@"; do
        grep -qxF "$wanted" <<<"$known" || die "unknown target: $wanted (see: fuzz.sh list)"
    done
}

resolve_targets() {
    if [[ $# -gt 0 ]]; then
        validate_targets "$@"
        printf '%s\n' "$@"
    else
        list_targets
    fi
}

build_targets() {
    local target san
    san="$(sanitizer)"
    cd "$FUZZ_DIR"
    while IFS= read -r target; do
        log_info "build $target (sanitizer: $san)"
        cargo fuzz build --sanitizer "$san" "$target"
    done < <(resolve_targets "$@")
}

# The lines naming the fault (a long stack trace pushes them out of the tail) and the end of the
# output with the input and the reproducer. A crashing input can make single lines huge.
report_failure() { # log file
    log_error "report lines:"
    grep -E -A2 -m5 'panicked at|ERROR: |^SUMMARY: ' "$1" | cut -c "1-$LINE_WIDTH" || true
    log_error "last $FAILURE_LINES lines of the output:"
    tail -n "$FAILURE_LINES" "$1" | cut -c "1-$LINE_WIDTH"
}

run_targets() {
    local target san work log
    local -a failed=()
    san="$(sanitizer)"
    cd "$FUZZ_DIR"
    while IFS= read -r target; do
        work="$FUZZ_DIR/work/corpus/$target"
        log="$FUZZ_DIR/work/logs/$target.log"
        mkdir -p "$work" "$FUZZ_DIR/corpus/$target" "${log%/*}"
        log_info "fuzz $target for ${FUZZ_SECONDS}s (sanitizer: $san)"
        if cargo fuzz run --sanitizer "$san" "$target" "$work" "$FUZZ_DIR/corpus/$target" -- \
            -max_total_time="$FUZZ_SECONDS" -max_len="$MAX_LEN" -rss_limit_mb="$RSS_LIMIT_MB" -timeout=10 \
            -print_final_stats=1 >"$log" 2>&1 </dev/null; then
            grep -E '^(Done [0-9]+ runs|stat::)' "$log" || log_warn "$target printed no summary; see fuzz/work/logs/$target.log"
        else
            report_failure "$log"
            log_error "$target failed; artifacts are in fuzz/artifacts/$target/, the whole output in fuzz/work/logs/$target.log"
            log_error "reproduce: scripts/ci/fuzz.sh repro $target fuzz/artifacts/$target/<file>"
            failed+=("$target")
        fi
    done < <(resolve_targets "$@")
    if ((${#failed[@]})); then
        log_error "failed targets: ${failed[*]}"
        return 1
    fi
}

repro_target() {
    [[ $# -eq 2 ]] || usage
    validate_targets "$1"
    [[ -f "$2" ]] || die "no such artifact: $2"
    local file
    file="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
    cd "$FUZZ_DIR"
    cargo fuzz run --sanitizer "$(sanitizer)" "$1" "$file"
}

[[ $# -ge 1 ]] || usage
command="$1"
shift
case "$command" in
    list) list_targets ;;
    build) ensure_cargo_fuzz && build_targets "$@" ;;
    run) ensure_cargo_fuzz && run_targets "$@" ;;
    repro) ensure_cargo_fuzz && repro_target "$@" ;;
    *) usage ;;
esac
