#!/usr/bin/env bash
# Shared helpers for repository scripts. Source this file; do not execute it.
# Enables strict mode, exports the build environment and provides log helpers.

set -euo pipefail

# Off unless a caller that keeps its target directory asks for it (the fast mode of ci-ready.sh).
export CARGO_INCREMENTAL="${GW_CARGO_INCREMENTAL:-0}"
export CARGO_TERM_COLOR=always

# Absolute path of the repository root, resolved from this file's location.
GW_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export GW_ROOT

log_info() { printf '\033[36m[info]\033[0m %s\n' "$*"; }
log_ok() { printf '\033[32m[ ok ]\033[0m %s\n' "$*"; }
log_skip() { printf '\033[90m[skip]\033[0m %s\n' "$*"; }
log_warn() { printf '\033[33m[warn]\033[0m %s\n' "$*" >&2; }
log_error() { printf '\033[31m[fail]\033[0m %s\n' "$*" >&2; }

die() {
    log_error "$*"
    exit 1
}

# Fails with a clear message when a command is not on PATH.
require_cmd() {
    command -v "$1" >/dev/null 2>&1 || die "missing required command: $1"
}

# The value of KEY in ci/image-pins.env.
image_pin() {
    local image
    image="$(sed -n "s/^$1=//p" "$GW_ROOT/ci/image-pins.env")"
    [[ -n "$image" ]] || die "ci/image-pins.env has no $1"
    printf '%s' "$image"
}

# Installs pnpm at the version web/package.json names; the browser image ships only Node and npm.
ensure_pnpm() {
    local want
    want="$(sed -n 's/.*"packageManager" *: *"pnpm@\([^"+]*\).*/\1/p' "$GW_ROOT/web/package.json")"
    [[ -n "$want" ]] || die "web/package.json names no pnpm version"
    if [[ "$(pnpm --version 2>/dev/null || true)" != "$want" ]]; then
        npm install --global --no-fund --no-audit "pnpm@$want"
    fi
}

# Logs the peak memory the job's cgroup reached (cgroup v2, else v1), to size CARGO_BUILD_JOBS.
log_peak_memory() {
    local file bytes
    for file in /sys/fs/cgroup/memory.peak /sys/fs/cgroup/memory/memory.max_usage_in_bytes; do
        if bytes="$(cat "$file" 2>/dev/null)" && [[ "$bytes" =~ ^[0-9]+$ ]]; then
            log_info "peak memory of the job cgroup: $((bytes / 1048576)) MiB"
            return 0
        fi
    done
    log_info "peak memory of the job cgroup: unavailable"
}
