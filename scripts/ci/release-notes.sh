#!/usr/bin/env bash
# Writes the release notes of the next version and the full changelog.
#
# Usage: scripts/ci/release-notes.sh [<version>]
#   version  next version without the leading v; default is the first line of VERSION
#
# Env:
#   GW_REPO        repository to inspect; default is this repository
#   GW_OUT_DIR     directory with VERSION that receives the files; default is the repository root
#   GITLAB_TOKEN   optional read-only API token; with the GitLab CI variables CI_PROJECT_NAMESPACE,
#                  CI_PROJECT_NAME and CI_API_V4_URL the entries link their merge requests.
#                  Without it no API call is made
#
# Writes RELEASE_NOTES.md (commits since the latest release, without a title) and CHANGELOG.md
# (every release, newest first). Both come from cliff.toml. A commit with a `Release-Note:`
# footer shows that text instead of its subject. When any commit since the latest release has an
# `Upgrade-Note:` footer, RELEASE_NOTES.md starts with an "Upgrade notes" section listing them.
# Commit text is untrusted: `<` is escaped so it cannot inject HTML into the Markdown.
# Exit: 0 written; 1 no version, an invalid version or a failed git-cliff run.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/release.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/release.sh"

readonly SEMVER_PATTERN='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

# Upgrade-Note footer values of the commits since the latest release tag, one per line.
upgrade_notes() {
    local latest range=HEAD
    latest="$(latest_release_tag "$REPO")"
    [[ -z "$latest" ]] || range="$latest..HEAD"
    git -C "$REPO" log "$range" --format='%(trailers:key=Upgrade-Note,valueonly,unfold=true)' |
        sed -e '/^[[:space:]]*$/d' -e 's/</\&lt;/g' -e 's/^/- /'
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

    local -a cliff=(git -C "$REPO" cliff --config "$GW_ROOT/cliff.toml")
    if [[ -n "${GITLAB_TOKEN:-}" && -n "${CI_PROJECT_NAMESPACE:-}" && -n "${CI_PROJECT_NAME:-}" && -n "${CI_API_V4_URL:-}" ]]; then
        export GIT_CLIFF__REMOTE__GITLAB__OWNER="$CI_PROJECT_NAMESPACE" GIT_CLIFF__REMOTE__GITLAB__REPO="$CI_PROJECT_NAME" GIT_CLIFF__REMOTE__GITLAB__API_URL="$CI_API_V4_URL"
        log_info "linking merge requests through the GitLab API" >&2
    else
        unset GITLAB_TOKEN
    fi

    mkdir -p "$out_dir"
    notes="$(mktemp)"
    trap 'rm -f "$notes"; trap - RETURN' RETURN

    GW_NOTES_HEADING=0 "${cliff[@]}" --unreleased --tag "v$version" --strip all -o "$notes" 2>/dev/null ||
        die "git cliff failed for the release notes"
    "${cliff[@]}" --tag "v$version" -o "$out_dir/CHANGELOG.md" 2>/dev/null ||
        die "git cliff failed for the changelog"

    local upgrade
    upgrade="$(upgrade_notes)"
    {
        if [[ -n "$upgrade" ]]; then
            printf '## Upgrade notes\n\n%s\n\n' "$upgrade"
        fi
        cat "$notes"
    } >"$out_dir/RELEASE_NOTES.md"
    log_ok "release notes and changelog for v$version"
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    release_notes "$@"
fi
