#!/usr/bin/env bash
# GitLab REST client for the publishing scripts (upload-generic.sh, create-release.sh,
# cleanup-snapshots.sh). Source this file after common.sh; do not execute it.
#
# Call gitlab_init once, then gitlab_request for every call, and gitlab_cleanup on exit
# (`trap gitlab_cleanup EXIT`).
#
# Authentication: the CI job token as a `JOB-TOKEN` header. The header line is written to a file
# in a private temporary directory (0700, file 0600) and passed with `--header @file`, so the token
# never appears in a process listing, a URL or the log. Redirects are not followed, so the header
# is never sent to another host.
#
# Every request uses `--fail-with-body` and never `-v`. GET requests retry transient failures;
# writes are sent once and the callers re-read the state after a failure instead.
#
# Dry run (GW_DRY_RUN=1 or gitlab_init 1): nothing is sent and no token is needed. Writes print
# "[dry-run] <METHOD> <url>" with the uploaded file or the JSON body and report success; reads
# print the same line and report 404, so the plan shows every object as new.
#
# Env:
#   CI_API_V4_URL, CI_PROJECT_ID   API base and project; GW_API_URL overrides the base (https, or
#                                  http on 127.0.0.1 or localhost for the stub server in tests)
#   CI_JOB_TOKEN                   the job token (not needed in a dry run)
#   GW_DRY_RUN                     1 prints the calls without sending them
#   GW_API_MAX_TIME                upper bound in seconds for one upload or release file download;
#                                  default 1800
#
# JSON is handled by node (the pipeline image has no jq): json_query and json_build.

[[ -z "${GW_GITLAB_LIB_LOADED:-}" ]] || return 0
GW_GITLAB_LIB_LOADED=1

GITLAB_API=""
GITLAB_PROJECT=""
GITLAB_DRY_RUN=0
GITLAB_PROTO=""
GITLAB_WORK=""
# Body of the last response (a file in GITLAB_WORK).
GITLAB_BODY=""

# gitlab_init [<dry run 0|1>]: validates the API base, project and token and prepares the header.
gitlab_init() {
    GITLAB_DRY_RUN="${1:-${GW_DRY_RUN:-0}}"
    [[ "$GITLAB_DRY_RUN" =~ ^[01]$ ]] || die "GW_DRY_RUN must be 0 or 1"
    require_cmd node
    local api="${GW_API_URL:-${CI_API_V4_URL:-}}"
    api="${api%/}"
    [[ -n "$api" ]] || die "no API address: run in CI (CI_API_V4_URL) or set GW_API_URL"
    if [[ "$api" =~ ^https://[a-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~-]+)*$ ]]; then
        GITLAB_PROTO="=https"
    elif [[ "$api" =~ ^http://(127\.0\.0\.1|localhost)(:[0-9]{1,5})?(/[A-Za-z0-9._~-]+)*$ ]]; then
        GITLAB_PROTO="=http"
    else
        die "the API address must be an https URL with a lower-case host and no credentials, query or fragment"
    fi
    [[ "${CI_PROJECT_ID:-}" =~ ^[1-9][0-9]*$ ]] || die "CI_PROJECT_ID must be a numeric project id"
    GITLAB_API="$api"
    GITLAB_PROJECT="$CI_PROJECT_ID"
    GITLAB_WORK="$(mktemp -d)"
    chmod 0700 "$GITLAB_WORK"
    GITLAB_BODY="$GITLAB_WORK/body"
    if [[ "$GITLAB_DRY_RUN" == 1 ]]; then
        log_info "dry run: no request is sent"
        return 0
    fi
    require_cmd curl
    [[ -n "${CI_JOB_TOKEN:-}" ]] || die "CI_JOB_TOKEN is not set"
    # A token with a line break or a colon-free odd character could inject headers.
    [[ "$CI_JOB_TOKEN" =~ ^[A-Za-z0-9._~+/=-]+$ ]] || die "CI_JOB_TOKEN holds unexpected characters"
    (umask 077 && printf 'JOB-TOKEN: %s\n' "$CI_JOB_TOKEN" >"$GITLAB_WORK/auth")
}

gitlab_cleanup() {
    if [[ -n "$GITLAB_WORK" ]]; then rm -rf "$GITLAB_WORK"; fi
}

# The project's API path prefix, for example .../api/v4/projects/111.
gitlab_project_url() { printf '%s/projects/%s' "$GITLAB_API" "$GITLAB_PROJECT"; }

# gitlab_request <METHOD> <url> [--json <file>] [--upload <file>] [--max-time <seconds>]
# --max-time raises the 120 seconds a GET may take, for a large file.
# Prints the HTTP status code; the response body is in $GITLAB_BODY. Returns 0 when a response
# arrived (any status), 1 on a transport error (no status).
gitlab_request() {
    local method="$1" url="$2" json="" upload="" max_time=120
    shift 2
    while [[ $# -gt 0 ]]; do
        case "$1" in
            --json) json="$2" ;;
            --upload) upload="$2" ;;
            --max-time) max_time="$2" ;;
            *) die "gitlab_request: unknown option $1" ;;
        esac
        shift 2
    done
    [[ "$method" =~ ^(GET|POST|PUT|DELETE)$ ]] || die "gitlab_request: method $method"
    [[ "$url" == "$GITLAB_API/"* ]] || die "gitlab_request: $url is outside the API"
    : >"$GITLAB_BODY"

    if [[ "$GITLAB_DRY_RUN" == 1 ]]; then
        if [[ -n "$upload" ]]; then
            printf '[dry-run] %s %s (file %s, %s bytes, sha256 %s)\n' "$method" "$url" "${upload##*/}" \
                "$(wc -c <"$upload" | tr -d ' ')" "$(sha256sum "$upload" | cut -d' ' -f1)" >&2
        elif [[ -n "$json" ]]; then
            printf '[dry-run] %s %s\n' "$method" "$url" >&2
            sed 's/^/[dry-run]   /' "$json" >&2
            printf '\n' >&2
        else
            printf '[dry-run] %s %s\n' "$method" "$url" >&2
        fi
        case "$method" in
            GET) printf '404' ;;
            POST) printf '{}' >"$GITLAB_BODY" && printf '201' ;;
            DELETE) printf '204' ;;
            *) printf '{}' >"$GITLAB_BODY" && printf '200' ;;
        esac
        return 0
    fi

    local args=(--silent --show-error --fail-with-body --proto "$GITLAB_PROTO" --proto-redir "$GITLAB_PROTO"
        --connect-timeout 20 --header "@$GITLAB_WORK/auth" --request "$method"
        --output "$GITLAB_BODY" --write-out '%{http_code}')
    if [[ "$method" == GET ]]; then
        args+=(--retry 3 --retry-delay 2 --max-time "$max_time")
    elif [[ -n "$upload" ]]; then
        args+=(--upload-file "$upload" --max-time "${GW_API_MAX_TIME:-1800}")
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

