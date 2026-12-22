#!/usr/bin/env bash
# Guards the production environment: the protected signing variables (minisign release key and
# rpm GPG key) are scoped to environment "production", so any job that declares it can read them.
# Run by lint:ci-config on every pipeline; deny by default.
#
# Usage: scripts/ci/check-environment-scope.sh [<root pipeline file>]
#   default .gitlab-ci.yml; the files it includes with `local:` are checked with it
#
# Fails when:
#   - an include is not `local:` (a remote or project include could redefine a job unseen)
#   - a job or template other than the allowed signing jobs declares an environment whose name is
#     production, is not a literal, or holds a variable; or mentions "production" at all
#   - an allowed job is defined more than once, is referenced by extends, !reference or a YAML
#     anchor, or uses anchors, merges or !reference itself
#   - an allowed job does not declare `environment: production`, or its rules are anything but the
#     single main push rule `- if: $CI_PIPELINE_SOURCE == "push" && $CI_COMMIT_BRANCH == "main"`
#   - an allowed job contains `when:` (manual, delayed, always ...), `only:`, `except:` or
#     `trigger:`, or extends a template that sets rules, when, only, except or environment
#
# Allowed jobs: release:sign-woven-bundle and release:sign (minisign), release:rpm-woven and
# release:rpm-server (rpm GPG signature).
#
# The pipeline image has no YAML parser, so this reads the files as text in the repository's own
# style (two-space indentation, one top-level key per job); anything it cannot read that way fails.
# Exit: 0 the production environment is confined; 1 a violation (each one is printed).
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly ALLOWED=(release:sign-woven-bundle release:sign release:rpm-woven release:rpm-server)
# shellcheck disable=SC2016 # the rule text is matched literally
readonly MAIN_RULE='- if: $CI_PIPELINE_SOURCE == "push" && $CI_COMMIT_BRANCH == "main"'

FAILED=0
violation() {
    log_error "$1"
    FAILED=1
}

is_allowed() {
    local job
    for job in "${ALLOWED[@]}"; do [[ "$1" == "$job" ]] && return 0; done
    return 1
}

