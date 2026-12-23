#!/usr/bin/env bash
# Rust tests shared by local development and CI: nextest and doc tests.
#
# Usage: scripts/ci/test-rust.sh [mode]
#   all       build and run nextest, then the doc tests (default; just test). With GW_TEST_PG_URL
#             set, every dual-backend test runs SQLite and PostgreSQL in the same process
#   pipeline  the Linux pipeline job test:rust and just ci-ready: build the test binaries once,
#             then run the doc tests and one nextest run per backend in GW_TEST_BACKENDS, all
#             from that build. Every step runs even when an earlier one failed; the exit code
#             reports any failure
#   coverage  cargo llvm-cov nextest; Cobertura in target/coverage/cobertura.xml, JUnit where
#             the profile writes it (pipeline job test:rust-coverage)
#
# Env (all optional; CI uses the defaults):
#   GW_NEXTEST_PROFILE        nextest profile, default ci
#   GW_NEXTEST_ARGS           extra nextest run arguments, split on spaces (for example
#                             --stress-count 3)
#   GW_NEXTEST_FILTER         nextest filterset, passed as one -E argument
#   GW_TEST_PACKAGES          packages to build and test, split on spaces; default the workspace
#   GW_TEST_BACKENDS          pipeline mode: the nextest runs, in order, from "sqlite postgres";
#                             default sqlite, plus postgres when GW_TEST_PG_URL is set. The sqlite
#                             run unsets GW_TEST_PG_URL; the postgres run needs it and sets
#                             GW_TEST_SKIP_SQLITE=1
#   GW_TEST_PG_URL            PostgreSQL server for the tests (docs/dev/testing.md)
#   GW_SKIP_DOCTESTS          1 = skip the doc tests
#   CI_CARGO_FINGERPRINT_LOG  1 = log why cargo rebuilds each unit and print the first reasons
#                             after the build
#
# Pipeline mode moves each run's JUnit report (profiles that write one, such as ci) to
# junit-<backend>.xml next to it, and prefixes the postgres report's suite and class names with
# "postgres/" so the merge request test widget keeps the two runs apart.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

mode="${1:-all}"
case "$mode" in
    all | pipeline | coverage) require_cmd cargo ;;
    *) die "unknown mode: $mode (all, pipeline or coverage)" ;;
esac

profile="${GW_NEXTEST_PROFILE:-ci}"
target_dir="${CARGO_TARGET_DIR:-$GW_ROOT/target}"
report_dir="$target_dir/nextest/$profile"

packages=(--workspace)
if [[ -n "${GW_TEST_PACKAGES:-}" ]]; then
    packages=()
    read -r -a names <<<"$GW_TEST_PACKAGES"
    for name in "${names[@]}"; do
        packages+=(-p "$name")
    done
fi

run_args=()
if [[ -n "${GW_NEXTEST_FILTER:-}" ]]; then
    run_args+=(-E "$GW_NEXTEST_FILTER")
fi
if [[ -n "${GW_NEXTEST_ARGS:-}" ]]; then
    read -r -a more <<<"$GW_NEXTEST_ARGS"
    run_args+=("${more[@]}")
fi

run_log="$(mktemp)"
fingerprint_log="$(mktemp)"
trap 'rm -f "$run_log" "$fingerprint_log"' EXIT

