#!/usr/bin/env bash
# GitHub client for the scripts that write to GitHub (mirror-github.sh, publish-github.sh): REST
# requests, release asset uploads and git pushes. Source this file after common.sh; do not execute it.
#
# Call `trap github_cleanup EXIT`, then github_init once, then the functions below. JSON is
# handled by json_query and json_build of gitlab.sh, which this file sources.
#
# Token: WT_GITHUB_MIRROR_TOKEN from the environment, a classic token that reaches every repository
# of its account, so the library confines what it is used for:
#   - it is never in an argument, a URL, a git remote or the log. curl reads it from a header file
#     in a private temporary directory (0700, file 0600); git gets it from a credential helper that
#     reads the environment. Nothing runs under `set -x`.
#   - requests go only to paths below /repos/<GW_GITHUB_REPOSITORY>, over https, and redirects are
#     not followed, so the token never reaches another host.
#   - git runs in a private repository with a configuration of its own: the hooks, remotes, URL
#     rewrites, proxies and helpers of the checkout and the user are not read, tracing is off, and
#     the credential helper answers for the GitHub host only.
#   - only main, develop and v* tags can be pushed, never with force.
#   - the one fetch from GitLab (github_refetch_branch) runs in the checkout, without the token.
#
# Dry run (GW_DRY_RUN=1 or github_init 1): nothing is sent and no token is needed. Writes print
# "[dry-run] <METHOD> <url>" or "[dry-run] git push ..." and report success; reads print the same
# line and report 404, so the plan shows every object as new.
#
# Env:
#   WT_GITHUB_MIRROR_TOKEN   the token (not needed in a dry run)
#   GW_GITHUB_REPOSITORY     <owner>/<name> on GitHub
#   GW_REPO                  checkout the refs are read from; default the repository root
#   GW_DRY_RUN               1 prints the calls without sending them
#   GW_API_MAX_TIME          upper bound in seconds for one upload; default 1800
#   GW_GITHUB_TEST_URL       tests only: http://127.0.0.1:<port> of the stub, which then serves the
#                            API (/api), the uploads (/uploads) and git; refused in a job that
#                            declares an environment, so a real mirror job cannot be diverted

[[ -z "${GW_GITHUB_LIB_LOADED:-}" ]] || return 0
GW_GITHUB_LIB_LOADED=1

# shellcheck source=gitlab.sh
source "$GW_ROOT/scripts/lib/gitlab.sh"

readonly GITHUB_API_VERSION="2022-11-28"
readonly GITHUB_REF_PATTERN='^refs/(heads/(main|develop)|tags/v[A-Za-z0-9._+-]+)$'
readonly GITHUB_ASSET_PATTERN='^[A-Za-z0-9][A-Za-z0-9._+-]*$'
# shellcheck disable=SC2016 # expanded by the shell git starts for the helper, not here
readonly GITHUB_CREDENTIAL_HELPER='!f() { test "$1" = get || exit 0; printf "username=x-access-token\npassword=%s\n" "$WT_GITHUB_MIRROR_TOKEN"; }; f'

GITHUB_DRY_RUN=0
# https://api.github.com/repos/<owner>/<name> and the same below uploads.github.com.
GITHUB_API=""
GITHUB_UPLOADS=""
GITHUB_GIT_URL=""
GITHUB_PROTO=""
GITHUB_CHECKOUT=""
GITHUB_WORK=""
# Body and headers of the last response (files in GITHUB_WORK).
GITHUB_BODY=""
GITHUB_HEADERS=""

