#!/usr/bin/env bash
# Stamps the release version into the working tree without committing it: Cargo.toml and
# Cargo.lock keep `0.0.0` in git, and build jobs rewrite them before compiling.
#
# Usage: scripts/ci/set-version.sh [<version>]
#   version  semantic version, for example 1.4.0, 1.4.0-rc.1 or 0.0.0-dev+abc123456789
#
# Without an argument the version is, in order: $GW_VERSION, the first line of the VERSION
# file in the repository root (written by the release preparation job), or
# 0.0.0-dev+<short commit hash> for develop and merge request pipelines.
#
# Rewrites: [workspace.package] version in Cargo.toml, the matching workspace crate entries in
# Cargo.lock (so `--locked` still passes) and "version" in web/package.json (edited in place). Exports
# GAMEWEAVER_VERSION; when GW_VERSION_ENV_FILE is set, also writes GAMEWEAVER_VERSION=<version>
# to that file. Source the script and call `set_version` to keep the export in the caller.
#
# Exit: 0 stamped; 1 invalid version, a file that does not hold the expected version, or a
# missing tool.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly SEMVER_PATTERN='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$'

resolve_version() {
    if [[ -n "${1:-}" ]]; then
        printf '%s' "$1"
    elif [[ -n "${GW_VERSION:-}" ]]; then
        printf '%s' "$GW_VERSION"
    elif [[ -f "$GW_ROOT/VERSION" ]]; then
        head -n 1 "$GW_ROOT/VERSION" | tr -d '[:space:]'
    else
        printf '0.0.0-dev+%s' "$(git -C "$GW_ROOT" rev-parse --short=12 HEAD)"
    fi
}

# Replaces the workspace version in Cargo.toml and returns the version it replaced.
rewrite_cargo_toml() {
    local version="$1" file="$GW_ROOT/Cargo.toml" tmp
    tmp="$(mktemp)"
    awk -v new="$version" '
        /^\[/ { in_pkg = ($0 == "[workspace.package]") }
        in_pkg && !done && /^version[[:space:]]*=/ {
            match($0, /"[^"]*"/)
            old = substr($0, RSTART + 1, RLENGTH - 2)
            print "version = \"" new "\""
            done = 1
            next
        }
        { print }
        END { if (!done) exit 3; print old > "/dev/stderr" }
    ' "$file" >"$tmp" 2>"$tmp.old" || { rm -f "$tmp" "$tmp.old"; die "no [workspace.package] version in Cargo.toml"; }
    cat "$tmp" >"$file"
    OLD_VERSION="$(cat "$tmp.old")"
    rm -f "$tmp" "$tmp.old"
}

# Workspace crates are the Cargo.lock packages without a source line.
rewrite_cargo_lock() {
    local old="$1" new="$2" file="$GW_ROOT/Cargo.lock" tmp
    tmp="$(mktemp)"
    awk -v old="$old" -v new="$new" '
        function flush(source_follows) {
            if (held != "") {
                if (!source_follows && name ~ /^gw-/ && held == "version = \"" old "\"") { print "version = \"" new "\""; changed++ }
                else print held
                held = ""
            }
        }
        /^name = "/ { name = $0; sub(/^name = "/, "", name); sub(/"$/, "", name) }
        {
            if (held != "") flush($0 ~ /^(source|checksum) =/)
            if ($0 ~ /^version = "/ && name ~ /^gw-/) { held = $0; next }
            print
        }
        END { flush(0); if (!changed) exit 3 }
    ' "$file" >"$tmp" || { rm -f "$tmp"; die "no workspace crate with version $old in Cargo.lock"; }
    cat "$tmp" >"$file"
    rm -f "$tmp"
}

# Replaces the top-level "version" of web/package.json (a plain edit: pnpm version refuses a dirty tree).
rewrite_package_json() {
    local file="$GW_ROOT/web/package.json" tmp
    tmp="$(mktemp)"
    awk -v new="$1" '
        !done && /^\t"version": "/ { sub(/"version": "[^"]*"/, "\"version\": \"" new "\""); done = 1 }
        { print }
        END { if (!done) exit 3 }
    ' "$file" >"$tmp" || { rm -f "$tmp"; die "no top-level version in web/package.json"; }
    cat "$tmp" >"$file"
    rm -f "$tmp"
}

set_version() {
    local version
    version="$(resolve_version "${1:-}")"
    [[ "$version" =~ $SEMVER_PATTERN ]] || die "not a semantic version: '$version'"

    rewrite_cargo_toml "$version"
    if [[ "$OLD_VERSION" != "$version" ]]; then
        rewrite_cargo_lock "$OLD_VERSION" "$version"
    fi
    rewrite_package_json "$version"

    export GAMEWEAVER_VERSION="$version"
    if [[ -n "${GW_VERSION_ENV_FILE:-}" ]]; then
        printf 'GAMEWEAVER_VERSION=%s\n' "$version" >"$GW_VERSION_ENV_FILE"
    fi
    log_ok "version $version"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    set_version "$@"
fi
