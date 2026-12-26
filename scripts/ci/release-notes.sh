#!/usr/bin/env bash
# Writes the release notes of the next version and the full changelog.
#
# Usage: scripts/ci/release-notes.sh [<version>]
#   version  next version without the leading v; default is the first line of VERSION
#
# Env:
#   GW_REPO         repository to inspect; default is this repository
#   GW_OUT_DIR      directory with VERSION that receives the files; default is the repository root
#   CI_PROJECT_URL  project page (https) the commit links point at; without one, or when it is not a
#                   plain https URL, the entries show the short commit hash without a link
#
# Writes RELEASE_NOTES.md (commits since the latest release, without a title) and CHANGELOG.md
# (every release, newest first). cliff.toml defines the sections, the entries and their order; no
# API is called. When any commit since the latest release has an `Upgrade-Note:` footer,
# RELEASE_NOTES.md starts with an "Upgrade notes" section listing them. Commit text is untrusted:
# `<` is escaped and "](" broken up, so it can inject neither HTML nor a link.
# Exit: 0 written; 1 no version, an invalid version or a failed git-cliff run.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/release.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/release.sh"
# shellcheck source=../lib/project-url.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/project-url.sh"

readonly SEMVER_PATTERN='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

# Upgrade-Note footer values of the commits since the latest release tag, one per line.
upgrade_notes() {
    local latest range=HEAD
    latest="$(latest_release_tag "$REPO")"
    [[ -z "$latest" ]] || range="$latest..HEAD"
    git -C "$REPO" log "$range" --format='%(trailers:key=Upgrade-Note,valueonly,unfold=true)' |
        sed -e '/^[[:space:]]*$/d' -e 's/</\&lt;/g' -e $'s/](/]\xe2\x80\x8b(/g' -e 's/^/- /'
}

release_notes() {
    local version="${1:-}" out_dir notes
    REPO="${GW_REPO:-$GW_ROOT}"
    out_dir="${GW_OUT_DIR:-$GW_ROOT}"
    if [[ -z "$version" && -f "$out_dir/VERSION" ]]; then
        version="$(head -n 1 "$out_dir/VERSION" | tr -d '[:space:]')"
    fi
    [[ -n "$version" ]] || die "no version: pass one or run next-version.sh first"
    [[ "$version" =~ $SEMVER_PATTERN ]] || die "not a vX.Y.Z version: '$version'"
    git cliff --version >/dev/null 2>&1 || die "missing required command: git-cliff"

    local commit_url=""
    if [[ "${CI_PROJECT_URL:-}" =~ $GW_PROJECT_URL_PATTERN ]]; then
        commit_url="$CI_PROJECT_URL/-/commit/"
    elif [[ -n "${CI_PROJECT_URL:-}" ]]; then
        log_warn "CI_PROJECT_URL is not a plain https URL: the commits are not linked"
    fi
    # git-cliff names its configuration on every run.
    export RUST_LOG="${RUST_LOG:-warn}"
    local cliff=(git -C "$REPO" cliff --config "$GW_ROOT/cliff.toml" --offline --tag "v$version")

    mkdir -p "$out_dir"
    notes="$(mktemp)"
    trap 'rm -f "$notes"; trap - RETURN' RETURN

    GW_NOTES_COMMIT_URL="$commit_url" GW_NOTES_HEADING=0 "${cliff[@]}" --unreleased --strip all -o "$notes" ||
        die "git cliff failed for the release notes"
    GW_NOTES_COMMIT_URL="$commit_url" "${cliff[@]}" -o "$out_dir/CHANGELOG.md" || die "git cliff failed for the changelog"

    local upgrade
    upgrade="$(upgrade_notes)"
    {
        if [[ -n "$upgrade" ]]; then
            printf '## Upgrade notes\n\n%s\n\n' "$upgrade"
        fi
        printf '%s\n' "$(cat "$notes")"
    } >"$out_dir/RELEASE_NOTES.md"
    log_ok "release notes and changelog for v$version"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    release_notes "$@"
fi