# github_init [<dry run 0|1>]: validates the repository and the token, prepares the header file and
# the private git repository.
github_init() {
    [[ $- != *x* ]] || die "shell tracing (set -x) is on: it would print the token"
    GITHUB_DRY_RUN="${1:-${GW_DRY_RUN:-0}}"
    [[ "$GITHUB_DRY_RUN" =~ ^[01]$ ]] || die "GW_DRY_RUN must be 0 or 1"
    require_cmd node
    require_cmd git

    local repository="${GW_GITHUB_REPOSITORY:-}" name git_base
    name="${repository#*/}"
    [[ "$repository" =~ ^[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9._-]+$ && "$name" != . && "$name" != .. && "$name" != *.git ]] ||
        die "GW_GITHUB_REPOSITORY must be <owner>/<name>"
    if [[ -n "${GW_GITHUB_TEST_URL:-}" ]]; then
        [[ "$GW_GITHUB_TEST_URL" =~ ^http://127\.0\.0\.1:[0-9]{1,5}$ ]] ||
            die "GW_GITHUB_TEST_URL must be http://127.0.0.1:<port>; it is for the tests only"
        [[ -z "${CI_ENVIRONMENT_NAME:-}" ]] ||
            die "GW_GITHUB_TEST_URL is set in a job of environment $CI_ENVIRONMENT_NAME; it is for the tests only"
        GITHUB_PROTO="http"
        git_base="$GW_GITHUB_TEST_URL"
        GITHUB_API="$GW_GITHUB_TEST_URL/api/repos/$repository"
        GITHUB_UPLOADS="$GW_GITHUB_TEST_URL/uploads/repos/$repository"
    else
        GITHUB_PROTO="https"
        git_base="https://github.com"
        GITHUB_API="https://api.github.com/repos/$repository"
        GITHUB_UPLOADS="https://uploads.github.com/repos/$repository"
    fi
    GITHUB_GIT_URL="$git_base/$repository.git"
    GITHUB_CHECKOUT="$(cd "${GW_REPO:-$GW_ROOT}" && pwd)" || die "no checkout at ${GW_REPO:-$GW_ROOT}"

    GITHUB_WORK="$(mktemp -d)"
    chmod 0700 "$GITHUB_WORK"
    GITHUB_BODY="$GITHUB_WORK/body"
    GITHUB_HEADERS="$GITHUB_WORK/headers"
    github_git_setup "$git_base"
    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then
        log_info "dry run: nothing is sent to GitHub"
        return 0
    fi
    require_cmd curl
    [[ -n "${WT_GITHUB_MIRROR_TOKEN:-}" ]] ||
        die "WT_GITHUB_MIRROR_TOKEN is not set: only jobs of environment github on protected branches get it (docs/dev/ci.md#github-mirror)"
    # A line break or another odd character could inject headers or credential fields.
    [[ "$WT_GITHUB_MIRROR_TOKEN" =~ ^[A-Za-z0-9._~+/=-]+$ ]] || die "WT_GITHUB_MIRROR_TOKEN holds unexpected characters"
    export WT_GITHUB_MIRROR_TOKEN
    (umask 077 && printf 'Authorization: Bearer %s\n' "$WT_GITHUB_MIRROR_TOKEN" >"$GITHUB_WORK/auth")
}

github_cleanup() {
    if [[ -n "$GITHUB_WORK" ]]; then rm -rf "$GITHUB_WORK"; fi
}

#region requests
# github_request <METHOD> <url> [--json <file>] [--upload <file>]
# The URL is $GITHUB_API or $GITHUB_UPLOADS plus a path. Prints the HTTP status code; the response is
# in $GITHUB_BODY and $GITHUB_HEADERS. Returns 0 when a response arrived (any status), 1 on a
# transport error. GET requests retry transient failures; writes are sent once and the callers
# re-read the state after a failure instead.
github_request() {
    local method="$1" url="$2" json="" upload=""
    shift 2
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --json) json="$2" ;;
            --upload) upload="$2" ;;
            *) die "github_request: unknown option $1" ;;
        esac
        shift 2
    done
    [[ "$method" =~ ^(GET|POST|PATCH|PUT|DELETE)$ ]] || die "github_request: method $method"
    # curl resolves /../, which would leave the repository.
    [[ "$url" == "$GITHUB_API" || "$url" == "$GITHUB_API"/* || "$url" == "$GITHUB_UPLOADS"/* ]] &&
        [[ "$url" != */../* && "$url" != */.. && "$url" != *[[:space:]]* && "$url" != *%2[eE]* ]] ||
        die "github_request: $url is outside the repository"
    : >"$GITHUB_BODY"
    : >"$GITHUB_HEADERS"

    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then
        if [[ -n "$upload" ]]; then
            printf '[dry-run] %s %s (file %s, %s bytes, sha256 %s)\n' "$method" "$url" "${upload##*/}" \
                "$(wc -c <"$upload" | tr -d ' ')" "$(sha256sum "$upload" | cut -d' ' -f1)" >&2
        else
            printf '[dry-run] %s %s\n' "$method" "$url" >&2
            if [[ -n "$json" ]]; then
                sed 's/^/[dry-run]   /' "$json" >&2
                printf '\n' >&2
            fi
        fi
        case "$method" in
            GET) printf '404' ;;
            POST) printf '{}' >"$GITHUB_BODY" && printf '201' ;;
            DELETE) printf '204' ;;
            *) printf '{}' >"$GITHUB_BODY" && printf '200' ;;
        esac
        return 0
    fi

    # --disable (first): a .curlrc could add tracing or a proxy.
    local args=(--disable --silent --show-error --fail-with-body --globoff --proto "=$GITHUB_PROTO"
        --connect-timeout 20 --header "@$GITHUB_WORK/auth" --header "Accept: application/vnd.github+json"
        --header "X-GitHub-Api-Version: $GITHUB_API_VERSION" --request "$method"
        --output "$GITHUB_BODY" --dump-header "$GITHUB_HEADERS" --write-out '%{http_code}')
    if [[ "$method" == GET ]]; then
        args+=(--retry 3 --retry-delay 2 --max-time 120)
    elif [[ -n "$upload" ]]; then
        args+=(--header "Content-Type: application/octet-stream" --upload-file "$upload" --max-time "${GW_API_MAX_TIME:-1800}")
    else
        args+=(--max-time 120)
    fi
    if [[ -n "$json" ]]; then
        args+=(--header "Content-Type: application/json" --data-binary "@$json")
    fi
    local code rc=0
    code="$(curl "${args[@]}" "$url")" || rc=$?
    # 22 is --fail-with-body reporting an HTTP error; the status and body are still there.
    if [[ "$rc" -ne 0 && "$rc" -ne 22 ]] || [[ ! "$code" =~ ^[1-5][0-9][0-9]$ ]]; then
        log_error "$method $url: no response (curl exit $rc)"
        return 1
    fi
    printf '%s' "$code"
}

