#!/usr/bin/env bash
# Mirrors main, develop and every v* tag from GitLab to GitHub. Run by mirror:github on pushes to
# main and develop and on schedules. Other branches are never pushed.
#
# Usage: scripts/ci/mirror-github.sh [--dry-run]
#   --dry-run  print the pushes instead of running them (same as GW_DRY_RUN=1); nothing is sent and
#              no token is needed
#
# The refs are the ones the checkout fetched from GitLab (refs/remotes/origin/* and refs/tags/*), so
# one run brings both branches up to date whichever of them started the pipeline. It needs the full
# history. Tags are pushed as the existing objects and never created here. Fast-forward only: a
# branch that diverged, a tag that differs or a workflow file fails the run before anything is
# pushed (scripts/lib/github.sh, docs/dev/ci.md#github-mirror). A branch on which GitHub is already
# ahead with commits GitLab has is skipped. Refs missing on GitLab are not deleted on GitHub. Safe to
# rerun.
#
# Env: WT_GITHUB_MIRROR_TOKEN, GW_GITHUB_REPOSITORY, GW_REPO, GW_DRY_RUN (scripts/lib/github.sh)
# Exit: 0 GitHub has every ref, or a dry run; 1 a failed check or a refused push.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/github.sh
source "$GW_ROOT/scripts/lib/github.sh"

main() {
    local dry="${GW_DRY_RUN:-0}"
    case "${1:-}" in
        --dry-run) dry=1 ;;
        "") ;;
        *) die "usage: scripts/ci/mirror-github.sh [--dry-run]" ;;
    esac
    cd "$GW_ROOT" || exit 1
    trap github_cleanup EXIT
    github_init "$dry"
    github_check_access

    local tags ref refs=(refs/heads/main refs/heads/develop)
    tags="$(github_git -C "$GITHUB_CHECKOUT" for-each-ref --sort=version:refname --format='%(refname)' 'refs/tags/v*')" ||
        die "could not list the tags of $GITHUB_CHECKOUT"
    while IFS= read -r ref; do
        if [[ -n "$ref" ]]; then refs+=("$ref"); fi
    done <<<"$tags"
    github_push_refs "${refs[@]}"
    log_ok "$GW_GITHUB_REPOSITORY: main, develop and $((${#refs[@]} - 2)) tag(s) checked"
}

main "$@"
