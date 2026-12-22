#!/usr/bin/env bash
# Creates the annotated release tag v<version> on the pipeline commit and pushes it over https with
# the job token. Run by release:publish after every file is uploaded, before the release is made.
#
# Usage: scripts/ci/create-tag.sh [--dry-run]
#   --dry-run  print the tag and the push instead of running them (same as GW_DRY_RUN=1); nothing
#              is fetched or pushed
#
# Idempotent: when the remote already has the tag on the same commit the script succeeds without
# a push; on another commit it fails. A push that fails is checked again, so a concurrent run that
# pushed the same tag counts as success.
#
# The push authenticates as gitlab-ci-token with CI_JOB_TOKEN through a one-shot git credential
# helper that reads the variable from the environment: the token is never in a URL, an argument
# or the log. It needs the project setting that lets job tokens push (ci_push_repository_for_job_token_allowed)
# and a protected tag rule v* whose "allowed to create" includes the role of the user who merges to
# main, because the job token acts as that user (docs/dev/release.md#publishing).
#
# Env:
#   VERSION file or GW_VERSION   the release version (X.Y.Z or X.Y.Z-<pre>, no snapshots)
#   CI_COMMIT_SHA                the commit to tag
#   CI_SERVER_URL, CI_PROJECT_PATH   the remote (https://<server>/<path>.git); GW_GIT_REMOTE
#                                overrides it (an https URL without credentials, or file:// in tests)
#   CI_JOB_TOKEN                 push credential (not used for file:// remotes)
#   GITLAB_USER_NAME, GITLAB_USER_EMAIL   tagger; default "Gameweaver release"
#   GW_REPO                      repository to tag in; default the repository root
#   GW_DRY_RUN                   1 prints instead of tagging
# Exit: 0 tagged, already tagged, or skipped on a main pipeline without VERSION; 1 a failed check,
#   a tag on another commit, or a refused push.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"

# shellcheck disable=SC2016 # expanded by the shell git starts for the helper, not here
readonly CREDENTIAL_HELPER='!f() { test "$1" = get || exit 0; printf "username=gitlab-ci-token\npassword=%s\n" "$CI_JOB_TOKEN"; }; f'

usage() { die "usage: scripts/ci/create-tag.sh [--dry-run]"; }

remote_url() {
    local url="${GW_GIT_REMOTE:-}"
    if [[ -z "$url" ]]; then
        [[ -n "${CI_SERVER_URL:-}" && -n "${CI_PROJECT_PATH:-}" ]] || die "set CI_SERVER_URL and CI_PROJECT_PATH, or GW_GIT_REMOTE"
        url="${CI_SERVER_URL%/}/$CI_PROJECT_PATH.git"
    fi
    [[ "$url" =~ ^https://[a-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~-]+)+\.git$ || "$url" =~ ^file:///[A-Za-z0-9._~/:-]+$ ]] ||
        die "the remote must be an https URL without credentials, query or fragment (or file:// in tests)"
    printf '%s' "$url"
}

# git with the job token helper only; no other helper, prompt or askpass can answer.
remote_git() {
    GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/bin/false SSH_ASKPASS=/bin/false \
        git -C "$REPO" -c credential.helper= -c "credential.helper=$CREDENTIAL_HELPER" "$@"
}

# The commit the remote tag points at (peeled), or nothing.
remote_tag_commit() {
    local out
    out="$(remote_git ls-remote "$URL" "refs/tags/$TAG" "refs/tags/$TAG^{}")" || die "could not list the tags of the remote"
    awk -v t="refs/tags/$TAG" '$2 == t "^{}" { peeled = $1 } $2 == t { direct = $1 } END { print (peeled != "" ? peeled : direct) }' <<<"$out"
}

main() {
    local dry="${GW_DRY_RUN:-0}"
    case "${1:-}" in
        --dry-run) dry=1 ;;
        "") ;;
        *) usage ;;
    esac
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    require_cmd git

    local version sha
    version="$(package_version)"
    is_dev_snapshot "$version" && die "develop snapshots are not tagged"
    TAG="v$version"
    sha="${CI_COMMIT_SHA:-}"
    [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || die "CI_COMMIT_SHA must be a full commit hash"
    REPO="${GW_REPO:-$GW_ROOT}"
    URL="$(remote_url)"
    local name="${GITLAB_USER_NAME:-Gameweaver release}" email="${GITLAB_USER_EMAIL:-release@invalid}"

    if [[ "$dry" == 1 ]]; then
        printf '[dry-run] git tag -a %s -m "Gameweaver %s" %s (tagger %s)\n' "$TAG" "$version" "$sha" "$name" >&2
        printf '[dry-run] git push %s refs/tags/%s\n' "$URL" "$TAG" >&2
        return 0
    fi
    git -C "$REPO" cat-file -e "$sha^{commit}" 2>/dev/null || die "commit $sha is not in $REPO"

    local remote
    remote="$(remote_tag_commit)"
    if [[ -n "$remote" ]]; then
        [[ "$remote" == "$sha" ]] || die "$TAG already exists on ${remote:0:12}, not on ${sha:0:12}; release tags are never moved"
        log_skip "$TAG already exists on ${sha:0:12}"
        return 0
    fi

    local local_commit
    if local_commit="$(git -C "$REPO" rev-parse -q --verify "refs/tags/$TAG^{commit}")"; then
        [[ "$local_commit" == "$sha" ]] || die "a local tag $TAG points at ${local_commit:0:12}, not ${sha:0:12}"
        log_info "reusing the local tag $TAG"
    else
        git -C "$REPO" -c "user.name=$name" -c "user.email=$email" tag -a "$TAG" -m "Gameweaver $version" "$sha" ||
            die "could not create $TAG"
    fi

    if remote_git push --no-verify "$URL" "refs/tags/$TAG:refs/tags/$TAG"; then
        log_ok "pushed $TAG on ${sha:0:12}"
        return 0
    fi
    remote="$(remote_tag_commit)"
    if [[ "$remote" == "$sha" ]]; then
        log_ok "$TAG is on ${sha:0:12} (pushed concurrently)"
        return 0
    fi
    die "pushing $TAG was refused: check that job tokens may push and that the protected tag rule v* allows the merging role (docs/dev/release.md#publishing)"
}

main "$@"
