#!/usr/bin/env bash
# Keeps the cargo and pnpm caches bounded so runner and developer storage does not grow over time.
# The cache keys in .gitlab/ci/templates.yml are stable, so each save replaces the previous
# entry; this script keeps that entry to what the next job can reuse.
#
# Usage: scripts/ci/ci-cache.sh <command>
#   cargo-prepare  before the build (.rust-host-toolchain): prints the restored cache size; when
#                  the job saves the cache, starts target/ clean if it was built by another
#                  toolchain or other profile settings, or its generation is older than
#                  GW_CACHE_MAX_AGE_DAYS
#   cargo-prune    before the cache is saved (.cargo-cache after_script): when the job saves the
#                  cache, drops what every pipeline rebuilds (workspace crates' libraries, test
#                  and binary outputs, build script runs, incremental data, test scratch files,
#                  extracted registry sources) and downloaded crates Cargo.lock no longer lists,
#                  printing the sizes before and after
#   pnpm-prune     before the cache is saved (.pnpm-cache after_script): when the job saves the
#                  cache, runs pnpm store prune and prints the store size
#   incremental-prune
#                  before a local ci-ready run (ci-ready.sh): when the target directory is larger
#                  than GW_TARGET_LIMIT_GB, deletes its incremental folders, which nothing else does
#
# Env:
#   CARGO_CACHE_POLICY     the job's cargo cache policy; only pull-push changes files
#   PNPM_CACHE_POLICY      the job's pnpm cache policy; only pull-push changes files
#   CARGO_TARGET_DIR       target directory, default target/
#   CARGO_HOME             cargo home holding registry/ and git/, default ~/.cargo
#   PNPM_STORE_DIR         pnpm store, default .cache/pnpm
#   GW_CACHE_MAX_AGE_DAYS  target generation age that forces a clean start, default 14
#   GW_TARGET_LIMIT_GB     target directory size (GiB) above which incremental-prune deletes,
#                          default 30
#
# Workspace crates always rebuild in CI: cargo checks path packages by source file mtimes,
# and a fresh checkout makes every source newer than the cached outputs. Their outputs are
# therefore dropped instead of cached.
#
# Exit: 0 done or nothing to do; 1 bad arguments or a failed clean start.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

target_dir="${CARGO_TARGET_DIR:-$GW_ROOT/target}"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
pnpm_store="${PNPM_STORE_DIR:-$GW_ROOT/.cache/pnpm}"
stamp="$target_dir/.gw-cache-stamp"
max_age_days="${GW_CACHE_MAX_AGE_DAYS:-14}"
[[ "$max_age_days" =~ ^[0-9]+$ ]] || die "GW_CACHE_MAX_AGE_DAYS must be a whole number of days"

saving() { [[ "${1:-pull}" == "pull-push" ]]; }

size_of() {
    if [[ -e "$1" ]]; then du -sh "$1" 2>/dev/null | cut -f1; else echo 0; fi
}

# Hash of everything that changes every compiled unit's fingerprint: the toolchain and the
# profile and flag variables. CARGO_BUILD_JOBS is left out because it does not.
settings_fingerprint() {
    {
        rustc -vV
        cargo -V
        env | grep -E '^(CARGO_PROFILE_[A-Z0-9_]+|RUSTFLAGS|RUSTDOCFLAGS|CARGO_ENCODED_RUSTFLAGS|CARGO_BUILD_RUSTFLAGS|CARGO_BUILD_TARGET|CARGO_TARGET_KEY)=' | sort || true
    } | sha256sum | cut -d' ' -f1
}

# Removes the target directory's contents but not the directory, which may be a mount point.
clear_target() {
    [[ -n "$target_dir" && "$target_dir" != "/" ]] || die "refusing to clear target directory '$target_dir'"
    find "$target_dir" -mindepth 1 -maxdepth 1 -exec rm -rf {} +
}

cargo_prepare() {
    log_info "cargo cache restored: target $(size_of "$target_dir"), registry $(size_of "$cargo_home/registry")"
    saving "${CARGO_CACHE_POLICY:-pull}" || return 0
    require_cmd rustc

    local want have="" created="" now reason=""
    want="$(settings_fingerprint)"
    now="$(date +%s)"
    if [[ -f "$stamp" ]]; then
        created="$(sed -n 's/^created=//p' "$stamp")"
        have="$(sed -n 's/^settings=//p' "$stamp")"
        if [[ "$have" != "$want" ]]; then
            reason="it was built by another toolchain or other profile settings"
        elif ! [[ "$created" =~ ^[0-9]+$ ]] || ((now - created > max_age_days * 86400)); then
            reason="its generation is older than $max_age_days days"
        fi
    elif [[ -d "$target_dir" && -n "$(ls -A "$target_dir" 2>/dev/null)" ]]; then
        reason="it has no cache stamp"
    fi

    if [[ -n "$reason" ]]; then
        log_info "cargo cache: starting target clean because $reason"
        clear_target
    fi
    if [[ -n "$reason" || ! -f "$stamp" ]]; then
        created="$now"
    fi
    mkdir -p "$target_dir"
    printf 'created=%s\nsettings=%s\n' "$created" "$want" >"$stamp"
}

# Package names of the workspace members (crates/*).
workspace_packages() {
    local manifest
    for manifest in "$GW_ROOT"/crates/*/Cargo.toml; do
        awk '/^\[/ { section = $0 } section == "[package]" && /^name *=/ { gsub(/.*= *"|".*/, ""); print; exit }' "$manifest"
    done
}

