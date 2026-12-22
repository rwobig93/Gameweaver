#!/usr/bin/env bash
# Negative-case tests of scripts/ci/check-environment-scope.sh: each case copies a valid pipeline
# fixture, breaks one rule the guard enforces and expects the guard to fail with that rule's
# message. The guard is the only control that keeps the signing keys away from other jobs.
#
# Usage: scripts/ci/tests/check-environment-scope.sh
# Exit: 0 all passed; 1 a check failed.
# The fixture text holds unexpanded CI variables on purpose.
# shellcheck disable=SC2016
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

readonly GUARD="$GW_ROOT/scripts/ci/check-environment-scope.sh"
readonly MAIN_RULE='    - if: $CI_PIPELINE_SOURCE == "push" && $CI_COMMIT_BRANCH == "main"'

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT

PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}

ROOT_FILE=$'include:\n  - local: .gitlab/ci/jobs.yml\n'

# One allowed signing job, with `extra` lines appended to its body.
signing_job() { # name [extra-line...]
    local name="$1"
    shift
    printf '%s:\n  extends: [.linux]\n  stage: package\n  environment: production\n  rules:\n%s\n  script:\n    - echo sign\n' "$name" "$MAIN_RULE"
    printf '%s\n' "$@"
}

all_signing_jobs() {
    local job
    for job in release:sign-woven-bundle release:sign release:rpm-woven release:rpm-server; do
        signing_job "$job"
        printf '\n'
    done
}

base_jobs() {
    printf '.linux:\n  tags: [linux]\n\n'
    all_signing_jobs
    printf 'lint:\n  extends: [.linux]\n  script:\n    - echo lint\n'
}

# case_run <name> <jobs-file-text> [root-file-text]: builds the fixture checkout and runs the
# guard in it; sets OUT and STATUS.
case_run() {
    local dir="$WORK/$1"
    mkdir -p "$dir/scripts/ci" "$dir/scripts/lib" "$dir/.gitlab/ci"
    cp "$GUARD" "$dir/scripts/ci/"
    cp "$GW_ROOT/scripts/lib/common.sh" "$dir/scripts/lib/"
    printf '%s' "${3:-$ROOT_FILE}" >"$dir/.gitlab-ci.yml"
    printf '%s\n' "$2" >"$dir/.gitlab/ci/jobs.yml"
    STATUS=0
    OUT="$(bash "$dir/scripts/ci/check-environment-scope.sh" 2>&1)" || STATUS=$?
}

expect_pass() { # name jobs [root]
    case_run "$@"
    if [[ "$STATUS" -eq 0 ]]; then pass; else fail "$1: the valid fixture was refused: $OUT"; fi
}

expect_refused() { # name needle jobs [root]
    local name="$1" needle="$2"
    shift 2
    case_run "$name" "$@"
    if [[ "$STATUS" -eq 0 ]]; then
        fail "$name: the guard accepted it"
    elif grep -qF -- "$needle" <<<"$OUT"; then
        pass
    else
        fail "$name: refused without the expected message '$needle': $OUT"
    fi
}

BASE="$(base_jobs)"

expect_pass "valid fixture" "$BASE"

# Jobs that must not name the environment at all.
expect_refused "another job declares production" "mentions production" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment: production\n  script:\n    - echo build'
expect_refused "another job mentions production in a script" "mentions production" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  script:\n    - echo "deploy to Production"'
expect_refused "an environment name with a variable" "declares environment" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment: $DEPLOY_ENV\n  script:\n    - echo build'
expect_refused "an environment block with a variable name" "name with a variable" \
    "$BASE"$'\n\nbuild:\n  extends: [.linux]\n  environment:\n    name: review/$CI_COMMIT_REF_SLUG\n  script:\n    - echo build'
expect_refused "a template declares production" "mentions production" \
    "$BASE"$'\n\n.deploy:\n  environment: production'

# Reuse of an allowed job.
expect_refused "extends an allowed job" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  extends: [release:sign]\n  script:\n    - echo build'
expect_refused "extends an allowed job in block form" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  extends: release:sign\n  script:\n    - echo build'
expect_refused "references an allowed job" "reuses the signing job release:sign" \
    "$BASE"$'\n\nbuild:\n  script:\n    - !reference [release:sign, script]'
