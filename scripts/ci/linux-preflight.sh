#!/usr/bin/env bash
# Cheap presence and version check for the tools a CI job needs on the linux runner.
#
# Usage: scripts/ci/linux-preflight.sh <tool>...
#   Tools: rust cargo node pnpm just cargo-nextest cargo-deny cargo-llvm-cov git-cliff
#          cargo-zigbuild zig cargo-auditable cargo-cyclonedx osv-scanner nfpm makensis
#          minisign yq git
#   makensis fails on every pipeline when it is older than NSIS_MIN_VERSION, regardless of
#   GW_PREFLIGHT_STRICT.
#   No arguments checks nothing and exits 0.
#
# Pins: ci/tool-versions.env (cargo tools, zig, just, ...), rust-toolchain.toml (rust),
#   .node-version (node, major only), web/package.json packageManager (pnpm).
#
# Env:
#   PIPELINE_IMAGE          image name quoted in error messages
#   GW_PREFLIGHT_STRICT     1 = version mismatch fails, 0 = warns; default 1 on the
#                           main branch pipeline (release), otherwise 0
#   GW_PREFLIGHT_MIN_FREE_GIB
#                           warn when the build or the temp directory has less free space than
#                           this many GiB; default 15
#
# Exit: 0 all tools present (mismatches warn unless strict); 1 a tool is missing, its
#   probe failed, or a mismatch occurred in strict mode. Makes no network requests.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

# shellcheck source=../../ci/tool-versions.env
source ci/tool-versions.env

readonly IMAGE="${PIPELINE_IMAGE:-the pipeline image}"
if [[ -z "${GW_PREFLIGHT_STRICT:-}" ]]; then
    if [[ "${CI_COMMIT_BRANCH:-}" == "main" ]]; then GW_PREFLIGHT_STRICT=1; else GW_PREFLIGHT_STRICT=0; fi
fi

# Memory visible to the job, to size CARGO_BUILD_JOBS from job logs.
log_info "memory: $(awk '/MemTotal|MemAvailable/ {printf "%s %d MiB; ", $1, $2/1024}' /proc/meminfo 2>/dev/null)cgroup limit $(head -qn 1 /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory/memory.limit_in_bytes 2>/dev/null | head -n 1), cpus $(nproc 2>/dev/null)"

# A full runner disk surfaces later as unrelated errors, so name it up front. Warns only.
min_free_gib="${GW_PREFLIGHT_MIN_FREE_GIB:-15}"
if [[ ! "$min_free_gib" =~ ^[0-9]{1,6}$ ]]; then
    log_warn "GW_PREFLIGHT_MIN_FREE_GIB is not a whole number; using 15"
    min_free_gib=15