# Drops workspace outputs from one profile directory (target/debug, target/<triple>/debug,
# target/llvm-cov-target/debug and so on).
#   Current cargo layout: every unit lives in build/<package>/<hash>/ (fingerprint/ and out/
#   with the libraries, test binaries and build script output), so a workspace package's
#   units are the directory build/<package>.
#   Older layout (deps/, .fingerprint/, build/<package>-<hash>): a unit's dep-info in deps/
#   lists its sources, relative to the workspace (crates/...) or absolute under it for
#   workspace units and in the cargo registry for dependencies.
prune_profile_dir() {
    local dir="$1" name depinfo stem
    rm -rf "$dir/incremental" "$dir/examples"
    # Top-level files are the workspace outputs cargo copies out of the unit directories.
    find "$dir" -mindepth 1 -maxdepth 1 -type f ! -name '.cargo-*' -exec rm -f {} +
    while IFS= read -r name; do
        [[ -n "$name" ]] || continue
        rm -rf "${dir:?}/build/$name" "$dir/build/$name"-* "$dir/.fingerprint/$name"-*
    done < <(workspace_packages)
    for depinfo in "$dir"/deps/*.d; do
        [[ -f "$depinfo" ]] || continue
        if grep -qE '(^| )crates/' "$depinfo" || grep -qF "$GW_ROOT/crates/" "$depinfo"; then
            stem="${depinfo%.d}"
            rm -f "$stem" "$stem".* "$(dirname "$stem")/lib$(basename "$stem")".*
        fi
    done
}

prune_target() {
    [[ -d "$target_dir" ]] || return 0
    local lock
    # Every profile directory holds cargo's .cargo-lock file.
    while IFS= read -r lock; do
        prune_profile_dir "$(dirname "$lock")"
    done < <(find "$target_dir" -maxdepth 4 -type f -name .cargo-lock)
    # Test scratch files (CARGO_TARGET_TMPDIR), coverage profiles and leftover archives. Reports
    # under nextest/ and coverage/ stay: artifacts are uploaded after the cache is saved.
    rm -rf "$target_dir/tmp" "$target_dir"/nextest-archive*
    find "$target_dir" -name '*.profraw' -type f -exec rm -f {} +
}

# Keeps the downloaded .crate files Cargo.lock lists and the index; sources are extracted again
# from the .crate files on the next build.
prune_registry() {
    local registry="$cargo_home/registry" keep
    rm -rf "$registry/src" "$cargo_home/git/checkouts"
    [[ -d "$registry/cache" && -f Cargo.lock ]] || return 0
    keep="$(mktemp)"
    awk '/^\[\[package\]\]/ { name = ""; version = "" }
        /^name = / { name = $3 }
        /^version = / { version = $3 }
        /^source = "registry\+/ { gsub(/"/, "", name); gsub(/"/, "", version); print name "-" version ".crate" }' \
        Cargo.lock >"$keep"
    find "$registry/cache" -type f -name '*.crate' |
        awk -v keep="$keep" 'BEGIN { while ((getline line < keep) > 0) wanted[line] = 1 }
            { file = $0; sub(/.*\//, "", file); if (!(file in wanted)) print }' |
        while IFS= read -r crate; do rm -f "$crate"; done
    rm -f "$keep"
}

cargo_prune() {
    saving "${CARGO_CACHE_POLICY:-pull}" || return 0
    local target_before registry_before
    target_before="$(size_of "$target_dir")"
    registry_before="$(size_of "$cargo_home/registry")"
    prune_target
    prune_registry
    log_info "cargo cache saved: target $target_before -> $(size_of "$target_dir"), registry $registry_before -> $(size_of "$cargo_home/registry")"
}

pnpm_prune() {
    saving "${PNPM_CACHE_POLICY:-pull}" || return 0
    local before
    before="$(size_of "$pnpm_store")"
    (cd web && pnpm store prune) || log_warn "pnpm store prune failed; the store is saved unpruned"
    log_info "pnpm cache saved: store $before -> $(size_of "$pnpm_store")"
}

incremental_prune() {
    [[ -d "$target_dir" ]] || return 0
    local limit="${GW_TARGET_LIMIT_GB:-30}" used
    [[ "$limit" =~ ^[0-9]{1,6}$ ]] || die "GW_TARGET_LIMIT_GB must be a whole number of GiB"
    used="$(du -sk "$target_dir" | cut -f1)"
    ((used > 10#$limit * 1048576)) || return 0
    log_info "cargo target is $((used / 1048576)) GiB, above $limit GiB: deleting the incremental folders"
    # <profile>/, <triple>/<profile>/ and llvm-cov-target/<triple>/<profile>/.
    find "$target_dir" -mindepth 2 -maxdepth 4 -type d -name incremental -prune -exec rm -rf {} +
    log_info "cargo target is now $(size_of "$target_dir")"
}

case "${1:-}" in
    cargo-prepare) cargo_prepare ;;
    cargo-prune) cargo_prune ;;
    pnpm-prune) pnpm_prune ;;
    incremental-prune) incremental_prune ;;
    *) die "usage: ci-cache.sh cargo-prepare | cargo-prune | pnpm-prune | incremental-prune" ;;
esac