# Seconds to wait before a write that GitHub answered with <status> may be repeated, or nothing when
# it was not refused for its rate. A rate limit answers 403 or 429; the wait is in Retry-After, or
# in X-RateLimit-Reset when nothing is left of the hour, else a minute, longer with every <try>.
github_rate_limit_wait() { # status try
    [[ "$1" == 403 || "$1" == 429 ]] || return 0
    local after left reset
    after="$(github_header retry-after)"
    left="$(github_header x-ratelimit-remaining)"
    reset="$(github_header x-ratelimit-reset)"
    if [[ "$after" =~ ^[0-9]{1,9}$ ]]; then
        printf '%s' "$after"
    elif [[ "$left" == 0 && "$reset" =~ ^[0-9]{1,12}$ ]]; then
        reset=$((reset - $(date +%s) + 1))
        printf '%s' "$((reset > 1 ? reset : 1))"
    elif [[ "$1" == 429 ]] || grep -qi 'rate limit' "$GITHUB_BODY"; then
        printf '%s' "$((60 * $2))"
    fi
}

github_header() { # lower-case name
    awk -v name="$1" '{ sub(/\r$/, "") } index(tolower($0), name ":") == 1 { sub(/^[^:]*:[ \t]*/, ""); value = $0 } END { print value }' "$GITHUB_HEADERS"
}

# github_write <METHOD> <url> [--json <file>] [--upload <file>]: github_request that waits and
# repeats the write while GitHub refuses it for its rate. Such a write was not carried out, so
# repeating it is safe; every other answer is returned as it is.
github_write() {
    local code wait try
    for try in 1 2 3 4 5; do
        code="$(github_request "$@")" || return 1
        wait="$(github_rate_limit_wait "$code" "$try")"
        [[ -n "$wait" && "$try" -lt 5 ]] || break
        if [[ "$wait" -gt 900 ]]; then
            log_error "GitHub limits the rate of requests for another $wait seconds; retry the job then"
            break
        fi
        log_warn "GitHub limits the rate of requests; repeating the $1 in $wait seconds"
        sleep "$wait"
    done
    printf '%s' "$code"
}

# github_expect <status> <what> <allowed...>: fails with the response body when the status is not allowed.
github_expect() {
    local code="$1" what="$2" ok
    shift 2
    for ok in "$@"; do [[ "$code" == "$ok" ]] && return 0; done
    log_error "$what: HTTP $code"
    head -c 2000 "$GITHUB_BODY" >&2 || true
    printf '\n' >&2
    exit 1
}