# Sends cargo's fingerprint log lines to the file `out` and passes everything else through.
# An error entry spans several lines (a blank line, "Caused by:" and indented causes), so
# those follow their entry; cargo status lines never do. Plain POSIX awk, because the
# pipeline image ships busybox awk.
# shellcheck disable=SC2016 # an awk program, expanded by awk
fingerprint_split='
{ line = $0; gsub(/\033\[[0-9;]*m/, "", line) }
index(line, "compiler::fingerprint") { print > out; entry = 1; cause = 0; next }
entry && line == "" { print > out; next }
entry && line ~ /^Caused by:/ { print > out; cause = 1; next }
entry && cause && line ~ /^ / && line !~ /^ +(Compiling|Downloaded|Downloading|Finished|Fresh|Running|Updating|Locking|Blocking|Building|Executable) / { print > out; next }
{ entry = 0; cause = 0; print; fflush() }
'

# Runs a command with stderr merged into stdout and a copy kept in $run_log. With
# CI_CARGO_FINGERPRINT_LOG=1 and fingerprint=1 cargo logs its freshness decisions; those lines
# go to $fingerprint_log instead of the job log. Both module paths are listed because cargo
# moved the fingerprint module from cargo::core::compiler to cargo::compiler.
run_logged() {
    local rc fingerprint="${fingerprint:-0}"
    set +e
    if [[ "$fingerprint" == "1" && "${CI_CARGO_FINGERPRINT_LOG:-0}" == "1" ]]; then
        CARGO_LOG="cargo::compiler::fingerprint=info,cargo::core::compiler::fingerprint=info" "$@" 2>&1 |
            awk -v out="$fingerprint_log" "$fingerprint_split" | tee "$run_log"
    else
        "$@" 2>&1 | tee "$run_log"
    fi
    rc="${PIPESTATUS[0]}"
    set -e
    return "$rc"
}

# Prints how many units cargo rebuilt and the first reasons, lowest crates first, so a cache
# that should have been fresh shows its cause (profile, rustc, flags or file mtimes) in a few
# lines.
fingerprint_summary() {
    [[ "${CI_CARGO_FINGERPRINT_LOG:-0}" == "1" ]] || return 0
    local clean dirty errors
    clean="$(sed 's/\x1b\[[0-9;]*m//g' "$fingerprint_log")"
    dirty="$(grep -cE 'fingerprint dirty for' <<<"$clean" || true)"
    errors="$(grep -cE 'fingerprint error for' <<<"$clean" || true)"
    log_info "cargo fingerprint: $dirty unit(s) dirty, $errors unit(s) without a usable fingerprint (missing from the cache or new); first reasons:"
    grep -E 'dirty for|dirty:|stale:|error for|err:' <<<"$clean" | sed 's/^.*compiler::fingerprint: *//' |
        head -n 40 | cut -c1-300 >&2 || true
}

# A retry turns a failing test into a pass; list those flaky tests loudly instead of letting
# them disappear in the summary.
warn_flaky() {
    if grep -a 'FLAKY' "$run_log" >/dev/null; then
        log_warn "flaky tests passed only on a retry; fix them (see the FLAKY lines above and the JUnit report):"
        grep -a 'FLAKY' "$run_log" | sort -u >&2
    fi
}

# Runs a cargo build or test command; with fingerprint=1 it also prints the fingerprint report.
nextest() {
    local rc=0
    fingerprint="${fingerprint:-0}" run_logged "$@" || rc=$?
    if [[ "${fingerprint:-0}" == "1" ]]; then
        fingerprint_summary
    fi
    warn_flaky
    return "$rc"
}

doc_tests() {
    if [[ "${GW_SKIP_DOCTESTS:-0}" == "1" ]]; then
        log_skip "cargo test --doc"
        return 0
    fi
    log_info "cargo test --doc"
    cargo test "${packages[@]}" --doc --locked
}

# Renames the run's JUnit report to junit-<backend>.xml; the postgres report gets prefixed suite
# and class names so its test cases do not collide with the SQLite run's in GitLab.
keep_report() {
    local backend="$1" report="$report_dir/junit.xml"
    [[ -f "$report" ]] || return 0
    if [[ "$backend" == "postgres" ]]; then
        sed -i -e 's/<testsuite name="/<testsuite name="postgres\//g' \
            -e 's/ classname="/ classname="postgres\//g' "$report"
    fi
    mv -f "$report" "$report_dir/junit-$backend.xml"
}

# Logs the kernel's dirty and writeback page totals and the disks' in-flight and busy counters
# (/proc/meminfo, /proc/diskstats; a missing file is skipped), so a stall right after a cold build
# can be matched against disk pressure in the job log.
log_disk_sample() {
    local mem disks
    mem="$(grep -E '^(Dirty|Writeback):' /proc/meminfo 2>/dev/null | tr -s ' ' | tr '\n' ' ' || true)"
    # diskstats fields: name (3), I/Os in flight (12), milliseconds spent on I/O (13)
    disks="$(awk '$3 ~ /^(sd[a-z]+|vd[a-z]+|nvme[0-9]+n[0-9]+|xvd[a-z]+|dm-[0-9]+)$/ { printf "%s inflight=%s io_ms=%s ", $3, $12, $13 }' /proc/diskstats 2>/dev/null || true)"
    log_info "disk $1: ${mem}${disks:-}"
}

# Flushes the build's dirty pages before the SQLite run so its fsyncs do not queue behind them,
# then samples the disk every 5 s while the run lasts (the caller stops the sampler).
sampler_pid=""
sqlite_run_prepare() {
    log_disk_sample "before sync"
    sync
    log_disk_sample "after sync"
    (while sleep 5; do log_disk_sample "during run"; done) &
    sampler_pid=$!
}

# The SQLite run's databases live in TMPDIR; a memory-backed directory makes their fsyncs free.
# Used only when /dev/shm has room (the 64 MiB default of a container does not).
sqlite_tmpdir=""
sqlite_tmpdir_setup() {
    local free_kib
    sqlite_tmpdir=""
    free_kib="$(df -Pk /dev/shm 2>/dev/null | awk 'NR == 2 { print $4 }')"
    free_kib="${free_kib:-0}"
    if [[ "$free_kib" =~ ^[0-9]+$ && "$free_kib" -ge 1048576 ]]; then
        sqlite_tmpdir="$(mktemp -d /dev/shm/gw-sqlite-XXXXXX)" || sqlite_tmpdir=""
    fi
    if [[ -n "$sqlite_tmpdir" ]]; then
        log_info "sqlite run: TMPDIR is $sqlite_tmpdir ($((free_kib / 1024)) MiB free in /dev/shm)"
    else
        log_info "sqlite run: TMPDIR unchanged (/dev/shm: ${free_kib} KiB free, 1048576 needed, and writable)"
    fi
}

# One nextest run against one backend, reusing the binaries the build step compiled.
backend_run() {
    local backend="$1" rc=0
    local cmd=(cargo nextest run "${packages[@]}" --locked --profile "$profile" --no-tests=pass
        ${run_args[@]+"${run_args[@]}"})
    log_info "nextest: $backend run (profile $profile)"
    case "$backend" in
        sqlite)
            sqlite_tmpdir_setup
            sqlite_run_prepare
            nextest env -u GW_TEST_PG_URL -u GW_TEST_SKIP_SQLITE ${sqlite_tmpdir:+TMPDIR="$sqlite_tmpdir"} "${cmd[@]}" || rc=$?
            [[ -z "$sampler_pid" ]] || kill "$sampler_pid" 2>/dev/null || true
            sampler_pid=""
            log_disk_sample "after run"
            [[ -z "$sqlite_tmpdir" ]] || rm -rf "$sqlite_tmpdir"
            ;;
        postgres) GW_TEST_SKIP_SQLITE=1 nextest "${cmd[@]}" || rc=$? ;;
    esac
    keep_report "$backend"
    return "$rc"
}

