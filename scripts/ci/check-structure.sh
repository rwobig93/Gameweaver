#!/bin/sh
# Verifies that repository files follow the structure rules in docs/dev/conventions.md.
# Runs from any directory, needs no network, and prints every violation before failing.
set -eu

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"

failures=0

# Tracked files plus untracked files that are not ignored, so the check also covers work in progress.
files="$(git ls-files --cached --others --exclude-standard)"

# Root files allowed by the project layout; anything else belongs in a directory.
root_allowlist="
.editorconfig
.gitattributes
.gitignore
.gitlab-ci.yml
.node-version
AGENTS.md
CONTRIBUTING.md
Cargo.lock
Cargo.toml
LICENSE
README.md
SECURITY.md
clippy.toml
cliff.toml
deny.toml
justfile
osv-scanner.toml
rust-toolchain.toml
rustfmt.toml
"

check_root_files() {
    printf '%s\n' "$files" | while IFS= read -r path; do
        case "$path" in
        '' | */*) continue ;;
        esac
        if ! printf '%s' "$root_allowlist" | grep -Fxq -- "$path"; then
            printf '%s\n' "$path"
        fi
    done
}

check_ci_script_placement() {
    ci_files="$(printf '%s\n' "$files" | grep -E '^(\.gitlab-ci\.yml|\.gitlab/ci/.*)$' || true)"
    [ -n "$ci_files" ] || return 0
    printf '%s\n' "$ci_files" | while IFS= read -r ci_file; do
        [ -f "$ci_file" ] || continue
        grep -oE 'scripts/[A-Za-z0-9._-]+\.(sh|ps1)' "$ci_file" | sort -u | while IFS= read -r script; do
            printf '%s (referenced from %s)\n' "$script" "$ci_file"
        done
    done
}

check_temp_committed() {
    git ls-files --cached -- temp
}

check_em_dash() {
    dash="$(printf '\342\200\224')"
    printf '%s\n' "$files" | grep -E '^docs/.*\.md$' | while IFS= read -r doc; do
        [ -f "$doc" ] || continue
        if grep -Fq -- "$dash" "$doc"; then
            printf '%s\n' "$doc"
        fi
    done
}

check_crate_names() {
    printf '%s\n' "$files" | grep -E '^crates/[^/]+/' | cut -d/ -f2 | sort -u | grep -vE '^gw-[a-z0-9-]+$' || true
}

check_unsafe_allow() {
    printf '%s\n' "$files" | grep -E '\.rs$' | while IFS= read -r source; do
        [ -f "$source" ] || continue
        case "$source" in
        crates/gw-woven/* | crates/gw-shim/* | crates/gw-common/*) continue ;;
        esac
        if grep -Eq '#!?\[allow\([^]]*unsafe_code' "$source"; then
            printf '%s\n' "$source"
        fi
    done
}

# Each crate links one integration test binary: every test file is a module of tests/it/main.rs.
check_test_layout() {
    printf '%s\n' "$files" | grep -E '^crates/[^/]+/tests/([^/]+\.rs|[^/]+/main\.rs)$' |
        grep -vE '^crates/[^/]+/tests/it/main\.rs$' || true
}

# Subshell pipelines cannot update counters, so each check reports through its output.
run_check() {
    offenders="$("$1")"
    if [ -n "$offenders" ]; then
        printf '%s\n' "$offenders" | while IFS= read -r item; do
            printf '[fail] %s: %s\n       rule: %s\n' "$2" "$item" "$3" >&2
        done
        failures=$((failures + 1))
    fi
}

run_check check_root_files "file at repository root outside the allowlist" \
    "place files in the matching directory (docs/dev/conventions.md, Project structure); new root files need an allowlist entry"
run_check check_ci_script_placement "pipeline script in root scripts/" \
    "scripts used by the pipeline live in scripts/ci/; root scripts/ is for human-run scripts"
run_check check_temp_committed "committed path under temp/" \
    "temp/ is local-only and never committed"
run_check check_em_dash "em dash in documentation" \
    "use '-' instead of an em dash in docs/"
run_check check_crate_names "crate directory not named gw-*" \
    "crates live under crates/gw-<name>/"
run_check check_unsafe_allow "unsafe_code allowed outside the FFI crates" \
    "only crates/gw-woven, crates/gw-shim and crates/gw-common may allow unsafe_code"
run_check check_test_layout "integration test outside tests/it/" \
    "integration tests are modules of crates/<crate>/tests/it/main.rs, one test binary per crate (docs/dev/testing.md, Integration test layout)"

if [ "$failures" -gt 0 ]; then
    printf '[fail] structure check found %s violated rule(s)\n' "$failures" >&2
    exit 1
fi
printf '[ ok ] structure check passed\n'