fi
for dir in "${CI_PROJECT_DIR:-$GW_ROOT}" "${TMPDIR:-/tmp}"; do
    free_kib="$(df -Pk "$dir" 2>/dev/null | awk 'NR == 2 { print $4 }')" || free_kib=""
    if [[ ! "$free_kib" =~ ^[0-9]+$ ]]; then
        log_warn "free disk space of $dir could not be read"
    elif ((free_kib < 10#$min_free_gib * 1048576)); then
        log_warn "low disk space: $((free_kib / 1048576)) GiB free for $dir, below $min_free_gib GiB; clear the disk of the runner (docs/dev/ci.md#preflight)"
    fi
done

first_version() { grep -Eo "${VERSION_RE:-[0-9]+\.[0-9]+\.[0-9]+}" | head -n 1 || true; }

# True when version $1 is at least $2 (dotted numbers, shorter ones padded by sort -V).
version_at_least() { [[ "$(printf '%s\n%s\n' "$2" "$1" | sort -V | head -n 1)" == "$2" ]]; }

# Sets BIN (command that must exist), PROBE (command printing the version), WANT (expected
# version, empty when unpinned), MIN (lowest accepted version, empty when none; a lower or
# unreadable version always fails) and VERSION_RE (the version pattern) for a tool name.
describe_tool() {
    BIN="$1" PROBE="" WANT="" MIN="" VERSION_RE="[0-9]+\.[0-9]+\.[0-9]+"
    case "$1" in
        rust | rustc)
            BIN=rustc PROBE="rustc --version"
            WANT="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml)"
            ;;
        cargo) PROBE="cargo --version" ;;
        node)
            PROBE="node --version"
            WANT="$(tr -d '[:space:]' <.node-version)"
            ;;
        pnpm)
            PROBE="pnpm --version"
            WANT="$(sed -n 's/.*"packageManager" *: *"pnpm@\([^"+]*\).*/\1/p' web/package.json)"
            ;;
        just) PROBE="just --version" WANT="$JUST_VERSION" ;;
        cargo-nextest) PROBE="cargo-nextest nextest --version" WANT="$NEXTEST_VERSION" ;;
        cargo-deny) PROBE="cargo-deny --version" WANT="$DENY_VERSION" ;;
        # cargo subcommand binaries expect their subcommand name as the first argument.
        cargo-llvm-cov) PROBE="cargo-llvm-cov llvm-cov --version" WANT="$LLVM_COV_VERSION" ;;
        git-cliff) PROBE="git-cliff --version" WANT="$GIT_CLIFF_VERSION" ;;
        cargo-zigbuild) PROBE="cargo-zigbuild --version" WANT="$ZIGBUILD_VERSION" ;;
        zig) PROBE="zig version" WANT="$ZIG_VERSION" ;;
        # cargo-auditable prints the cargo version, so only its presence is checked.
        cargo-auditable) PROBE="cargo-auditable auditable --version" ;;
        cargo-cyclonedx) PROBE="cargo-cyclonedx cyclonedx --version" WANT="$CYCLONEDX_VERSION" ;;
        osv-scanner) PROBE="osv-scanner --version" WANT="$OSV_SCANNER_VERSION" ;;
        nfpm) PROBE="nfpm --version" WANT="$NFPM_VERSION" ;;
        # makensis prints "v3.13"; below NSIS_MIN_VERSION the installers would run elevated with the
        # plugins temp dir race (CVE-2025-43715), so no pipeline may build with it.
        makensis)
            PROBE="makensis -VERSION" WANT="$NSIS_VERSION" MIN="$NSIS_MIN_VERSION"
            VERSION_RE="[0-9]+\.[0-9]+(\.[0-9]+)?"
            ;;
        minisign) PROBE="minisign -v" WANT="$MINISIGN_VERSION" ;;
        *) PROBE="" ;;
    esac
}

failures=0
mismatches=0

check_tool() {
    local tool="$1" got="" want_cmp

    describe_tool "$tool"
    if ! command -v "$BIN" >/dev/null 2>&1; then
        log_error "tool '$tool' ($BIN) is not available in $IMAGE; rebuild or update the image to include it"
        failures=$((failures + 1))
        return
    fi

    if [[ -z "$PROBE" ]]; then
        log_ok "$tool present"
        return
    fi

    if ! got="$($PROBE 2>&1 | first_version)" || [[ -z "$got" ]]; then
        # A probe that prints nothing parseable still proves the tool runs when it exits 0.
        if ! $PROBE >/dev/null 2>&1; then
            log_error "tool '$tool' is present but '$PROBE' failed"
            failures=$((failures + 1))
            return
        fi
        if [[ -n "$MIN" ]]; then
            log_error "tool '$tool' version could not be read; $MIN or newer is required"
            failures=$((failures + 1))
            return
        fi
        log_warn "tool '$tool' present, version not detected"
        return
    fi

    if [[ -n "$MIN" ]] && ! version_at_least "$got" "$MIN"; then
        log_error "tool '$tool' is $got in $IMAGE, $MIN or newer is required"
        failures=$((failures + 1))
        return
    fi

    want_cmp="$WANT"
    if [[ "$tool" == "node" ]]; then
        # Node is matched on the major version; the image ships the distro build.
        want_cmp="${WANT#v}"
        want_cmp="${want_cmp%%.*}"
        local got_cmp="${got%%.*}"
        [[ "$got_cmp" == "$want_cmp" ]] && { log_ok "$tool $got"; return; }
        WANT="$want_cmp.x"
    elif [[ -z "$WANT" || "$got" == "$WANT" ]]; then
        log_ok "$tool $got"
        return
    fi

    mismatches=$((mismatches + 1))
    if [[ "$GW_PREFLIGHT_STRICT" == "1" ]]; then
        log_error "tool '$tool' is $got in $IMAGE, expected $WANT"
        failures=$((failures + 1))
    else
        log_warn "tool '$tool' is $got in $IMAGE, expected $WANT"
    fi
}

for tool in "$@"; do
    check_tool "$tool"
done

if ((failures > 0)); then
    die "preflight failed: $failures problem(s) with tools in $IMAGE"
fi
if ((mismatches > 0)); then
    log_warn "preflight passed with $mismatches version mismatch(es)"
fi
