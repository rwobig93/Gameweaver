#!/usr/bin/env bash
# Applies the settings of the public GitHub mirror repository through the GitHub REST API.
# Human-run and idempotent: a second run reports no changes.
#
# Usage: scripts/setup-github-project.sh [--dry-run] [--token-file <path>]
#   --dry-run             print the intended changes without sending them
#   --token-file <path>   read the token from this file instead of GITHUB_TOKEN
#
# Env:
#   GITHUB_API_URL      API base URL; default https://api.github.com
#   GITHUB_REPOSITORY   owner/name; default rwobig93/Gameweaver
#   GITHUB_TOKEN        token with repo scope and admin rights on the repository
#
# Sections (each ensures settings and is safe to re-run):
#   repository   description, homepage, wiki off; verifies issues are on
#   topics       the repository topics, replaced as a whole
#   labels       the labels the issue forms in .github/ISSUE_TEMPLATE use; others are kept
#
# Exit: 0 settings match or were applied; 1 an API error, missing input or a verified
#   setting has drifted. The token is never printed or placed on a command line.
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

readonly USAGE="usage: setup-github-project.sh [--dry-run] [--token-file <path>]"

DRY_RUN=0
TOKEN_FILE=""
while (($#)); do
    case "$1" in
    --dry-run) DRY_RUN=1 ;;
    --token-file)
        [[ -n "${2:-}" ]] || die "$USAGE"
        TOKEN_FILE="$2"
        shift
        ;;
    *) die "$USAGE" ;;
    esac
    shift
done

require_cmd curl
require_cmd jq