# Writes "<file>\t<block>\t<line>" for every non-comment, non-blank line inside a top-level block.
blocks() { # file...
    awk '
        FNR == 1 { block = "" }
        /^[[:space:]]*#/ || /^[[:space:]]*$/ { next }
        /^[^[:space:]]/ {
            block = $0
            sub(/[[:space:]]+#.*$/, "", block)
            if (block !~ /:/) { print FILENAME "\t?\t" $0; next }
            sub(/:([[:space:]].*)?$/, "", block)
            gsub(/^["\x27]|["\x27]$/, "", block)
            print FILENAME "\t" block "\t" $0
            next
        }
        { print FILENAME "\t" block "\t" $0 }
    ' "$@"
}

main() {
    local root="${1:-.gitlab-ci.yml}"
    cd "$GW_ROOT" || exit 1
    [[ -f "$root" ]] || die "no $root"

    local files=("$root") line include
    while IFS= read -r line; do
        include="$(sed -n 's/^[[:space:]]*-[[:space:]]*local:[[:space:]]*\([^[:space:]#]*\).*$/\1/p' <<<"$line")"
        include="${include#/}"
        [[ -n "$include" ]] || continue
        [[ -f "$include" ]] || die "$root includes $include, which does not exist"
        files+=("$include")
    done < <(sed -n '/^include:/,/^[^[:space:]#]/p' "$root" | grep -E '^[[:space:]]+-')
    local f
    for f in "${files[@]}"; do
        # GitLab-managed templates (security.yml) are allowed; anything fetched from elsewhere is not.
        if grep -Eq '^[[:space:]]*-?[[:space:]]*(remote|project|component):' "$f"; then
            violation "$f has a remote, project or component include"
        fi
    done
    if grep -Eq '^[[:space:]]+-?[[:space:]]*(template|file|ref):' < <(sed -n '/^include:/,/^[^[:space:]#]/p' "$root"); then
        violation "$root has a non-local include"
    fi

    local all
    all="$(blocks "${files[@]}")"
    if grep -q $'\t?\t' <<<"$all"; then
        violation "unreadable top-level line: $(grep $'\t?\t' <<<"$all" | head -n 1 | cut -f1,3)"
    fi

    local file block text name env_indent=-1 env_block="" indent
    while IFS=$'\t' read -r file block text; do
        [[ "$block" == "?" ]] && continue
        is_allowed "$block" && continue
        indent="${text%%[![:space:]]*}"
        if [[ "$block" != "$env_block" || ${#indent} -le $env_indent ]]; then
            env_indent=-1
            env_block=""
        fi
        if [[ "${text,,}" == *production* ]]; then
            violation "$file: $block mentions production: ${text#"${text%%[![:space:]]*}"}"
        fi
        if [[ "$text" =~ ^[[:space:]]+environment:[[:space:]]*(.*)$ ]]; then
            name="${BASH_REMATCH[1]}"
            if [[ -n "$name" && ! "$name" =~ ^[a-z][a-z0-9_-]*$ ]]; then
                violation "$file: $block declares environment '$name'; only literal names are allowed outside the signing jobs"
            fi
        fi
        if [[ "$text" =~ ^([[:space:]]+)environment:[[:space:]]*$ ]]; then
            env_indent=${#BASH_REMATCH[1]}
            env_block="$block"
        elif [[ "$env_indent" -ge 0 && "$text" =~ ^[[:space:]]+name:[[:space:]]*(.*)$ ]]; then
            name="${BASH_REMATCH[1]}"
            if [[ "$name" == *'$'* ]]; then
                violation "$file: $block has a name with a variable ($name); environment names must be literals"
            fi
        fi
        for name in "${ALLOWED[@]}"; do
            if [[ "$text" == *"$name"* ]] && grep -Eq "(extends|!reference|\*)[^#]*(\[|[[:space:]]|^)$name([],[:space:]]|$)" <<<"$text"; then
                violation "$file: $block reuses the signing job $name"
            fi
        done
    done <<<"$all"

    local job definitions
    for job in "${ALLOWED[@]}"; do
        definitions="$(awk -F'\t' -v j="$job" '$2 == j && $3 !~ /^[[:space:]]/' <<<"$all")"
        if [[ -z "$definitions" ]]; then
            continue
        fi
        if [[ "$(wc -l <<<"$definitions")" -ne 1 ]]; then
            violation "$job is defined more than once: $(cut -f1 <<<"$definitions" | tr '\n' ' ')"
        fi
        check_allowed "$job" "$(awk -F'\t' -v j="$job" '$2 == j' <<<"$all" | cut -f3-)" "$all"
    done

    [[ "$FAILED" == 0 ]] || die "the production environment is not confined to ${ALLOWED[*]}"
    log_ok "environment production only in ${ALLOWED[*]}, main push pipelines only, never manual"
}

check_allowed() { # job block-lines all-lines
    local job="$1" body="$2" all="$3" header rules template
    header="$(head -n 1 <<<"$body")"
    [[ "$header" == "$job:" ]] || violation "$job: the job line must be exactly '$job:' (no anchor or inline value)"
    if grep -Eq '(<<:|&[A-Za-z]|\*[A-Za-z]|!reference)' <<<"$body"; then
        violation "$job uses an anchor, merge key or !reference"
    fi
    if grep -Eq '^[[:space:]]+(when|only|except|trigger):' <<<"$body"; then
        violation "$job sets when, only, except or trigger"
    fi
    if ! grep -Eq '^  environment:[[:space:]]*production[[:space:]]*$' <<<"$body"; then
        violation "$job must declare 'environment: production' on one line"
    fi
    rules="$(awk '/^  rules:/ { on = 1; next } on && /^  [^ ]/ { on = 0 } on' <<<"$body" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    if [[ "$rules" != "$MAIN_RULE" ]]; then
        violation "$job: rules must be exactly '$MAIN_RULE'"
    fi
    for template in $(sed -n 's/^  extends:[[:space:]]*\[\(.*\)\][[:space:]]*$/\1/p; s/^  extends:[[:space:]]*\([^[[:space:]]\{1,\}\)[[:space:]]*$/\1/p' <<<"$body" | tr ',' ' '); do
        if grep -Eq '^  (rules|when|only|except|environment|extends):' < <(awk -F'\t' -v t="$template" '$2 == t' <<<"$all" | cut -f3-); then
            violation "$job extends $template, which sets rules, when, only, except, environment or extends"
        fi
    done
    if grep -Eq '^  extends:[[:space:]]*$' <<<"$body"; then
        violation "$job: write extends as one inline list"
    fi
}

main "$@"