# Parses GW_TEST_BACKENDS into the backends array, failing before any build on a bad value.
select_backends() {
    local requested="${GW_TEST_BACKENDS:-}" backend
    if [[ -z "${requested// /}" ]]; then
        requested="sqlite"
        [[ -n "${GW_TEST_PG_URL:-}" ]] && requested="sqlite postgres"
    fi
    read -r -a backends <<<"$requested"
    for backend in "${backends[@]}"; do
        case "$backend" in
            sqlite) ;;
            postgres) [[ -n "${GW_TEST_PG_URL:-}" ]] || die "GW_TEST_BACKENDS lists postgres but GW_TEST_PG_URL is not set" ;;
            *) die "unknown backend in GW_TEST_BACKENDS: $backend (sqlite or postgres)" ;;
        esac
    done
}

pipeline() {
    local backends=() step results=() failed=0
    select_backends
    rm -f "$report_dir"/junit*.xml

    log_info "cargo nextest build (${backends[*]} runs follow)"
    fingerprint=1 nextest cargo nextest run "${packages[@]}" --locked --no-run ||
        die "test build failed"

    if [[ "${GW_SKIP_DOCTESTS:-0}" == "1" ]]; then
        log_skip "cargo test --doc"
        results+=("doc tests: skipped")
    elif doc_tests; then
        results+=("doc tests: passed")
    else
        results+=("doc tests: FAILED")
        failed=1
    fi
    for step in "${backends[@]}"; do
        if backend_run "$step"; then
            results+=("$step run: passed")
        else
            results+=("$step run: FAILED")
            failed=1
        fi
    done

    for step in "${results[@]}"; do
        log_info "summary: $step"
    done
    log_peak_memory
    return "$failed"
}

case "$mode" in
    all)
        log_info "cargo nextest (profile $profile)"
        fingerprint=1 nextest cargo nextest run "${packages[@]}" --locked --profile "$profile" --no-tests=pass ${run_args[@]+"${run_args[@]}"}
        doc_tests
        ;;
    pipeline)
        pipeline || die "rust tests failed (pipeline)"
        ;;
    coverage)
        require_cmd cargo-llvm-cov
        mkdir -p target/coverage
        rm -f "$report_dir"/junit*.xml target/coverage/cobertura.xml
        log_info "cargo llvm-cov nextest (profile $profile)"
        # cargo-llvm-cov reads --profile as the cargo build profile, so the nextest profile goes
        # through the environment.
        NEXTEST_PROFILE="$profile" fingerprint=1 nextest cargo llvm-cov nextest "${packages[@]}" --locked --no-tests=pass \
            --cobertura --output-path target/coverage/cobertura.xml ${run_args[@]+"${run_args[@]}"}
        ;;
esac

log_ok "rust tests passed ($mode)"