# github_get_all <url> <out>: GET every page of a list endpoint (100 per page) into one JSON array.
# In a dry run the list is empty.
github_get_all() {
    local url="$1" out="$2" page=1 code count sep='?'
    [[ "$url" == *\?* ]] && sep='&'
    printf '[]' >"$out"
    while :; do
        code="$(github_request GET "${url}${sep}per_page=100&page=$page")" || exit 1
        if [[ "$GITHUB_DRY_RUN" == 1 ]]; then return 0; fi
        github_expect "$code" "GET $url" 200
        count="$(json_query "$GITHUB_BODY" 'Array.isArray(d) ? d.length : -1')"
        [[ "$count" =~ ^[0-9]+$ ]] || die "GET $url did not return a list"
        json_merge_arrays "$out" "$GITHUB_BODY"
        [[ "$count" -eq 100 ]] || return 0
        page=$((page + 1))
        [[ "$page" -le 100 ]] || die "GET $url: more than 100 pages"
    done
}

# github_check_access: fails unless the token is valid and may push to the repository. Listing the refs
# of a public repository needs no token, so without this an expired one would first be noticed by
# the next push.
github_check_access() {
    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then return 0; fi
    local code
    code="$(github_request GET "$GITHUB_API")" || exit 1
    case "$code" in
        200) ;;
        401) die "GitHub does not accept WT_GITHUB_MIRROR_TOKEN (HTTP 401): it expired or was revoked (docs/dev/ci.md#github-mirror)" ;;
        *) github_expect "$code" "reading $GW_GITHUB_REPOSITORY on GitHub (renamed, or not visible to the token)" 200 ;;
    esac
    [[ "$(json_query "$GITHUB_BODY" 'd.permissions?.push === true')" == true ]] ||
        die "WT_GITHUB_MIRROR_TOKEN may not push to $GW_GITHUB_REPOSITORY (docs/dev/ci.md#github-mirror)"
}

# github_asset_url <release id> <file name>: the upload URL of a release asset, for
# github_request POST <url> --upload <file>.
github_asset_url() {
    [[ "$1" =~ ^[1-9][0-9]*$ ]] || die "github_asset_url: release id $1"
    [[ "$2" =~ $GITHUB_ASSET_PATTERN ]] || die "github_asset_url: file name $2"
    printf '%s/releases/%s/assets?name=%s' "$GITHUB_UPLOADS" "$1" "${2//+/%2B}"
}
#endregion

#region git
# git with the library's own configuration only.
github_git() {
    (
        unset "${!GIT_@}"
        export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL="$GITHUB_WORK/gitconfig"
        export GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=/bin/false SSH_ASKPASS=/bin/false
        exec git "$@"
    )
}

github_git_setup() { # git base url
    local entry
    : >"$GITHUB_WORK/gitconfig"
    # An empty helper clears the list; git asks the second one for this host only. The checkout can
    # belong to another user than the job, and git reads it through its .git directory.
    for entry in "credential.helper=" "credential.$1.helper=$GITHUB_CREDENTIAL_HELPER" \
        "http.followRedirects=false" "http.lowSpeedLimit=1000" "http.lowSpeedTime=60" \
        "core.hooksPath=/dev/null" "protocol.allow=never" "protocol.$GITHUB_PROTO.allow=always" "protocol.file.allow=always" \
        "safe.directory=$GITHUB_CHECKOUT" "safe.directory=$GITHUB_CHECKOUT/.git"; do
        github_git config --file "$GITHUB_WORK/gitconfig" --add "${entry%%=*}" "${entry#*=}"
    done
    github_git init --quiet --bare --template= "$GITHUB_WORK/refs.git"
}

# The object GitHub has at a ref, from the output of ls-remote, or nothing.
github_listed_oid() { # ls-remote-output ref
    awk -F'\t' -v ref="$2" '$2 == ref { print $1 }' <<<"$1"
}

