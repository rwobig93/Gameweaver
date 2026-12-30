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
#                  and squash never are unchanged and that only Maintainers may set pipeline
#                  variables
#   hardening      fork pipelines disabled, job logs members-only, job token allowlist limited
#                  to this project, container registry cleanup policy, keep latest artifact
#   packages       generic duplicates refused in the parent group except the latest-pointer
#                  names (gameweaver-latest, gameweaver-dryrun-latest), through GraphQL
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
# appears in the process list. Usage: api <method> [json-body] [sub-path, e.g. /job_token_scope]
api() {
    local method="$1" body="${2:-}" sub="${3:-}"
    local args=(--fail --silent --show-error --request "$method" --config - "$API$sub")
    if [[ -n "$body" ]]; then
        args+=(--header "Content-Type: application/json" --data "$body")
    fi
    printf 'header = "PRIVATE-TOKEN: %s"\n' "$GITLAB_TOKEN" | curl "${args[@]}"
}

# Calls the GraphQL API with the same token handling as api and fails on GraphQL errors.
# Usage: graphql <query> [variables-json]
graphql() {
    local query="$1" vars="${2:-}" body response
    [[ -n "$vars" ]] || vars='{}'
    body="$(jq -nc --arg q "$query" --argjson v "$vars" '{query: $q, variables: $v}')"
    response="$(printf 'header = "PRIVATE-TOKEN: %s"\n' "$GITLAB_TOKEN" |
        curl --fail --silent --show-error --request POST --config - \
            --header "Content-Type: application/json" --data "$body" \
            "${GITLAB_URL%/}/api/graphql")" || return 1
    jq -e '(.errors // []) | length == 0' <<<"$response" >/dev/null || return 1
    printf '%s\n' "$response"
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
    verify ci_pipeline_variables_minimum_override_role maintainer
}

# ---- section: hardening ----
section_hardening() {
    log_info "section: hardening"
    ensure ci_allow_fork_pipelines_to_run_in_parent_project false
    ensure public_jobs false
    ensure keep_latest_artifact true
    ensure_registry_cleanup
    ensure_job_token_scope
}

# Registry cleanup policy: every tag is a delete candidate (name_regex ".*") except `develop`,
# `latest-v<major>` and semver release tags (X.Y.Z with an optional pre-release suffix), which
# name_regex_keep protects whatever their age. keep_n is null so only the keep regex decides;
# older_than 1d is the shortest allowed age. Patterns are RE2 and GitLab anchors them to the
# whole tag name. Runs daily. Cleanup only removes tags; untagged manifests are reclaimed by
# registry garbage collection (docs/dev/release.md). Compared field by field against the
# container_expiration_policy object; any difference queues the whole attributes hash.
ensure_registry_cleanup() {
    local keep_re='develop|latest-v[0-9]+|(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z.-]+)?'
    local want have
    want="$(jq -nc --arg re "$keep_re" \
        '{enabled: true, cadence: "1d", keep_n: null, older_than: "1d",
          name_regex: ".*", name_regex_keep: $re}')"
    have="$(jq -c '.container_expiration_policy
        | {enabled, cadence, keep_n, older_than, name_regex, name_regex_keep}' <<<"$PROJECT_JSON")"
    if [[ "$have" == "$want" ]]; then
        log_skip "container_expiration_policy already $have"
    else
        log_info "container_expiration_policy: $have -> $want"
        PENDING="$(jq -c --argjson v "$want" \
            '.container_expiration_policy_attributes = $v' <<<"$PENDING")"
    fi
}