GITHUB_API_URL="${GITHUB_API_URL:-https://api.github.com}"
GITHUB_REPOSITORY="${GITHUB_REPOSITORY:-rwobig93/Gameweaver}"
[[ "$GITHUB_API_URL" =~ ^(https://|http://127\.0\.0\.1[:/]) ]] ||
    die "GITHUB_API_URL must use https (plain http only for 127.0.0.1)"
[[ "$GITHUB_REPOSITORY" =~ ^[A-Za-z0-9_-]+/[A-Za-z0-9_.-]+$ ]] ||
    die "GITHUB_REPOSITORY must be owner/name"
if [[ -n "$TOKEN_FILE" ]]; then
    [[ -r "$TOKEN_FILE" ]] || die "cannot read token file $TOKEN_FILE"
    GITHUB_TOKEN="$(tr -d '[:space:]' <"$TOKEN_FILE")"
fi
[[ -n "${GITHUB_TOKEN:-}" ]] || die "no token provided: set GITHUB_TOKEN or pass --token-file"
# The token is written into a curl config line, so reject anything that could end the string.
[[ "$GITHUB_TOKEN" =~ ^[A-Za-z0-9_]+$ ]] || die "the token has unexpected characters"

readonly API="${GITHUB_API_URL%/}/repos/$GITHUB_REPOSITORY"
readonly DESCRIPTION="Self-hosted game server manager with a web interface for one or more hosts"
readonly HOMEPAGE="https://gitlab.wobig.tech/applications/gameweaver"
readonly TOPICS='["dedicated-server","game-server","game-server-manager","rust","self-hosted","steamcmd"]'
# name|color|description, one per label an issue form applies.
readonly LABELS=(
    "bug|d73a4a|Something is broken"
    "enhancement|a2eeef|New feature or improvement"
    "game request|5319e7|Support for another game server"
    "game test|0e8a16|How a game from the catalog worked on a real server"
    "documentation|0075ca|A documentation page is wrong or missing"
)
REPO_JSON=""
PENDING='{}'
CHANGES=0
DRIFT=0

# Calls the repository API. The token header goes through a curl config on stdin so it never
# appears in the process list. Usage: api <method> [sub-path, e.g. /labels] [json-body]
api() {
    local method="$1" sub="${2:-}" body="${3:-}"
    local args=(--fail --silent --show-error --request "$method" --config -
        --header "Accept: application/vnd.github+json"
        --header "X-GitHub-Api-Version: 2026-03-10" "$API$sub")
    if [[ -n "$body" ]]; then
        args+=(--header "Content-Type: application/json" --data "$body")
    fi
    printf 'header = "Authorization: Bearer %s"\n' "$GITHUB_TOKEN" | curl "${args[@]}"
}

# Logs a change and sends it unless this is a dry run.
# Usage: change <description> <method> <sub-path> <json-body>
change() {
    local what="$1"
    shift
    CHANGES=$((CHANGES + 1))
    if ((DRY_RUN)); then
        log_info "dry run, would $what"
    else
        log_info "$what"
        api "$@" >/dev/null || die "failed to $what"
    fi
}

# Queues a change when the repository field differs. Usage: ensure <field> <json-value>
ensure() {
    local field="$1" want="$2" have
    have="$(jq -c --arg k "$field" '.[$k]' <<<"$REPO_JSON")"
    if [[ "$have" == "$want" ]]; then
        log_skip "$field already $have"
    else
        log_info "$field: $have -> $want"
        PENDING="$(jq -c --arg k "$field" --argjson v "$want" '.[$k] = $v' <<<"$PENDING")"
    fi
}

# ---- section: repository ----
section_repository() {
    log_info "section: repository"
    ensure description "$(jq -nc --arg v "$DESCRIPTION" '$v')"
    ensure homepage "$(jq -nc --arg v "$HOMEPAGE" '$v')"
    ensure has_wiki false
    if [[ "$PENDING" != "{}" ]]; then
        change "update the repository: $PENDING" PATCH "" "$PENDING"
    fi
    if [[ "$(jq -r '.has_issues' <<<"$REPO_JSON")" == "true" ]]; then
        log_skip "has_issues is true (verified)"
    else
        log_warn "issues are off; turn them on in the repository settings"
        DRIFT=$((DRIFT + 1))
    fi
}

# ---- section: topics ----
section_topics() {
    log_info "section: topics"
    local have want
    have="$(jq -c '.topics // [] | sort' <<<"$REPO_JSON")"
    want="$(jq -c 'sort' <<<"$TOPICS")"
    if [[ "$have" == "$want" ]]; then
        log_skip "topics already $have"
    else
        change "set topics: $have -> $want" PUT /topics "$(jq -nc --argjson n "$want" '{names: $n}')"
    fi
}

# ---- section: labels ----
section_labels() {
    log_info "section: labels"
    local existing entry name color description have want
    existing="$(api GET "/labels?per_page=100")" || die "cannot read the labels"
    for entry in "${LABELS[@]}"; do
        IFS='|' read -r name color description <<<"$entry"
        want="$(jq -nc --arg n "$name" --arg c "$color" --arg d "$description" \
            '{name: $n, color: $c, description: $d}')"
        # Label names are case-insensitive on GitHub.
        have="$(jq -c --arg n "$name" 'first(.[] | select((.name | ascii_downcase) == $n)
            | {name, color, description}) // empty' <<<"$existing")"
        if [[ -z "$have" ]]; then
            change "create label '$name'" POST /labels "$want"
        elif [[ "$have" == "$want" ]]; then
            log_skip "label '$name' already set"
        else
            change "update label '$name'" PATCH "/labels/$(jq -rn --arg n "$name" '$n | @uri')" \
                "$(jq -c '{new_name: .name, color, description}' <<<"$want")"
        fi
    done
}
# ---- end sections ----

REPO_JSON="$(api GET)" || die "cannot read repository $GITHUB_REPOSITORY at $GITHUB_API_URL"
section_repository
section_topics
section_labels

if ((CHANGES == 0)); then
    log_ok "no changes needed"
elif ((DRY_RUN)); then
    log_info "dry run, $CHANGES change(s) not sent"
else
    log_ok "applied $CHANGES change(s)"
fi

((DRIFT == 0)) || die "$DRIFT verified setting(s) drifted"
