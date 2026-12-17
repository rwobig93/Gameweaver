#!/usr/bin/env bash
# Applies project settings that CI YAML cannot enforce, through the GitLab Projects API.
# Human-run and idempotent: a second run reports no changes.
#
# Usage: scripts/setup-gitlab-project.sh [--dry-run]
#   --dry-run   print the intended changes without sending them
#
# Env:
#   GITLAB_URL     GitLab base URL; default https://gitlab.wobig.tech
#   PROJECT_PATH   full project path; default applications/gameweaver
#   GITLAB_TOKEN   token with api scope and Maintainer role; prompted (hidden) when unset
#
# Sections (each ensures settings and is safe to re-run):
#   merge checks   pipelines must succeed, discussions must resolve; verifies ff merges
#                  and squash never are unchanged
#   hardening      reserved
#
# Exit: 0 settings match or were applied; 1 an API error, missing input or a verified
#   setting has drifted. The token is never printed or placed on a command line.
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

DRY_RUN=0
case "${1:-}" in
    --dry-run) DRY_RUN=1 ;;
    "") ;;
    *) die "usage: setup-gitlab-project.sh [--dry-run]" ;;
esac

require_cmd curl
require_cmd jq

GITLAB_URL="${GITLAB_URL:-https://gitlab.wobig.tech}"
PROJECT_PATH="${PROJECT_PATH:-applications/gameweaver}"
if [[ -z "${GITLAB_TOKEN:-}" ]]; then
    read -r -s -p "GitLab token (api scope): " GITLAB_TOKEN
    echo >&2
fi
[[ -n "$GITLAB_TOKEN" ]] || die "no token provided"

readonly API="${GITLAB_URL%/}/api/v4/projects/${PROJECT_PATH//\//%2F}"
PROJECT_JSON=""
PENDING='{}'
DRIFT=0

# Calls the project API. The token header goes through a curl config on stdin so it never
# appears in the process list. Usage: api <method> [json-body]
api() {
    local method="$1" body="${2:-}"
    local args=(--fail --silent --show-error --request "$method" --config - "$API")
    if [[ -n "$body" ]]; then
        args+=(--header "Content-Type: application/json" --data "$body")
    fi
    printf 'header = "PRIVATE-TOKEN: %s"\n' "$GITLAB_TOKEN" | curl "${args[@]}"
}

# Current value of a project field as plain text.
current() { jq -r --arg k "$1" '.[$k]' <<<"$PROJECT_JSON"; }

# Queues a change when the project field differs. Usage: ensure <field> <json-value>
ensure() {
    local field="$1" want="$2" have
    have="$(current "$field")"
    if [[ "$have" == "$(jq -r . <<<"$want")" ]]; then
        log_skip "$field already $have"
    else
        log_info "$field: $have -> $want"
        PENDING="$(jq -c --arg k "$field" --argjson v "$want" '.[$k] = $v' <<<"$PENDING")"
    fi
}

# Reports drift on a field that must not be changed by this script. Usage: verify <field> <text>
verify() {
    local field="$1" want="$2" have
    have="$(current "$field")"
    if [[ "$have" == "$want" ]]; then
        log_skip "$field is $have (verified)"
    else
        log_warn "$field is $have, expected $want; fix it in the project settings"
        DRIFT=$((DRIFT + 1))
    fi
}

# ---- section: merge checks ----
section_merge_checks() {
    log_info "section: merge checks"
    ensure only_allow_merge_if_pipeline_succeeds true
    ensure only_allow_merge_if_all_discussions_are_resolved true
    verify merge_method ff
    verify squash_option never
}

# ---- section: hardening ----
section_hardening() {
    :
}
# ---- end sections ----

PROJECT_JSON="$(api GET)" || die "cannot read project $PROJECT_PATH at $GITLAB_URL"
section_merge_checks
section_hardening

if [[ "$PENDING" == "{}" ]]; then
    log_ok "no changes needed"
elif ((DRY_RUN)); then
    log_info "dry run, would send: $PENDING"
else
    api PUT "$PENDING" >/dev/null || die "update failed"
    log_ok "applied: $PENDING"
fi

((DRIFT == 0)) || die "$DRIFT verified setting(s) drifted"