# Job token access: the allowlist must be enforced and hold no project other than this one
# and no group. Changes go straight to the job token scope API, not the project PUT.
ensure_job_token_scope() {
    local project_id inbound extra groups id
    project_id="$(jq -r '.id' <<<"$PROJECT_JSON")"
    inbound="$(api GET "" /job_token_scope | jq -r '.inbound_enabled')" ||
        die "cannot read job token scope"
    if [[ "$inbound" == "true" ]]; then
        log_skip "job token allowlist already enforced"
    elif ((DRY_RUN)); then
        log_info "dry run, would enable the job token allowlist"
    else
        log_info "job token allowlist: disabled -> enabled"
        api PATCH '{"enabled": true}' /job_token_scope >/dev/null ||
            die "cannot enable the job token allowlist"
    fi

    extra="$(api GET "" /job_token_scope/allowlist | jq -r --argjson p "$project_id" \
        '.[] | select(.id != $p) | .id')" || die "cannot read the job token allowlist"
    for id in $extra; do
        if ((DRY_RUN)); then
            log_info "dry run, would remove project $id from the job token allowlist"
        else
            log_info "removing project $id from the job token allowlist"
            api DELETE "" "/job_token_scope/allowlist/$id" >/dev/null ||
                die "cannot remove project $id from the allowlist"
        fi
    done
    [[ -n "$extra" ]] || log_skip "job token project allowlist holds only this project"

    groups="$(api GET "" /job_token_scope/groups_allowlist | jq -r '.[].id')" ||
        die "cannot read the job token group allowlist"
    for id in $groups; do
        if ((DRY_RUN)); then
            log_info "dry run, would remove group $id from the job token allowlist"
        else
            log_info "removing group $id from the job token allowlist"
            api DELETE "" "/job_token_scope/groups_allowlist/$id" >/dev/null ||
                die "cannot remove group $id from the allowlist"
        fi
    done
    [[ -n "$groups" ]] || log_skip "job token group allowlist is empty"
}

# ---- section: packages ----
# The latest pointers are replaced by name on every release, so the parent group refuses
# generic duplicates except for those names. Without the exception the upload deletes the old
# pointer file first, which needs the Maintainer role. The current value is read first and the
# mutation is sent only on a difference.
section_packages() {
    log_info "section: packages"
    local group="${PROJECT_PATH%/*}" want_re='^gameweaver(-dryrun)?-latest$' have
    # shellcheck disable=SC2016 # $p and $i are GraphQL variables
    local read_q='query($p: ID!) { group(fullPath: $p) { packageSettings {
            genericDuplicatesAllowed genericDuplicateExceptionRegex } } }'
    # shellcheck disable=SC2016
    local write_q='mutation($i: UpdateNamespacePackageSettingsInput!) {
            updateNamespacePackageSettings(input: $i) { errors } }'
    [[ "$group" != "$PROJECT_PATH" ]] || die "project path $PROJECT_PATH has no parent group"
    have="$(graphql "$read_q" \
        "$(jq -nc --arg p "$group" '{p: $p}')" |
        jq -c '.data.group.packageSettings | {genericDuplicatesAllowed, genericDuplicateExceptionRegex}')" ||
        die "cannot read the package settings of group $group"
    [[ "$have" != "null" ]] || die "group $group not found or its package settings are not readable"
    local want
    want="$(jq -nc --arg re "$want_re" \
        '{genericDuplicatesAllowed: false, genericDuplicateExceptionRegex: $re}')"
    if [[ "$have" == "$want" ]]; then
        log_skip "group $group generic duplicates already $have"
    elif ((DRY_RUN)); then
        log_info "dry run, would set group $group generic duplicates: $have -> $want"
    else
        log_info "group $group generic duplicates: $have -> $want"
        graphql "$write_q" \
            "$(jq -nc --arg p "$group" --argjson w "$want" '{i: ({namespacePath: $p} + $w)}')" |
            jq -e '.data.updateNamespacePackageSettings.errors | length == 0' >/dev/null ||
            die "cannot update the package settings of group $group"
    fi
}
# ---- end sections ----

PROJECT_JSON="$(api GET)" || die "cannot read project $PROJECT_PATH at $GITLAB_URL"
section_merge_checks
section_hardening
section_packages

if [[ "$PENDING" == "{}" ]]; then
    log_ok "no changes needed"
elif ((DRY_RUN)); then
    log_info "dry run, would send: $PENDING"
else
    api PUT "$PENDING" >/dev/null || die "update failed"
    log_ok "applied: $PENDING"
fi

((DRIFT == 0)) || die "$DRIFT verified setting(s) drifted"