# github_push_refs <ref>...: brings main, develop (refs/heads/...) and v* tags (refs/tags/...) on
# GitHub to what the checkout fetched from GitLab: refs/remotes/origin/<branch> and the existing tag
# objects. Every ref is checked before the first push: a branch must be a fast-forward, a tag that
# exists on GitHub must be the same object, and no pushed commit may hold a workflow file. A
# failed check pushes nothing. A branch on which GitHub is ahead with commits GitLab has (a newer
# run mirrored first) is skipped. The refs are pushed one by one in the given order; name main first,
# because the first branch pushed to an empty repository can become its default branch.
# A branch that moves on GitHub during the push is judged again (see github_push_ref).
# Safe to rerun: refs that are already there are skipped.
github_push_refs() {
    [[ $# -gt 0 ]] || die "github_push_refs: no ref"
    local ref from oid refs=() refspecs=()
    [[ "$(github_git -C "$GITHUB_CHECKOUT" rev-parse --is-shallow-repository)" == false ]] ||
        die "$GITHUB_CHECKOUT is shallow or not a repository: fetch the full history (GIT_DEPTH: \"0\")"
    for ref in "$@"; do
        [[ "$ref" =~ $GITHUB_REF_PATTERN ]] || die "$ref is never pushed to GitHub: only main, develop and v* tags are"
        from="$ref"
        [[ "$ref" == refs/heads/* ]] && from="refs/remotes/origin/${ref#refs/heads/}"
        if ! github_git -C "$GITHUB_CHECKOUT" rev-parse --quiet --verify "$from" >/dev/null; then
            [[ "$GITHUB_DRY_RUN" == 1 && "$ref" == refs/tags/* ]] || die "$from is not in $GITHUB_CHECKOUT"
            printf '[dry-run] git push %s %s (not created yet)\n' "$GITHUB_GIT_URL" "$ref" >&2
            continue
        fi
        refs+=("$ref")
        refspecs+=("$from:$ref")
    done
    [[ ${#refs[@]} -gt 0 ]] || return 0
    github_git -C "$GITHUB_WORK/refs.git" fetch --quiet --no-tags "$GITHUB_CHECKOUT" "${refspecs[@]}" ||
        die "could not read the refs of $GITHUB_CHECKOUT"

    local listed="" theirs ahead pending=() oids=() seen=() known=()
    if [[ "$GITHUB_DRY_RUN" != 1 ]]; then listed="$(github_list_refs "${refs[@]}")" || exit 1; fi
    for ref in "${refs[@]}"; do
        oid="$(github_git -C "$GITHUB_WORK/refs.git" rev-parse --verify "$ref")"
        theirs="$(github_listed_oid "$listed" "$ref")"
        ahead=0
        if [[ -n "$theirs" && "$theirs" != "$oid" ]]; then
            github_check_update "$ref" "$theirs" "$oid" || ahead=1
        fi
        if [[ -n "$theirs" ]] && github_git -C "$GITHUB_WORK/refs.git" cat-file -e "$theirs" 2>/dev/null; then
            known+=("^$theirs")
        fi
        if [[ "$theirs" == "$oid" ]]; then
            log_skip "$ref is already at ${oid:0:12} on GitHub"
            continue
        fi
        if [[ "$ahead" == 1 ]]; then
            log_skip "$ref is already ahead of ${oid:0:12} on GitHub, at ${theirs:0:12}, which GitLab has"
            continue
        fi
        pending+=("$ref")
        oids+=("$oid")
        seen+=("$theirs")
    done
    [[ ${#pending[@]} -gt 0 ]] || return 0
    local i
    for i in "${!pending[@]}"; do
        github_refuse_workflows "${pending[$i]}" "${oids[$i]}" ${known[@]+"${known[@]}"}
    done
    for i in "${!pending[@]}"; do
        github_push_ref "${pending[$i]}" "${oids[$i]}" "${seen[$i]}"
    done
}

github_list_refs() { # ref...
    github_git ls-remote "$GITHUB_GIT_URL" "$@" ||
        die "could not list the refs of $GITHUB_GIT_URL: check that GitHub is reachable and the repository exists"
}

# Returns 0 when GitHub's ref may move from its object to ours without force, and 1 when it is a
# branch that must stay: GitHub is ahead of us on the history GitLab has now. Fails otherwise.
github_check_update() { # ref their-oid our-oid
    [[ "$1" != refs/tags/* ]] ||
        die "$1 is ${2:0:12} on GitHub and ${3:0:12} on GitLab; tags are never moved (docs/dev/ci.md#github-mirror)"
    if github_is_ancestor "$2" "$3"; then return 0; fi
    # GitLab may have moved since the checkout was fetched, and a newer run mirrored it.
    github_refetch_branch "$1"
    if github_is_ancestor "$2" "refs/gitlab/${1#refs/heads/}" && github_is_ancestor "$3" "$2"; then
        return 1
    fi
    die "$1 has diverged: GitHub is at ${2:0:12}, which is not in the history of ${3:0:12} on GitLab; it is never overwritten (docs/dev/ci.md#github-mirror)"
}

# Fails also when refs.git lacks one of the two objects.
github_is_ancestor() { # ancestor descendant
    github_git -C "$GITHUB_WORK/refs.git" merge-base --is-ancestor "$1" "$2" 2>/dev/null
}

# Fetches a branch from GitLab again, into refs/gitlab/<branch> of the checkout and of refs.git. Only
# the checkout's git settings can log in to GitLab, so this git runs with them and without the GitHub
# token; no tracking branch or tag of the checkout changes.
github_refetch_branch() { # ref
    local fresh="refs/gitlab/${1#refs/heads/}"
    (
        unset WT_GITHUB_MIRROR_TOKEN "${!GIT_TRACE@}" GIT_CURL_VERBOSE
        GIT_TERMINAL_PROMPT=0 exec git -C "$GITHUB_CHECKOUT" -c core.hooksPath=/dev/null \
            fetch --quiet --no-tags --no-recurse-submodules --refmap= origin "+$1:$fresh"
    ) || die "could not fetch $1 from GitLab again to compare it with GitHub: retry the job"
    github_git -C "$GITHUB_WORK/refs.git" fetch --quiet --no-tags "$GITHUB_CHECKOUT" "+$fresh:$fresh" ||
        die "could not read $fresh of $GITHUB_CHECKOUT"
}

# GitHub refuses such a push without the workflow scope, which the token lacks on purpose: a
# workflow would run on GitHub with access to the mirror. A file that was removed again still counts.
github_refuse_workflows() { # ref oid [^known-oid...]
    local ref="$1" oid="$2" hit
    shift 2
    hit="$(github_git -C "$GITHUB_WORK/refs.git" ls-tree "$oid" -- .github/workflows)" || die "could not read the tree of $ref"
    [[ -z "$hit" ]] ||
        die "$ref holds .github/workflows, which is never mirrored: remove it (docs/dev/ci.md#github-mirror)"
    hit="$(github_git -C "$GITHUB_WORK/refs.git" rev-list --full-history --max-count=1 "$oid" "$@" -- .github/workflows)" ||
        die "could not read the history of $ref"
    [[ -z "$hit" ]] ||
        die "commit ${hit:0:12} in the history of $ref changes .github/workflows; GitHub refuses it (docs/dev/ci.md#github-mirror)"
}

# Pushes one ref. When the push of a branch fails because another run moved it on GitHub, the new
# state is judged like the first one: ahead of us is fine, still behind is pushed once more and a
# diverged branch fails. A tag only passes when GitHub has the same object.
github_push_ref() { # ref oid [their-oid-before]
    local ref="$1" oid="$2" before="${3:-}" listed theirs retried=0
    if [[ "$GITHUB_DRY_RUN" == 1 ]]; then
        printf '[dry-run] git push %s %s:%s\n' "$GITHUB_GIT_URL" "$oid" "$ref" >&2
        return 0
    fi
    while ! github_git -C "$GITHUB_WORK/refs.git" push --quiet --no-verify "$GITHUB_GIT_URL" "$oid:$ref"; do
        listed="$(github_list_refs "$ref")" || exit 1
        theirs="$(github_listed_oid "$listed" "$ref")"
        if [[ "$theirs" == "$oid" ]]; then
            log_ok "$ref is at ${oid:0:12} (pushed concurrently)"
            return 0
        fi
        if [[ "$ref" == refs/heads/* && -n "$theirs" && "$theirs" != "$before" ]]; then
            if ! github_check_update "$ref" "$theirs" "$oid"; then
                log_skip "$ref moved ahead of ${oid:0:12} on GitHub during the push, to ${theirs:0:12}, which GitLab has"
                return 0
            fi
            if [[ "$retried" == 0 ]]; then
                log_warn "$ref moved on GitHub during the push, to ${theirs:0:12}, still behind ${oid:0:12}; pushing once more"
                retried=1
                before="$theirs"
                continue
            fi
        fi
        die "GitHub refused $ref at ${oid:0:12}: check that WT_GITHUB_MIRROR_TOKEN is valid and may push, and the rules of the repository (docs/dev/ci.md#github-mirror)"
    done
    log_ok "pushed $ref at ${oid:0:12}"
}
#endregion