expect_refused "defines an allowed job twice" "is defined more than once" \
    "$BASE"$'\n\n'"$(signing_job release:sign)"

# Shape of the allowed jobs.
expect_refused "an allowed job is manual" "sets when, only, except or trigger" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  stage: package$/  stage: package\n  when: manual/')"
expect_refused "an allowed job uses only" "sets when, only, except or trigger" \
    "$(base_jobs | sed '/^release:rpm-woven:/,/^$/ s/^  stage: package$/  stage: package\n  only:\n    - main/')"
expect_refused "an allowed job triggers a pipeline" "sets when, only, except or trigger" \
    "$(base_jobs | sed '/^release:rpm-server:/,/^$/ s/^  stage: package$/  stage: package\n  trigger: other\/project/')"
expect_refused "an allowed job runs on develop" "rules must be exactly" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/"main"/"develop"/')"
expect_refused "an allowed job has a second rule" "rules must be exactly" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  script:$/    - if: $CI_PIPELINE_SOURCE == "web"\n  script:/')"
expect_refused "an allowed job has no rules" "rules must be exactly" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ { /^  rules:$/d; /CI_COMMIT_BRANCH == "main"/d }')"
expect_refused "an allowed job lost its environment" "must declare 'environment: production'" \
    "$(base_jobs | sed '/^release:rpm-woven:/,/^$/ { /^  environment: production$/d }')"
expect_refused "an allowed job names another environment" "must declare 'environment: production'" \
    "$(base_jobs | sed '/^release:sign-woven-bundle:/,/^$/ s/^  environment: production$/  environment: staging/')"
expect_refused "an allowed job uses an anchor" "uses an anchor, merge key or !reference" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  stage: package$/  stage: \&stage/')"
expect_refused "an allowed job uses !reference" "uses an anchor, merge key or !reference" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^    - echo sign$/    - !reference [lint, script]/')"
expect_refused "an allowed job line carries an anchor" "the job line must be exactly" \
    "$(base_jobs | sed 's/^release:sign:$/release:sign: \&sign/')"
expect_refused "an allowed job extends a template with rules" "which sets rules" \
    "$(base_jobs | sed 's/^\.linux:$/.linux:\n  rules:\n    - when: always/')"
expect_refused "an allowed job extends a template with an environment" "which sets rules" \
    "$(base_jobs | sed 's/^  tags: \[linux\]$/  tags: [linux]\n  environment: staging/')"
expect_refused "an allowed job writes extends as a block list" "write extends as one inline list" \
    "$(base_jobs | sed '/^release:sign:/,/^$/ s/^  extends: \[\.linux\]$/  extends:\n    - .linux/')"

# The pipeline files themselves.
expect_refused "a remote include" "has a remote, project or component include" \
    "$BASE" $'include:\n  - local: .gitlab/ci/jobs.yml\n  - remote: https://example.invalid/jobs.yml\n'
expect_refused "a project include" "has a remote, project or component include" \
    "$BASE" $'include:\n  - local: .gitlab/ci/jobs.yml\n  - project: other/project\n    file: jobs.yml\n'
expect_refused "a template include" "has a non-local include" \
    "$BASE" $'include:\n  - local: .gitlab/ci/jobs.yml\n  - template: Jobs/SAST.gitlab-ci.yml\n'
expect_refused "an unreadable top-level line" "unreadable top-level line" \
    "$BASE"$'\n\nthis line is not a job'
expect_refused "a missing include file" "which does not exist" \
    "$BASE" $'include:\n  - local: .gitlab/ci/missing.yml\n'

# The repository's own pipeline passes.
if (cd "$GW_ROOT" && bash "$GUARD" >/dev/null 2>&1); then pass; else fail "the repository's pipeline files are refused"; fi

printf '\n%d passed, %d failed\n' "$PASSED" "$FAILED"
[[ "$FAILED" -eq 0 ]]