# gitlab_expect <status> <allowed...>: fails with the response body when the status is not allowed.
gitlab_expect() {
    local code="$1" what="$2" ok
    shift 2
    for ok in "$@"; do [[ "$code" == "$ok" ]] && return 0; done
    log_error "$what: HTTP $code"
    head -c 2000 "$GITLAB_BODY" >&2 || true
    printf '\n' >&2
    exit 1
}

# gitlab_get_all <url> <out>: GET every page of a list endpoint (100 per page) into one JSON array.
# In a dry run the list is empty.
gitlab_get_all() {
    local url="$1" out="$2" page=1 code count sep='?'
    [[ "$url" == *\?* ]] && sep='&'
    printf '[]' >"$out"
    while :; do
        code="$(gitlab_request GET "${url}${sep}per_page=100&page=$page")" || exit 1
        if [[ "$GITLAB_DRY_RUN" == 1 ]]; then return 0; fi
        gitlab_expect "$code" "GET $url" 200
        count="$(json_query "$GITLAB_BODY" 'Array.isArray(d) ? d.length : -1')"
        [[ "$count" =~ ^[0-9]+$ ]] || die "GET $url did not return a list"
        json_merge_arrays "$out" "$GITLAB_BODY"
        [[ "$count" -eq 100 ]] || return 0
        page=$((page + 1))
        [[ "$page" -le 100 ]] || die "GET $url: more than 100 pages"
    done
}

# json_query <file> <expression> [args...]: evaluates a JavaScript expression over the parsed file
# (`d`) with the extra arguments as `a[0]`, `a[1]`, ... Arrays print one element per line,
# strings and numbers as they are, other values as JSON, undefined and null as nothing.
# Expressions come from these scripts only; untrusted values are passed as arguments.
json_query() {
    node -e '
        const fs = require("fs");
        const [file, expr, ...a] = process.argv.slice(1);
        const d = JSON.parse(fs.readFileSync(file, "utf8"));
        const v = new Function("d", "a", "return (" + expr + ");")(d, a);
        const show = (x) => (typeof x === "string" || typeof x === "number" ? String(x) : JSON.stringify(x));
        if (Array.isArray(v)) { for (const x of v) process.stdout.write(show(x) + "\n"); }
        else if (v !== undefined && v !== null) process.stdout.write(show(v) + "\n");
    ' "$@"
}

# json_merge_arrays <target> <file>: appends the array in <file> to the array in <target>.
json_merge_arrays() {
    node -e '
        const fs = require("fs");
        const [target, file] = process.argv.slice(1);
        const all = JSON.parse(fs.readFileSync(target, "utf8")).concat(JSON.parse(fs.readFileSync(file, "utf8")));
        fs.writeFileSync(target, JSON.stringify(all));
    ' "$1" "$2"
}

# json_build <out> [--str <key> <value>] [--file <key> <path>] [--bool <key> true|false]...: writes a
# JSON object with string values, either given or read from a file (UTF-8), and booleans.
json_build() {
    local out="$1"
    shift
    node -e '
        const fs = require("fs");
        const [out, ...args] = process.argv.slice(1);
        const o = {};
        for (let i = 0; i < args.length; i += 3) {
            const [kind, key, value] = args.slice(i, i + 3);
            if (value === undefined) throw new Error("json_build: missing value for " + key);
            if (kind === "--str") o[key] = value;
            else if (kind === "--file") o[key] = fs.readFileSync(value, "utf8");
            else if (kind === "--bool" && /^(true|false)$/.test(value)) o[key] = value === "true";
            else throw new Error("json_build: unknown option or value " + kind + " " + key);
        }
        fs.writeFileSync(out, JSON.stringify(o, null, 2) + "\n");
    ' "$out" "$@"
}
